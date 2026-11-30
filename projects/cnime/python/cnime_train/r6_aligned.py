"""Locked baseline and hybrid candidate generation for the R6 protocol."""

from __future__ import annotations

import math
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path

from .autoregressive_retrieval import (
    CausalAutoregressiveRetriever,
    HybridAutoregressiveRetriever,
)
from .fivegram import FiveGramModel


@dataclass(frozen=True)
class _Beam:
    token_ids: tuple[int, ...]
    log_probability: float


class AlignedCandidateGenerator:
    def __init__(
        self,
        neural: CausalAutoregressiveRetriever,
        fivegram: FiveGramModel,
    ) -> None:
        if len(neural.vocabulary) != fivegram.vocabulary_size:
            raise ValueError("aligned generator vocabularies differ")
        self.neural = neural
        self.fivegram = fivegram
        self.hybrid = HybridAutoregressiveRetriever(
            neural,
            fivegram,
            neural_weight=0.25,
            fivegram_weight=0.75,
            overlap_bonus=0.1,
        )

    @classmethod
    def load(
        cls,
        *,
        model: Path,
        config: Path,
        vocabulary: Path,
        causal_index: Path,
        fivegram_model: Path,
        device: str,
    ) -> "AlignedCandidateGenerator":
        neural = CausalAutoregressiveRetriever.load(
            model,
            config,
            vocabulary,
            causal_index,
            device=device,
        )
        fivegram = FiveGramModel.load(fivegram_model, order_weight=1.5)
        return cls(neural, fivegram)

    def baseline(self, context: Sequence[str]) -> list[dict[str, object]]:
        context_ids = list(self.neural._context_ids(context))
        singles = self.fivegram.next_tokens(context_ids, 64)
        rows = [
            {
                "term": self.neural.vocabulary[value.token_id],
                "base_weight": value.probability,
                "rank": rank,
                "span": 1,
                "source": "ngram",
            }
            for rank, value in enumerate(singles, 1)
        ]
        rows.extend(self._multi_baseline(context_ids))
        return rows

    def _multi_baseline(
        self, context_ids: Sequence[int]
    ) -> list[dict[str, object]]:
        beam = [_Beam((), 0.0)]
        by_span: dict[int, list[_Beam]] = {2: [], 3: []}
        length_reward = math.log(1.02)
        for span in range(1, 4):
            expanded = []
            for path in beam:
                history = [*context_ids, *path.token_ids]
                width = 64 if span == 1 else 24
                for proposal in self.fivegram.next_tokens(history, width):
                    expanded.append(
                        _Beam(
                            path.token_ids + (proposal.token_id,),
                            path.log_probability
                            + math.log(max(proposal.probability, 1e-12)),
                        )
                    )
            expanded.sort(
                key=lambda value: (
                    -value.log_probability / span
                    - (span - 1) * length_reward,
                    value.token_ids,
                )
            )
            unique = []
            seen = set()
            for value in expanded:
                if value.token_ids in seen:
                    continue
                seen.add(value.token_ids)
                unique.append(value)
            beam = unique[:24]
            if span in by_span:
                by_span[span] = beam
        rows = []
        for span in (2, 3):
            candidates = by_span[span]
            diverse = []
            first_tokens = set()
            for candidate in candidates:
                first = candidate.token_ids[0]
                if first in first_tokens:
                    continue
                first_tokens.add(first)
                diverse.append(candidate)
                if len(diverse) == 20:
                    break
            for candidate in candidates:
                if len(diverse) == 20:
                    break
                if candidate not in diverse:
                    diverse.append(candidate)
            if not diverse:
                continue
            best = max(
                value.log_probability / span
                + (span - 1) * length_reward
                for value in diverse
            )
            for rank, value in enumerate(diverse, 1):
                normalized = (
                    value.log_probability / span
                    + (span - 1) * length_reward
                )
                rows.append(
                    {
                        "term": "".join(
                            self.neural.vocabulary[token_id]
                            for token_id in value.token_ids
                        ),
                        "base_weight": math.exp(
                            max(-80.0, normalized - best)
                        ),
                        "rank": rank,
                        "span": span,
                        "source": "ngram_multi",
                    }
                )
        return rows

    def generate_batch(
        self, cases: Sequence[Mapping[str, object]]
    ) -> list[dict[str, object]]:
        if not cases:
            raise ValueError("aligned generation batch is empty")
        contexts = [
            [str(token) for token in case["context_tokens"]]
            for case in cases
        ]
        domains = [str(case["domain"]) for case in cases]
        hybrid = self.hybrid.generate_batch(
            contexts,
            domains,
            first_width=48,
            beam_width=16,
            branch_width=16,
            source_width=32,
            maximum_span=3,
        )
        return [
            {
                "schema": "cnime-nextword-r6-rust-batch-case-v1",
                "case_id": str(case["case_id"]),
                "split": str(case["split"]),
                "domain": str(case["domain"]),
                "context_tokens": context,
                "gold": case["gold"],
                "baseline": self.baseline(context),
                "hybrid": [candidate.to_dict() for candidate in candidates],
            }
            for case, context, candidates in zip(
                cases, contexts, hybrid, strict=True
            )
        ]

    @staticmethod
    def config() -> dict[str, object]:
        return {
            "baseline": {
                "single_width": 64,
                "maximum_span": 3,
                "beam_width": 24,
                "multi_slots_per_span": 20,
                "diverse_first_token": True,
                "length_reward": 1.02,
                "order_weight": 1.5,
            },
            "hybrid": {
                "first_width": 48,
                "beam_width": 16,
                "branch_width": 16,
                "source_width": 32,
                "neural_weight": 0.25,
                "fivegram_weight": 0.75,
                "overlap_bonus": 0.1,
                "order_weight": 1.5,
            },
        }
