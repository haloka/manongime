"""Independent one-, two-, and three-word candidate pools.

The Q1.5 experiments merged every source by surface term before applying a
single quota.  That made a strong one-word inventory able to evict multi-word
paths and also erased the boundary identity of a term observed with more than
one span.  This module keeps each span independent until the final bounded
composition step.
"""

from __future__ import annotations

import math
from collections.abc import Mapping, Sequence
from dataclasses import asdict, dataclass

from .hybrid_pool import oracle_metrics
from .phrase_retrieval import RetrievedCandidate, collect_candidates

SPAN_NAMES = {1: "one", 2: "two", 3: "three"}


@dataclass(frozen=True)
class SpanPoolQuotas:
    one: int
    two: int
    three: int

    def validate(self, limit: int = 128) -> None:
        values = (self.one, self.two, self.three)
        if limit <= 0 or any(value < 0 for value in values):
            raise ValueError("span-pool quotas must be non-negative")
        if sum(values) > limit:
            raise ValueError("span-pool quotas exceed the candidate limit")

    def for_span(self, span: int) -> int:
        if span not in SPAN_NAMES:
            raise ValueError("candidate span must be one, two, or three")
        return int(getattr(self, SPAN_NAMES[span]))

    def to_dict(self) -> dict[str, int]:
        return {name: int(value) for name, value in asdict(self).items()}


@dataclass(frozen=True)
class SpanCandidatePools:
    one: tuple[RetrievedCandidate, ...]
    two: tuple[RetrievedCandidate, ...]
    three: tuple[RetrievedCandidate, ...]

    def for_span(self, span: int) -> tuple[RetrievedCandidate, ...]:
        if span not in SPAN_NAMES:
            raise ValueError("candidate span must be one, two, or three")
        return getattr(self, SPAN_NAMES[span])

    def sizes(self) -> dict[str, int]:
        return {
            name: len(getattr(self, name))
            for name in ("one", "two", "three")
        }


def _copy_sources(
    target: RetrievedCandidate,
    source: RetrievedCandidate,
    *,
    only_span: int | None = None,
) -> None:
    for source_name, score in source.sources.items():
        span = source.source_spans[source_name]
        if only_span is not None and span != only_span:
            continue
        target.add(
            source_name,
            score,
            source.source_ranks[source_name],
            span,
        )


def _finish_pool(
    values: Mapping[str, RetrievedCandidate],
) -> tuple[RetrievedCandidate, ...]:
    result = list(values.values())
    for candidate in result:
        candidate.finish()
    result.sort(key=lambda candidate: (-candidate.heuristic_score, candidate.term))
    return tuple(result)


def split_candidates_by_span(
    candidates: Sequence[RetrievedCandidate],
) -> SpanCandidatePools:
    """Split source evidence without deduplicating a surface across spans."""

    buckets: dict[int, dict[str, RetrievedCandidate]] = {
        1: {},
        2: {},
        3: {},
    }
    for candidate in candidates:
        for span in sorted(candidate.pool_spans or {candidate.span}):
            target = buckets[span].setdefault(
                candidate.term,
                RetrievedCandidate(term=candidate.term),
            )
            _copy_sources(target, candidate, only_span=span)
    return SpanCandidatePools(
        one=_finish_pool(buckets[1]),
        two=_finish_pool(buckets[2]),
        three=_finish_pool(buckets[3]),
    )


def merge_hybrid_span_pools(
    base: SpanCandidatePools,
    hybrid_row: Mapping[str, object],
) -> SpanCandidatePools:
    """Merge a raw hybrid beam while retaining a separate identity per span."""

    raw_candidates = hybrid_row.get("candidates")
    if not isinstance(raw_candidates, list):
        raise TypeError("hybrid row has no candidate list")
    buckets: dict[int, dict[str, RetrievedCandidate]] = {
        1: {},
        2: {},
        3: {},
    }
    for span in SPAN_NAMES:
        for candidate in base.for_span(span):
            clone = buckets[span].setdefault(
                candidate.term,
                RetrievedCandidate(term=candidate.term),
            )
            _copy_sources(clone, candidate, only_span=span)

    prepared: dict[int, list[tuple[str, float]]] = {1: [], 2: [], 3: []}
    for value in raw_candidates:
        if not isinstance(value, Mapping):
            raise TypeError("hybrid candidate is not an object")
        span = int(value["span"])
        if span not in SPAN_NAMES:
            raise ValueError("hybrid candidate span must be one, two, or three")
        term = str(value["term"])
        if not term:
            raise ValueError("hybrid candidate term is empty")
        geometric_log = float(value["log_probability"]) / span
        if not math.isfinite(geometric_log):
            raise ValueError("hybrid candidate probability is not finite")
        prepared[span].append((term, geometric_log))

    for span, values in prepared.items():
        best_log = max((value[1] for value in values), default=0.0)
        for rank, (term, geometric_log) in enumerate(values, 1):
            candidate = buckets[span].setdefault(
                term,
                RetrievedCandidate(term=term),
            )
            candidate.add(
                "hybrid",
                math.exp(max(-80.0, geometric_log - best_log)),
                rank,
                span,
            )
    return SpanCandidatePools(
        one=_finish_pool(buckets[1]),
        two=_finish_pool(buckets[2]),
        three=_finish_pool(buckets[3]),
    )


def build_independent_span_pools(
    index: Mapping[str, object],
    cases: Sequence[dict[str, object]],
    baselines: Mapping[str, Sequence[Mapping[str, object]]],
    hybrid_rows: Mapping[str, Mapping[str, object]] | None = None,
    subword: object | None = None,
) -> dict[str, SpanCandidatePools]:
    result = {}
    for case in cases:
        case_id = str(case["case_id"])
        if hybrid_rows is not None and case_id not in hybrid_rows:
            raise ValueError(f"missing hybrid candidate row for case {case_id}")
        result[case_id] = build_case_span_pools(
            index,
            case,
            baselines.get(case_id, ()),
            hybrid_rows.get(case_id) if hybrid_rows is not None else None,
            subword,
        )
    return result


def build_case_span_pools(
    index: Mapping[str, object],
    case: Mapping[str, object],
    baseline: Sequence[Mapping[str, object]] = (),
    hybrid_row: Mapping[str, object] | None = None,
    subword: object | None = None,
) -> SpanCandidatePools:
    candidates = collect_candidates(
        index,
        case["context_tokens"],  # type: ignore[arg-type]
        str(case["domain"]),
        baseline,
        128,
        subword,
    )
    pools = split_candidates_by_span(candidates)
    return (
        merge_hybrid_span_pools(pools, hybrid_row)
        if hybrid_row is not None
        else pools
    )


def compose_span_pools(
    pools: SpanCandidatePools,
    quotas: SpanPoolQuotas,
    *,
    limit: int = 128,
) -> list[RetrievedCandidate]:
    """Compose protected span quotas, then backfill without duplicate terms."""

    quotas.validate(limit)
    selected: dict[str, RetrievedCandidate] = {}
    insertion_order: list[str] = []

    def merge(candidate: RetrievedCandidate) -> bool:
        existing = selected.get(candidate.term)
        if existing is not None:
            _copy_sources(existing, candidate)
            return False
        clone = RetrievedCandidate(term=candidate.term)
        _copy_sources(clone, candidate)
        selected[candidate.term] = clone
        insertion_order.append(candidate.term)
        return True

    for span in (1, 2, 3):
        contributed = 0
        for candidate in pools.for_span(span):
            if merge(candidate):
                contributed += 1
            if contributed >= quotas.for_span(span):
                break

    remaining = sorted(
        (
            candidate
            for span in (1, 2, 3)
            for candidate in pools.for_span(span)
        ),
        key=lambda candidate: (
            -candidate.heuristic_score,
            candidate.span,
            candidate.term,
        ),
    )
    for candidate in remaining:
        if len(selected) >= limit:
            break
        merge(candidate)

    for span in (1, 2, 3):
        for candidate in pools.for_span(span):
            if candidate.term in selected:
                _copy_sources(selected[candidate.term], candidate)

    result = [selected[term] for term in insertion_order]
    for candidate in result:
        candidate.finish()
    result.sort(key=lambda candidate: (-candidate.heuristic_score, candidate.term))
    return result[:limit]


def compose_case_pools(
    pools: Mapping[str, SpanCandidatePools],
    quotas: SpanPoolQuotas,
    *,
    limit: int = 128,
) -> dict[str, list[RetrievedCandidate]]:
    return {
        case_id: compose_span_pools(value, quotas, limit=limit)
        for case_id, value in pools.items()
    }


def span_pool_oracle_metrics(
    cases: Sequence[dict[str, object]],
    pools: Mapping[str, SpanCandidatePools],
) -> dict[str, object]:
    eligible = {"one": 0, "two": 0, "three": 0}
    hits = {"one": 0, "two": 0, "three": 0}
    overall_hits = 0
    sizes = {"one": 0, "two": 0, "three": 0}
    for case in cases:
        case_id = str(case["case_id"])
        if case_id not in pools:
            raise ValueError(f"missing independent pools for case {case_id}")
        gold = case["gold"]
        if not isinstance(gold, dict):
            raise TypeError(f"case {case_id} has no gold spans")
        case_hit = False
        for span, name in SPAN_NAMES.items():
            candidates = pools[case_id].for_span(span)
            sizes[name] += len(candidates)
            target = gold.get(name)
            if target is None:
                continue
            eligible[name] += 1
            hit = str(target) in {value.term for value in candidates}
            hits[name] += int(hit)
            case_hit = case_hit or hit
        overall_hits += int(case_hit)
    recall = {
        name: hits[name] / eligible[name] if eligible[name] else 0.0
        for name in eligible
    }
    return {
        "cases": len(cases),
        "eligible": eligible,
        "hits": hits,
        "recall": recall,
        "overall_recall": overall_hits / max(1, len(cases)),
        "multi_recall": (
            (hits["two"] + hits["three"])
            / max(1, eligible["two"] + eligible["three"])
        ),
        "average_pool_size": {
            name: sizes[name] / max(1, len(cases))
            for name in sizes
        },
    }


DEFAULT_QUOTA_GRID = (
    SpanPoolQuotas(64, 32, 32),
    SpanPoolQuotas(56, 36, 36),
    SpanPoolQuotas(48, 40, 40),
    SpanPoolQuotas(48, 48, 32),
    SpanPoolQuotas(48, 32, 48),
)


def fit_span_pool_quotas(
    cases: Sequence[dict[str, object]],
    pools: Mapping[str, SpanCandidatePools],
    *,
    quota_grid: Sequence[SpanPoolQuotas] = DEFAULT_QUOTA_GRID,
    maximum_one_recall_drop: float = 0.002,
    one_recall_reference: float | None = None,
    limit: int = 128,
) -> tuple[SpanPoolQuotas | None, dict[str, object]]:
    if not 0.0 <= maximum_one_recall_drop <= 1.0:
        raise ValueError("invalid one-word recall guardrail")
    if not quota_grid:
        raise ValueError("span-pool quota grid is empty")
    if one_recall_reference is not None and not 0.0 <= one_recall_reference <= 1.0:
        raise ValueError("invalid one-word recall reference")
    raw = span_pool_oracle_metrics(cases, pools)
    trials = []
    for quotas in quota_grid:
        quotas.validate(limit)
        composed = compose_case_pools(pools, quotas, limit=limit)
        metrics = oracle_metrics(cases, composed)
        trials.append(
            {
                "quotas": quotas.to_dict(),
                "metrics": metrics,
            }
        )
    reference_one = (
        one_recall_reference
        if one_recall_reference is not None
        else max(float(value["metrics"]["recall"]["one"]) for value in trials)
    )
    minimum_one = reference_one - maximum_one_recall_drop
    for trial in trials:
        trial["accepted"] = (
            float(trial["metrics"]["recall"]["one"]) + 1e-12 >= minimum_one
        )
    accepted_trials = [value for value in trials if value["accepted"]]
    report: dict[str, object] = {
        "schema": "cnime-nextword-span-pool-quota-fit-v1",
        "selection_split": "validation",
        "test_used_for_selection": False,
        "candidate_limit": limit,
        "maximum_one_recall_drop": maximum_one_recall_drop,
        "one_recall_reference": reference_one,
        "one_recall_reference_source": (
            "supplied-frozen-baseline"
            if one_recall_reference is not None
            else "best-validation-grid-trial"
        ),
        "raw_pool_metrics": raw,
        "trials": trials,
    }
    if not accepted_trials:
        report.update(
            {
                "selected_quotas": None,
                "reason": "all span-pool quotas violate the one-word guardrail",
            }
        )
        return None, report
    selected = max(
        accepted_trials,
        key=lambda value: (
            float(value["metrics"]["multi_recall"]),
            float(value["metrics"]["recall"]["two"]),
            float(value["metrics"]["recall"]["three"]),
            float(value["metrics"]["overall_recall"]),
            float(value["metrics"]["recall"]["one"]),
        ),
    )
    selected_quotas = SpanPoolQuotas(**selected["quotas"])
    report.update(
        {
            "selected_quotas": selected_quotas.to_dict(),
            "selected": selected["metrics"],
        }
    )
    return selected_quotas, report
