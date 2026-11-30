"""Safe utilities for novel-context teacher adaptation and distillation.

The raw/tokenized novel corpus is an offline training input.  This module keeps
text out of emitted caches: rare context tokens are mapped to ``<unk>`` and the
student can only score terms returned by the independently built product index.
"""

from __future__ import annotations

import hashlib
import heapq
from dataclasses import dataclass
from pathlib import Path
from typing import Mapping, Sequence

import numpy as np

from .r11_multidomain import (
    FEATURE_COUNT,
    NOVEL_FEATURE_COUNT,
    NOVEL_FEATURE_SCHEMA,
    NOVEL_FEATURE_SPLIT,
    candidate_features,
)

GENERAL_DOMAINS = (
    "conversation",
    "encyclopedia",
    "office-governance",
    "public-current",
    "technical-scholarly",
)


@dataclass(frozen=True)
class VocabularyPolicy:
    tokens: tuple[str, ...]
    token_ids: Mapping[str, int]
    counts: np.ndarray
    minimum_context_count: int
    minimum_target_count: int

    def context_id(self, token: str) -> int:
        token_id = self.token_ids.get(token, 0)
        if token_id <= 2 or int(self.counts[token_id]) < self.minimum_context_count:
            return 0
        return token_id

    def target_id(self, token: str) -> int:
        token_id = self.token_ids.get(token, 0)
        if token_id <= 2 or int(self.counts[token_id]) < self.minimum_target_count:
            return 0
        return token_id

    def safe_context_token(self, token: str) -> str:
        return token if self.context_id(token) else "<unk>"


@dataclass(frozen=True)
class ContextPosition:
    sentence_index: int
    priority: int
    raw_context: tuple[str, ...]
    safe_context: tuple[str, ...]
    context_ids: tuple[int, ...]
    target_id: int
    gold_two: str


def load_vocabulary_policy(
    path: Path,
    *,
    minimum_context_count: int,
    minimum_target_count: int,
) -> VocabularyPolicy:
    tokens: list[str] = []
    counts: list[int] = []
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source):
            if line_number == 0 and raw.startswith("id\ttoken\t"):
                continue
            fields = raw.rstrip("\n").split("\t")
            if len(fields) != 3 or int(fields[0]) != len(tokens):
                raise ValueError(f"{path}:{line_number + 1}: invalid vocabulary row")
            tokens.append(fields[1])
            counts.append(max(0, int(fields[2])))
    if len(tokens) < 4 or tokens[:3] != ["<unk>", "<s>", "</s>"]:
        raise ValueError("unsupported causal teacher vocabulary")
    return VocabularyPolicy(
        tokens=tuple(tokens),
        token_ids={token: index for index, token in enumerate(tokens)},
        counts=np.asarray(counts, dtype=np.int64),
        minimum_context_count=minimum_context_count,
        minimum_target_count=minimum_target_count,
    )


def stable_u64(value: str) -> int:
    return int.from_bytes(
        hashlib.sha256(value.encode("utf-8")).digest()[:8], "little"
    )


def stable_position(sentence_index: int, tokens: Sequence[str], seed: int) -> int | None:
    if len(tokens) < 3:
        return None
    return 1 + stable_u64(f"position\0{seed}\0{sentence_index}") % (len(tokens) - 2)


def select_context_positions(
    path: Path,
    policy: VocabularyPolicy,
    *,
    maximum_positions: int,
    max_context: int,
    seed: int,
    purpose: str,
) -> tuple[list[ContextPosition], dict[str, int | float | bool]]:
    if maximum_positions <= 0 or max_context <= 0:
        raise ValueError("position and context bounds must be positive")
    heap: list[tuple[int, int, ContextPosition]] = []
    counters = {
        "sentences_scanned": 0,
        "short_sentences": 0,
        "rare_or_oov_targets": 0,
        "eligible_positions": 0,
        "context_tokens": 0,
        "masked_context_tokens": 0,
    }
    with path.open(encoding="utf-8") as source:
        for sentence_index, raw in enumerate(source):
            counters["sentences_scanned"] += 1
            tokens = raw.split()
            position = stable_position(sentence_index, tokens, seed)
            if position is None:
                counters["short_sentences"] += 1
                continue
            target_id = policy.target_id(tokens[position])
            if target_id == 0:
                counters["rare_or_oov_targets"] += 1
                continue
            raw_context = tuple(tokens[max(0, position - max_context) : position])
            context_ids = tuple(policy.context_id(token) for token in raw_context)
            safe_context = tuple(
                token if token_id else "<unk>"
                for token, token_id in zip(raw_context, context_ids, strict=True)
            )
            context_ids = tuple(token_id for token_id in context_ids) or (1,)
            counters["context_tokens"] += len(raw_context)
            counters["masked_context_tokens"] += sum(
                token_id == 0 for token_id in context_ids
            )
            counters["eligible_positions"] += 1
            priority = stable_u64(
                f"sample\0{purpose}\0{seed}\0{sentence_index}"
            )
            row = ContextPosition(
                sentence_index=sentence_index,
                priority=priority,
                raw_context=raw_context,
                safe_context=safe_context,
                context_ids=context_ids,
                target_id=target_id,
                gold_two="".join(tokens[position : position + 2]),
            )
            item = (-priority, -sentence_index, row)
            if len(heap) < maximum_positions:
                heapq.heappush(heap, item)
            elif item > heap[0]:
                heapq.heapreplace(heap, item)
    selected = sorted((value[2] for value in heap), key=lambda value: value.priority)
    context_tokens = int(counters["context_tokens"])
    report: dict[str, int | float | bool] = {
        **counters,
        "selected_positions": len(selected),
        "full_source_scan": True,
        "masked_context_fraction": (
            int(counters["masked_context_tokens"]) / max(context_tokens, 1)
        ),
    }
    return selected, report


def split_two_token_term(
    term: str,
    policy: VocabularyPolicy,
) -> tuple[int, int] | None:
    best: tuple[float, int, int] | None = None
    for boundary in range(1, len(term)):
        first = policy.target_id(term[:boundary])
        second = policy.target_id(term[boundary:])
        if not first or not second:
            continue
        score = float(np.log1p(policy.counts[first]) + np.log1p(policy.counts[second]))
        candidate = (score, first, second)
        if best is None or candidate > best:
            best = candidate
    return None if best is None else (best[1], best[2])


def schema_two_candidate_features(
    *,
    domain: str,
    context: Sequence[str],
    term: str,
    sources: Mapping[str, int],
) -> tuple[int, ...]:
    values = candidate_features(
        domain=domain,
        context=context,
        term=term,
        sources=sources,
        feature_schema=NOVEL_FEATURE_SCHEMA,
    )
    if not any(FEATURE_COUNT <= value < NOVEL_FEATURE_COUNT for value in values):
        raise AssertionError("schema-2 candidate has no isolated novel features")
    return tuple(values)


def expand_schema_one_weights(weights: np.ndarray) -> np.ndarray:
    if weights.shape != (FEATURE_COUNT,):
        raise ValueError("schema-1 baseline must contain exactly 8192 weights")
    result = np.zeros(NOVEL_FEATURE_COUNT, dtype=np.float32)
    result[:FEATURE_COUNT] = weights.astype(np.float32, copy=False)
    return result


def score_schema_two(
    weights: np.ndarray,
    features: Sequence[int],
    *,
    include_novel: bool,
) -> float:
    selected = np.asarray(
        [
            value
            for value in features
            if include_novel or value < NOVEL_FEATURE_SPLIT
        ],
        dtype=np.int64,
    )
    return float(weights[selected].sum())
