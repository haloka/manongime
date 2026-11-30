"""Bounded autoregressive multi-word generation for next-word retrieval.

The generator deliberately consumes only a model trained on the train split.
It composes two- and three-token phrases at inference time, so a complete
phrase does not need to have appeared in a phrase inventory or context table.
"""

from __future__ import annotations

import json
import math
from dataclasses import dataclass
from pathlib import Path
from typing import Mapping, Sequence

import torch

from .causal_teacher import CausalTeacherConfig, CausalTransformerTeacher
from .fivegram import FiveGramModel
from .phrase_retrieval import retrieve_candidates
from .vocabulary import parse_vocabulary


@dataclass(frozen=True)
class GeneratedCandidate:
    term: str
    span: int
    score: float
    log_probability: float
    rank: int
    tokens: tuple[str, ...]
    source_trace: tuple[str, ...] = ()

    def to_dict(self) -> dict[str, object]:
        return {
            "term": self.term,
            "span": self.span,
            "score": self.score,
            "log_probability": self.log_probability,
            "rank": self.rank,
            "tokens": list(self.tokens),
            "source_trace": list(self.source_trace),
        }


@dataclass(frozen=True)
class _Path:
    token_ids: tuple[int, ...]
    log_probability: float
    source_trace: tuple[str, ...] = ()


def split_gold_tokens(gold: Mapping[str, object]) -> tuple[str, ...]:
    """Recover the original one-to-three token sequence from joined labels."""

    first = gold.get("one")
    if not isinstance(first, str) or not first:
        raise ValueError("gold label is missing the first token")
    result = [first]
    prefix = first
    for name in ("two", "three"):
        joined = gold.get(name)
        if joined is None:
            break
        if not isinstance(joined, str) or not joined.startswith(prefix):
            raise ValueError(f"gold {name} label is not prefix-consistent")
        token = joined[len(prefix) :]
        if not token:
            raise ValueError(f"gold {name} label contains an empty token")
        result.append(token)
        prefix = joined
    return tuple(result)


class AutoregressiveTeacherRetriever:
    """Shared bounded beam implementation for the causal teacher.

    The retired GRU teacher loader was intentionally removed.  The class stays
    as the small inference base used by ``CausalAutoregressiveRetriever`` and
    deterministic tests.
    """

    def __init__(
        self,
        model: CausalTransformerTeacher,
        vocabulary: Sequence[str],
        domains: Sequence[str],
        *,
        device: str = "cpu",
    ) -> None:
        if len(vocabulary) != model.config.vocabulary_size:
            raise ValueError("teacher and vocabulary sizes differ")
        if len(domains) != model.config.domain_count:
            raise ValueError("teacher and domain counts differ")
        if len(set(vocabulary)) != len(vocabulary):
            raise ValueError("teacher vocabulary contains duplicate tokens")
        self.model = model.to(device).eval()
        self.vocabulary = tuple(vocabulary)
        self.token_ids = {token: index for index, token in enumerate(vocabulary)}
        self.domain_ids = {domain: index for index, domain in enumerate(domains)}
        self.device = torch.device(device)
        self.special_ids = {
            index
            for index, token in enumerate(vocabulary)
            if token.startswith("<") and token.endswith(">")
        }
        self.unknown_id = self.token_ids.get("<unk>", 0)
        self.bos_id = self.token_ids.get("<s>", self.token_ids.get("<bos>", 1))
        self.padding_id = int(getattr(self.model.config, "pad_id", 0))

    def _context_ids(self, tokens: Sequence[str]) -> tuple[int, ...]:
        values = tuple(self.token_ids.get(token, self.unknown_id) for token in tokens)
        if not values:
            values = (self.bos_id,)
        return values[-self.model.config.max_context :]

    def _next_tokens(
        self,
        contexts: Sequence[tuple[int, ...]],
        domains: Sequence[int],
        width: int,
    ) -> list[list[tuple[int, float]]]:
        if len(contexts) != len(domains) or not contexts:
            raise ValueError("contexts and domains must be non-empty and aligned")
        width = min(width, len(self.vocabulary) - len(self.special_ids))
        if width <= 0:
            raise ValueError("generation width must be positive")
        maximum = self.model.config.max_context
        padded = torch.zeros(
            (len(contexts), maximum),
            dtype=torch.long,
            device=self.device,
        )
        if self.padding_id:
            padded.fill_(self.padding_id)
        lengths = torch.empty(len(contexts), dtype=torch.long, device=self.device)
        for row, context in enumerate(contexts):
            padded[row, : len(context)] = torch.tensor(
                context, dtype=torch.long, device=self.device
            )
            lengths[row] = len(context)
        domain_tensor = torch.tensor(domains, dtype=torch.long, device=self.device)
        with torch.inference_mode():
            encoded = self.model.encode(padded, lengths, domain_tensor)
            scores = self.model.full_scores(encoded)
            if self.special_ids:
                scores[:, sorted(self.special_ids)] = -torch.inf
            normalizers = torch.logsumexp(scores, dim=1)
            values, indices = scores.topk(width, dim=1)
            log_probabilities = values - normalizers.unsqueeze(1)
        result: list[list[tuple[int, float]]] = []
        for row in range(len(contexts)):
            result.append(
                [
                    (int(indices[row, column]), float(log_probabilities[row, column]))
                    for column in range(width)
                ]
            )
        return result

    def generate_batch(
        self,
        contexts: Sequence[Sequence[str]],
        domains: Sequence[str],
        *,
        first_width: int = 8,
        beam_width: int = 4,
        branch_width: int = 4,
        maximum_span: int = 3,
    ) -> list[list[GeneratedCandidate]]:
        if len(contexts) != len(domains) or not contexts:
            raise ValueError("contexts and domains must be non-empty and aligned")
        if min(first_width, beam_width, branch_width) <= 0:
            raise ValueError("beam widths must be positive")
        if maximum_span not in {1, 2, 3}:
            raise ValueError("maximum span must be 1, 2, or 3")
        try:
            domain_ids = [self.domain_ids[domain] for domain in domains]
        except KeyError as error:
            raise ValueError(f"unknown teacher domain: {error.args[0]}") from error
        base_contexts = [self._context_ids(value) for value in contexts]
        outputs: list[dict[tuple[int, ...], float]] = [
            {} for _ in base_contexts
        ]

        first = self._next_tokens(base_contexts, domain_ids, first_width)
        beams: list[list[_Path]] = []
        for case_index, rows in enumerate(first):
            paths = [
                _Path((token_id,), log_probability)
                for token_id, log_probability in rows
            ]
            beams.append(paths[:beam_width])
            for path in paths:
                outputs[case_index][path.token_ids] = path.log_probability

        for _span in range(2, maximum_span + 1):
            flat_contexts: list[tuple[int, ...]] = []
            flat_domains: list[int] = []
            owners: list[tuple[int, _Path]] = []
            for case_index, paths in enumerate(beams):
                for path in paths:
                    combined = (base_contexts[case_index] + path.token_ids)[
                        -self.model.config.max_context :
                    ]
                    flat_contexts.append(combined)
                    flat_domains.append(domain_ids[case_index])
                    owners.append((case_index, path))
            next_rows = self._next_tokens(flat_contexts, flat_domains, branch_width)
            expanded: list[list[_Path]] = [[] for _ in base_contexts]
            for owner, rows in zip(owners, next_rows):
                case_index, path = owner
                for token_id, log_probability in rows:
                    candidate = _Path(
                        path.token_ids + (token_id,),
                        path.log_probability + log_probability,
                    )
                    previous = outputs[case_index].get(candidate.token_ids, -math.inf)
                    outputs[case_index][candidate.token_ids] = max(
                        previous, candidate.log_probability
                    )
                    expanded[case_index].append(candidate)
            beams = [
                sorted(
                    paths,
                    key=lambda value: (-value.log_probability, value.token_ids),
                )[:beam_width]
                for paths in expanded
            ]

        result: list[list[GeneratedCandidate]] = []
        for values in outputs:
            by_span: dict[int, list[tuple[tuple[int, ...], float]]] = {}
            for token_ids, log_probability in values.items():
                by_span.setdefault(len(token_ids), []).append(
                    (token_ids, log_probability)
                )
            candidates: list[GeneratedCandidate] = []
            for span, rows in sorted(by_span.items()):
                rows.sort(key=lambda value: (-value[1], value[0]))
                best = rows[0][1]
                seen_terms: set[str] = set()
                rank = 0
                for token_ids, log_probability in rows:
                    tokens = tuple(self.vocabulary[value] for value in token_ids)
                    term = "".join(tokens)
                    if term in seen_terms:
                        continue
                    seen_terms.add(term)
                    rank += 1
                    candidates.append(
                        GeneratedCandidate(
                            term=term,
                            span=span,
                            score=math.exp(max(-80.0, log_probability - best)),
                            log_probability=log_probability,
                            rank=rank,
                            tokens=tokens,
                        )
                    )
            result.append(candidates)
        return result


class CausalAutoregressiveRetriever(AutoregressiveTeacherRetriever):
    @classmethod
    def load(
        cls,
        model_path: Path,
        config_path: Path,
        vocabulary_path: Path,
        causal_index_path: Path,
        *,
        device: str = "cpu",
    ) -> "CausalAutoregressiveRetriever":
        config = CausalTeacherConfig.from_dict(
            json.loads(config_path.read_text(encoding="utf-8"))
        )
        vocabulary, _ = parse_vocabulary(vocabulary_path)
        index = json.loads(causal_index_path.read_text(encoding="utf-8"))
        schema_and_split = (
            (
                index.get("schema")
                == "cnime-nextword-causal-stream-v1"
                and index.get("split") == "train"
            )
            or (
                index.get("schema")
                == "cnime-causal-teacher-domain-manifest-v1"
                and index.get("split") == "train-domain-adapter"
            )
        )
        if (
            not schema_and_split
            or index.get("heldout_used_for_training") is not False
        ):
            raise ValueError("unsupported or unsafe causal training index")
        domains = [str(value) for value in index["domain_order"]]
        model = CausalTransformerTeacher(config)
        state = torch.load(model_path, map_location=device, weights_only=True)
        model.load_state_dict(state, strict=True)
        return cls(model, vocabulary, domains, device=device)


class HybridAutoregressiveRetriever:
    """Fuse five-gram and neural proposals inside every beam expansion."""

    def __init__(
        self,
        neural: AutoregressiveTeacherRetriever,
        fivegram: FiveGramModel,
        *,
        neural_weight: float = 0.55,
        fivegram_weight: float = 0.45,
        overlap_bonus: float = 0.1,
    ) -> None:
        if len(neural.vocabulary) != fivegram.vocabulary_size:
            raise ValueError("neural and five-gram vocabularies differ")
        if (
            not 0.0 <= neural_weight <= 1.0
            or not 0.0 <= fivegram_weight <= 1.0
            or neural_weight + fivegram_weight <= 0.0
            or not 0.0 <= overlap_bonus <= 1.0
        ):
            raise ValueError("hybrid mixture weights are invalid")
        self.neural = neural
        self.fivegram = fivegram
        self.neural_weight = neural_weight
        self.fivegram_weight = fivegram_weight
        self.overlap_bonus = overlap_bonus

    def _merge_step(
        self,
        neural: Sequence[tuple[int, float]],
        ngram: Sequence[object],
        width: int,
    ) -> list[tuple[int, float, str]]:
        values: dict[int, dict[str, float]] = {}
        neural_mass = sum(math.exp(log_probability) for _, log_probability in neural)
        for token_id, log_probability in neural:
            probability = math.exp(log_probability) / max(neural_mass, 1e-12)
            values.setdefault(token_id, {})["neural"] = probability
        for proposal in ngram:
            token_id = int(proposal.token_id)
            values.setdefault(token_id, {})["fivegram"] = float(
                proposal.probability
            )
        scored = []
        for token_id, sources in values.items():
            score = (
                self.neural_weight * sources.get("neural", 0.0)
                + self.fivegram_weight * sources.get("fivegram", 0.0)
            )
            if len(sources) == 2:
                score *= 1.0 + self.overlap_bonus
            scored.append(
                (
                    token_id,
                    score,
                    "+".join(sorted(sources)),
                )
            )
        scored.sort(key=lambda value: (-value[1], value[0]))
        scored = scored[:width]
        mass = sum(value[1] for value in scored)
        return [
            (token_id, math.log(max(score / max(mass, 1e-12), 1e-12)), source)
            for token_id, score, source in scored
        ]

    def generate_batch(
        self,
        contexts: Sequence[Sequence[str]],
        domains: Sequence[str],
        *,
        first_width: int = 12,
        beam_width: int = 8,
        branch_width: int = 8,
        source_width: int = 16,
        maximum_span: int = 3,
    ) -> list[list[GeneratedCandidate]]:
        if len(contexts) != len(domains) or not contexts:
            raise ValueError("contexts and domains must be non-empty and aligned")
        if min(first_width, beam_width, branch_width, source_width) <= 0:
            raise ValueError("hybrid beam widths must be positive")
        if maximum_span not in {1, 2, 3}:
            raise ValueError("maximum span must be 1, 2, or 3")
        try:
            domain_ids = [self.neural.domain_ids[value] for value in domains]
        except KeyError as error:
            raise ValueError(f"unknown teacher domain: {error.args[0]}") from error
        base_contexts = [self.neural._context_ids(value) for value in contexts]
        outputs: list[dict[tuple[int, ...], _Path]] = [
            {} for _ in base_contexts
        ]
        beams: list[list[_Path]] = [
            [_Path((), 0.0, ())] for _ in base_contexts
        ]

        for span in range(1, maximum_span + 1):
            flat_contexts: list[tuple[int, ...]] = []
            flat_domains: list[int] = []
            owners: list[tuple[int, _Path]] = []
            for case_index, paths in enumerate(beams):
                for path in paths:
                    combined = (
                        base_contexts[case_index] + path.token_ids
                    )[-self.neural.model.config.max_context :]
                    flat_contexts.append(combined)
                    flat_domains.append(domain_ids[case_index])
                    owners.append((case_index, path))
            neural_rows = self.neural._next_tokens(
                flat_contexts, flat_domains, source_width
            )
            expanded: list[list[_Path]] = [[] for _ in base_contexts]
            width = first_width if span == 1 else branch_width
            for context_ids, owner, neural_row in zip(
                flat_contexts, owners, neural_rows
            ):
                case_index, path = owner
                ngram_row = self.fivegram.next_tokens(
                    context_ids, source_width
                )
                for token_id, log_probability, source in self._merge_step(
                    neural_row, ngram_row, width
                ):
                    candidate = _Path(
                        path.token_ids + (token_id,),
                        path.log_probability + log_probability,
                        path.source_trace + (source,),
                    )
                    previous = outputs[case_index].get(candidate.token_ids)
                    if (
                        previous is None
                        or candidate.log_probability > previous.log_probability
                    ):
                        outputs[case_index][candidate.token_ids] = candidate
                    expanded[case_index].append(candidate)
            beams = [
                sorted(
                    values,
                    key=lambda value: (
                        -value.log_probability / max(1, len(value.token_ids)),
                        value.token_ids,
                    ),
                )[:beam_width]
                for values in expanded
            ]

        result: list[list[GeneratedCandidate]] = []
        for values in outputs:
            by_span: dict[int, list[_Path]] = {}
            for path in values.values():
                by_span.setdefault(len(path.token_ids), []).append(path)
            candidates = []
            for span, rows in sorted(by_span.items()):
                rows.sort(
                    key=lambda value: (-value.log_probability, value.token_ids)
                )
                best = rows[0].log_probability
                seen_terms: set[str] = set()
                rank = 0
                for path in rows:
                    tokens = tuple(
                        self.neural.vocabulary[value]
                        for value in path.token_ids
                    )
                    term = "".join(tokens)
                    if term in seen_terms:
                        continue
                    seen_terms.add(term)
                    rank += 1
                    candidates.append(
                        GeneratedCandidate(
                            term=term,
                            span=span,
                            score=math.exp(
                                max(-80.0, path.log_probability - best)
                            ),
                            log_probability=path.log_probability,
                            rank=rank,
                            tokens=tokens,
                            source_trace=path.source_trace,
                        )
                    )
            result.append(candidates)
        return result

class AutoregressiveIndexRetriever:
    """Compose unseen phrases by repeatedly querying train-only phrase tables."""

    def __init__(self, index: Mapping[str, object], subword: object | None = None) -> None:
        self.index = index
        self.subword = subword

    def generate(
        self,
        context: Sequence[str],
        domain: str,
        baseline: Sequence[Mapping[str, object]] = (),
        *,
        first_width: int = 16,
        beam_width: int = 8,
        branch_width: int = 8,
        maximum_span: int = 3,
    ) -> list[GeneratedCandidate]:
        if min(first_width, beam_width, branch_width) <= 0:
            raise ValueError("beam widths must be positive")
        if maximum_span not in {1, 2, 3}:
            raise ValueError("maximum span must be 1, 2, or 3")

        outputs: dict[tuple[str, ...], float] = {}
        initial = [
            candidate
            for candidate in retrieve_candidates(
                self.index,
                context,
                domain,
                baseline,
                128,
                self.subword,
            )
            if candidate.span == 1
        ][:first_width]
        beams = [
            (candidate.term,)
            for candidate in initial[:beam_width]
        ]
        beam_scores = {
            (candidate.term,): math.log(max(1e-9, candidate.heuristic_score))
            for candidate in initial[:beam_width]
        }
        for candidate in initial:
            outputs[(candidate.term,)] = math.log(
                max(1e-9, candidate.heuristic_score)
            )

        for _span in range(2, maximum_span + 1):
            expanded: dict[tuple[str, ...], float] = {}
            for path in beams:
                next_candidates = [
                    candidate
                    for candidate in retrieve_candidates(
                        self.index,
                        [*context, *path],
                        domain,
                        (),
                        128,
                        self.subword,
                    )
                    if candidate.span == 1
                ][:branch_width]
                for candidate in next_candidates:
                    new_path = path + (candidate.term,)
                    score = beam_scores[path] + math.log(
                        max(1e-9, candidate.heuristic_score)
                    )
                    expanded[new_path] = max(expanded.get(new_path, -math.inf), score)
                    outputs[new_path] = max(outputs.get(new_path, -math.inf), score)
            ordered = sorted(expanded, key=lambda value: (-expanded[value], value))
            beams = ordered[:beam_width]
            beam_scores = {path: expanded[path] for path in beams}

        result: list[GeneratedCandidate] = []
        by_span: dict[int, list[tuple[tuple[str, ...], float]]] = {}
        for tokens, log_probability in outputs.items():
            by_span.setdefault(len(tokens), []).append((tokens, log_probability))
        for span, rows in sorted(by_span.items()):
            rows.sort(key=lambda value: (-value[1], value[0]))
            best = rows[0][1]
            seen_terms: set[str] = set()
            rank = 0
            for tokens, log_probability in rows:
                term = "".join(tokens)
                if term in seen_terms:
                    continue
                seen_terms.add(term)
                rank += 1
                result.append(
                    GeneratedCandidate(
                        term=term,
                        span=span,
                        score=math.exp(max(-80.0, log_probability - best)),
                        log_probability=log_probability,
                        rank=rank,
                        tokens=tokens,
                    )
                )
        return result
