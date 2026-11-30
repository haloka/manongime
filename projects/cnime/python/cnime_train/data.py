from __future__ import annotations

import hashlib
import json
import math
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable, Sequence

import torch
from torch.utils.data import Dataset


PAD = "<pad>"
UNK = "<unk>"
BOS = "<bos>"


@dataclass(frozen=True)
class Candidate:
    term: str
    stable_id: str
    base_weight: float
    teacher_score: float | None = None
    ngram_scores: tuple[float, float, float, float, float] = (0.0,) * 5
    token_count: int = 1


@dataclass(frozen=True)
class RankingCase:
    case_id: str
    split: str
    domain: str
    source_class: str
    source_group: str
    context: str
    pinyin: str
    target: str
    input_mode: str
    correction_kind: str
    correction_cost: int
    correction_count: int
    segment_count: int
    candidates: tuple[Candidate, ...]


@dataclass(frozen=True)
class Vocabularies:
    chars: dict[str, int]
    pinyin: dict[str, int]

    def to_dict(self) -> dict[str, object]:
        return {
            "schema_version": 1,
            "chars": self.chars,
            "pinyin": self.pinyin,
        }

    @classmethod
    def from_dict(cls, value: dict[str, object]) -> "Vocabularies":
        if value.get("schema_version") != 1:
            raise ValueError("unsupported vocabulary schema")
        chars = {str(key): int(item) for key, item in dict(value["chars"]).items()}
        pinyin = {str(key): int(item) for key, item in dict(value["pinyin"]).items()}
        validate_vocab(chars, "chars")
        validate_vocab(pinyin, "pinyin")
        return cls(chars=chars, pinyin=pinyin)


def load_cases(path: Path) -> list[RankingCase]:
    cases: list[RankingCase] = []
    seen_ids: set[str] = set()
    with path.open("r", encoding="utf-8") as handle:
        for line_number, raw_line in enumerate(handle, 1):
            if not raw_line.strip():
                continue
            try:
                value = json.loads(raw_line)
            except json.JSONDecodeError as error:
                raise ValueError(f"{path}:{line_number}: invalid JSON: {error}") from error
            candidates = tuple(
                Candidate(
                    term=str(item["term"]),
                    stable_id=str(item["stable_id"]),
                    base_weight=float(item["base_weight"]),
                    teacher_score=(
                        float(item["teacher_score"])
                        if item.get("teacher_score") is not None
                        else None
                    ),
                    ngram_scores=tuple(
                        float(value)
                        for value in item.get("ngram_scores", [0.0] * 5)
                    ),
                    token_count=int(item.get("token_count", 1)),
                )
                for item in value["candidates"]
            )
            case = RankingCase(
                case_id=str(value["case_id"]),
                split=str(value["split"]),
                domain=str(value["domain"]),
                source_class=str(value.get("source_class", "synthetic")),
                source_group=str(value["source_group"]),
                context=str(value["context"]),
                pinyin=str(value["pinyin"]),
                target=str(value["target"]),
                input_mode=str(value.get("input_mode", "exact")),
                correction_kind=str(value.get("correction_kind", "none")),
                correction_cost=int(value.get("correction_cost", 0)),
                correction_count=int(value.get("correction_count", 0)),
                segment_count=int(value.get("segment_count", 1)),
                candidates=candidates,
            )
            validate_case(case, path, line_number)
            if case.case_id in seen_ids:
                raise ValueError(f"{path}:{line_number}: duplicate case_id {case.case_id}")
            seen_ids.add(case.case_id)
            cases.append(case)
    if not cases:
        raise ValueError(f"{path}: dataset is empty")
    cases_with_teacher_scores = sum(
        all(candidate.teacher_score is not None for candidate in case.candidates)
        for case in cases
    )
    if cases_with_teacher_scores not in {0, len(cases)}:
        raise ValueError(f"{path}: teacher scores must cover all cases or none")
    validate_split_isolation(cases, path)
    return cases


def validate_case(case: RankingCase, path: Path, line_number: int) -> None:
    if (
        not case.case_id
        or not case.domain
        or not case.source_group
        or case.source_class
        not in {"synthetic", "licensed", "consented-deidentified"}
    ):
        raise ValueError(f"{path}:{line_number}: empty required case field")
    if case.split not in {"train", "validation", "test"}:
        raise ValueError(f"{path}:{line_number}: invalid split {case.split}")
    if not case.pinyin or not case.target or len(case.candidates) < 2:
        raise ValueError(f"{path}:{line_number}: invalid target or candidate list")
    if (
        case.input_mode not in {"exact", "typo", "correction"}
        or case.correction_kind
        not in {
            "none",
            "keyboard-neighbor",
            "transposition",
            "missing-letter",
            "extra-letter",
            "fuzzy-initial",
            "fuzzy-final",
        }
        or not 0 <= case.correction_count <= 2
        or (case.correction_count == 0) != (case.correction_cost == 0)
        or not 1 <= case.segment_count <= 16
    ):
        raise ValueError(f"{path}:{line_number}: invalid decode feature fields")
    terms = [candidate.term for candidate in case.candidates]
    if len(terms) != len(set(terms)) or case.target not in terms:
        raise ValueError(f"{path}:{line_number}: duplicate candidates or missing target")
    teacher_score_count = sum(
        candidate.teacher_score is not None for candidate in case.candidates
    )
    if teacher_score_count not in {0, len(case.candidates)}:
        raise ValueError(
            f"{path}:{line_number}: teacher scores must cover every candidate or none"
        )
    if any(
        not candidate.term
        or not candidate.stable_id
        or not math.isfinite(candidate.base_weight)
        or candidate.base_weight < 0
        or (
            candidate.teacher_score is not None
            and not math.isfinite(candidate.teacher_score)
        )
        or len(candidate.ngram_scores) != 5
        or not 1 <= candidate.token_count <= 3
        or any(
            not math.isfinite(value) or not 0.0 <= value <= 1.0
            for value in candidate.ngram_scores
        )
        for candidate in case.candidates
    ):
        raise ValueError(f"{path}:{line_number}: invalid candidate")


def validate_split_isolation(cases: Sequence[RankingCase], path: Path) -> None:
    source_splits: dict[str, str] = {}
    example_splits: dict[tuple[str, str, str, str], str] = {}
    for case in cases:
        previous = source_splits.setdefault(case.source_group, case.split)
        if previous != case.split:
            raise ValueError(
                f"{path}: source group {case.source_group} crosses dataset splits"
            )
        fingerprint = (case.domain, case.context, case.pinyin, case.target)
        previous = example_splits.setdefault(fingerprint, case.split)
        if previous != case.split:
            raise ValueError(
                f"{path}: identical example content crosses dataset splits"
            )


def build_vocabularies(cases: Sequence[RankingCase]) -> Vocabularies:
    training = [case for case in cases if case.split == "train"]
    if not training:
        raise ValueError("dataset contains no training cases")
    char_values: set[str] = set()
    pinyin_values: set[str] = set()
    for case in training:
        char_values.update(case.context)
        for candidate in case.candidates:
            char_values.update(candidate.term)
        pinyin_values.update(case.pinyin.split())
    chars = {PAD: 0, UNK: 1, BOS: 2}
    for value in sorted(char_values):
        if value not in chars:
            chars[value] = len(chars)
    pinyin = {PAD: 0, UNK: 1, BOS: 2}
    for value in sorted(pinyin_values):
        if value not in pinyin:
            pinyin[value] = len(pinyin)
    return Vocabularies(chars=chars, pinyin=pinyin)


def save_vocabularies(path: Path, vocabularies: Vocabularies) -> None:
    path.write_text(
        json.dumps(vocabularies.to_dict(), ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


def load_vocabularies(path: Path) -> Vocabularies:
    return Vocabularies.from_dict(json.loads(path.read_text(encoding="utf-8")))


def validate_vocab(values: dict[str, int], name: str) -> None:
    if values.get(PAD) != 0 or values.get(UNK) != 1 or values.get(BOS) != 2:
        raise ValueError(f"{name} vocabulary has invalid reserved IDs")
    ids = sorted(values.values())
    if ids != list(range(len(ids))):
        raise ValueError(f"{name} vocabulary IDs are not contiguous")


class CaseDataset(Dataset[RankingCase]):
    def __init__(self, cases: Sequence[RankingCase], split: str):
        self.cases = [case for case in cases if case.split == split]

    def __len__(self) -> int:
        return len(self.cases)

    def __getitem__(self, index: int) -> RankingCase:
        return self.cases[index]


class Collator:
    def __init__(
        self,
        vocabularies: Vocabularies,
        max_context: int,
        max_pinyin: int,
        max_candidate_chars: int,
        max_candidates: int,
        base_feature_dim: int = 2,
    ) -> None:
        self.vocabularies = vocabularies
        self.max_context = max_context
        self.max_pinyin = max_pinyin
        self.max_candidate_chars = max_candidate_chars
        self.max_candidates = max_candidates
        self.base_feature_dim = base_feature_dim
        if min(max_context, max_pinyin, max_candidate_chars, max_candidates) <= 0:
            raise ValueError("collator limits must be positive")
        if base_feature_dim not in {2, 9}:
            raise ValueError("base-feature dimension must be 2 or 9")

    def __call__(self, cases: Sequence[RankingCase]) -> dict[str, object]:
        if not cases:
            raise ValueError("cannot collate an empty batch")
        batch = len(cases)
        context_size = max(1, min(self.max_context, max(len(case.context) for case in cases)))
        pinyin_size = max(
            1,
            min(self.max_pinyin, max(len(case.pinyin.split()) for case in cases)),
        )
        candidate_count = min(
            self.max_candidates, max(len(case.candidates) for case in cases)
        )
        candidate_chars = max(
            1,
            min(
                self.max_candidate_chars,
                max(len(candidate.term) for case in cases for candidate in case.candidates),
            ),
        )
        context_ids = torch.zeros((batch, context_size), dtype=torch.long)
        context_lengths = torch.ones((batch,), dtype=torch.long)
        pinyin_ids = torch.zeros((batch, pinyin_size), dtype=torch.long)
        pinyin_lengths = torch.ones((batch,), dtype=torch.long)
        candidate_ids = torch.zeros(
            (batch, candidate_count, candidate_chars), dtype=torch.long
        )
        candidate_lengths = torch.ones((batch, candidate_count), dtype=torch.long)
        base_features = torch.zeros(
            (batch, candidate_count, self.base_feature_dim), dtype=torch.float32
        )
        candidate_mask = torch.zeros((batch, candidate_count), dtype=torch.bool)
        target_indices = torch.zeros((batch,), dtype=torch.long)
        teacher_scores = torch.full(
            (batch, candidate_count), float("nan"), dtype=torch.float32
        )
        case_ids: list[str] = []
        domains: list[str] = []
        candidate_terms: list[list[str]] = []
        target_chars: list[int] = []
        target_token_counts: list[int] = []

        for row, case in enumerate(cases):
            context = list(case.context)[-self.max_context :]
            if not context:
                context = [BOS]
            context_lengths[row] = len(context)
            context_ids[row, : len(context)] = torch.tensor(
                encode(context, self.vocabularies.chars), dtype=torch.long
            )
            pinyin = case.pinyin.split()[: self.max_pinyin] or [BOS]
            pinyin_lengths[row] = len(pinyin)
            pinyin_ids[row, : len(pinyin)] = torch.tensor(
                encode(pinyin, self.vocabularies.pinyin), dtype=torch.long
            )
            terms: list[str] = []
            selected = case.candidates[: self.max_candidates]
            if not any(candidate.term == case.target for candidate in selected):
                raise ValueError(
                    f"case {case.case_id}: target is outside max_candidates={self.max_candidates}"
                )
            for column, candidate in enumerate(selected):
                chars = list(candidate.term)[: self.max_candidate_chars] or [UNK]
                candidate_lengths[row, column] = len(chars)
                candidate_ids[row, column, : len(chars)] = torch.tensor(
                    encode(chars, self.vocabularies.chars), dtype=torch.long
                )
                base_features[row, column, 0] = math.log1p(candidate.base_weight)
                base_features[row, column, 1] = 1.0 / (column + 1)
                if self.base_feature_dim == 9:
                    base_features[row, column, 2:7] = torch.tensor(
                        candidate.ngram_scores, dtype=torch.float32
                    )
                    base_features[row, column, 7] = candidate.token_count / 3.0
                    base_features[row, column, 8] = (
                        len(chars) / self.max_candidate_chars
                    )
                if candidate.teacher_score is not None:
                    teacher_scores[row, column] = candidate.teacher_score
                candidate_mask[row, column] = True
                if candidate.term == case.target:
                    target_indices[row] = column
                terms.append(candidate.term)
            case_ids.append(case.case_id)
            domains.append(case.domain)
            candidate_terms.append(terms)
            target_chars.append(len(case.target))
            target_token_counts.append(case.segment_count)
        return {
            "context_ids": context_ids,
            "context_lengths": context_lengths,
            "pinyin_ids": pinyin_ids,
            "pinyin_lengths": pinyin_lengths,
            "candidate_ids": candidate_ids,
            "candidate_lengths": candidate_lengths,
            "base_features": base_features,
            "candidate_mask": candidate_mask,
            "target_indices": target_indices,
            "teacher_scores": teacher_scores,
            "case_ids": case_ids,
            "domains": domains,
            "candidate_terms": candidate_terms,
            "target_chars": target_chars,
            "target_token_counts": target_token_counts,
        }


def encode(values: Iterable[str], vocabulary: dict[str, int]) -> list[int]:
    unknown = vocabulary[UNK]
    return [vocabulary.get(value, unknown) for value in values]


def tensor_inputs(batch: dict[str, object]) -> tuple[torch.Tensor, ...]:
    return (
        batch["context_ids"],
        batch["context_lengths"],
        batch["pinyin_ids"],
        batch["pinyin_lengths"],
        batch["candidate_ids"],
        batch["candidate_lengths"],
        batch["base_features"],
        batch["candidate_mask"],
    )


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()
