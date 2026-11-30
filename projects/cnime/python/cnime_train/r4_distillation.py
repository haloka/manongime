"""Bounded union distillation for the Q1.5 R4 multi-word retrieval pool."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass

from .phrase_retrieval import (
    FtrlFusion,
    RetrievedCandidate,
    source_family,
    source_weight,
)


def candidate_score(
    model: FtrlFusion | None,
    case: Mapping[str, object],
    candidate: RetrievedCandidate,
    alpha: float,
) -> float:
    """Historical R4 teacher blend retained by compact-index distillation."""
    heuristic = max(0.0, min(1.0, candidate.heuristic_score))
    if model is None or alpha <= 0.0:
        return heuristic
    probability = model.predict(model.features(case, candidate))
    return alpha * probability + (1.0 - alpha) * heuristic


@dataclass(frozen=True)
class DistillationLimits:
    direct_two: int
    direct_three: int
    context_two: int
    context_three: int
    pool_two: int
    pool_three: int

    def __post_init__(self) -> None:
        if min(
            self.direct_two,
            self.direct_three,
            self.context_two,
            self.context_three,
            self.pool_two,
            self.pool_three,
        ) <= 0:
            raise ValueError("distillation limits must be positive")
        if max(self.pool_two, self.pool_three) > 512:
            raise ValueError("distilled multi-word pools cannot exceed 512")

    def to_dict(self) -> dict[str, int]:
        return {
            "direct_two": self.direct_two,
            "direct_three": self.direct_three,
            "context_two": self.context_two,
            "context_three": self.context_three,
            "pool_two": self.pool_two,
            "pool_three": self.pool_three,
        }

    def pool_limit(self, span: int) -> int:
        if span == 2:
            return self.pool_two
        if span == 3:
            return self.pool_three
        raise ValueError("distillation only supports multi-word spans")


@dataclass(frozen=True)
class UnionRankSignal:
    branch_ranks: tuple[tuple[float, int], ...]
    heuristic_rank: int
    teacher_rank: int | None


def source_survives(
    candidate: RetrievedCandidate,
    source: str,
    limits: DistillationLimits,
) -> bool:
    rank = int(candidate.source_ranks[source])
    if source == "direct_multi2":
        return rank <= limits.direct_two
    if source == "direct_multi3":
        return rank <= limits.direct_three
    if source.startswith("context") and source.endswith("_multi2"):
        return rank <= limits.context_two
    if source.startswith("context") and source.endswith("_multi3"):
        return rank <= limits.context_three
    return True


def candidate_survives(
    candidate: RetrievedCandidate,
    limits: DistillationLimits,
) -> bool:
    return any(
        source_survives(candidate, source, limits)
        for source in candidate.sources
    )


def rank_teacher_pool(
    model: FtrlFusion,
    case: Mapping[str, object],
    candidates: Sequence[RetrievedCandidate],
    alpha: float,
) -> list[RetrievedCandidate]:
    if not 0.0 <= alpha <= 1.0:
        raise ValueError("distillation alpha must be within [0, 1]")
    return sorted(
        candidates,
        key=lambda candidate: (
            -candidate_score(model, case, candidate, alpha),
            candidate.term,
        ),
    )


def distill_ranked_pool(
    ranked: Sequence[RetrievedCandidate],
    span: int,
    limits: DistillationLimits,
) -> list[RetrievedCandidate]:
    result = []
    for candidate in ranked:
        if not candidate_survives(candidate, limits):
            continue
        result.append(candidate)
        if len(result) >= limits.pool_limit(span):
            break
    return result


def source_rank_maps(
    candidates: Sequence[RetrievedCandidate],
) -> dict[str, dict[str, int]]:
    """Build comparable ranks for every retrieval branch in the union.

    Some generators (notably chain/bridge) restart their stored rank for every
    seed.  Re-ranking the merged branch by its normalized evidence score makes
    those ranks comparable without allowing a large branch to monopolize the
    final pool.
    """

    sources = sorted(
        {
            source
            for candidate in candidates
            for source in candidate.sources
        }
    )
    result: dict[str, dict[str, int]] = {}
    for source in sources:
        ranked = sorted(
            (
                candidate
                for candidate in candidates
                if source in candidate.sources
            ),
            key=lambda candidate: (
                -float(candidate.sources[source]),
                int(candidate.source_ranks[source]),
                candidate.term,
            ),
        )
        result[source] = {
            candidate.term: rank
            for rank, candidate in enumerate(ranked, 1)
        }
    return result


def build_union_rank_signals(
    candidates: Sequence[RetrievedCandidate],
    teacher_scores: Sequence[float] | None = None,
) -> dict[str, UnionRankSignal]:
    if teacher_scores is not None and len(teacher_scores) != len(candidates):
        raise ValueError("teacher score count does not match candidate count")
    branch_maps = source_rank_maps(candidates)
    branches: dict[str, list[tuple[float, int]]] = {
        candidate.term: [] for candidate in candidates
    }
    for source, ranks in branch_maps.items():
        weight = max(0.05, source_weight(source))
        for term, rank in ranks.items():
            branches[term].append((weight, rank))
    heuristic_ranks = {
        candidate.term: rank
        for rank, candidate in enumerate(
            sorted(
                candidates,
                key=lambda candidate: (
                    -candidate.heuristic_score,
                    candidate.term,
                ),
            ),
            1,
        )
    }
    teacher_ranks: dict[str, int] = {}
    if teacher_scores is not None:
        teacher_ranks = {
            candidate.term: rank
            for rank, (candidate, _) in enumerate(
                sorted(
                    zip(candidates, teacher_scores, strict=True),
                    key=lambda pair: (-float(pair[1]), pair[0].term),
                ),
                1,
            )
        }
    return {
        candidate.term: UnionRankSignal(
            branch_ranks=tuple(branches[candidate.term]),
            heuristic_rank=heuristic_ranks[candidate.term],
            teacher_rank=teacher_ranks.get(candidate.term),
        )
        for candidate in candidates
    }


def rank_union_rrf_pool(
    candidates: Sequence[RetrievedCandidate],
    *,
    limit: int,
    rrf_k: float,
    heuristic_weight: float = 0.0,
    teacher_scores: Sequence[float] | None = None,
    teacher_weight: float = 0.0,
    signals: Mapping[str, UnionRankSignal] | None = None,
) -> list[RetrievedCandidate]:
    """Distill a retrieval union with branch-aware reciprocal-rank fusion."""

    if limit <= 0 or limit > 512:
        raise ValueError("RRF pool limit must be within [1, 512]")
    if rrf_k <= 0.0:
        raise ValueError("RRF k must be positive")
    if min(heuristic_weight, teacher_weight) < 0.0:
        raise ValueError("RRF pseudo-source weights cannot be negative")
    if teacher_weight and teacher_scores is None and signals is None:
        raise ValueError("teacher scores are required for a weighted teacher")

    prepared = signals or build_union_rank_signals(candidates, teacher_scores)
    scores = {}
    for candidate in candidates:
        signal = prepared[candidate.term]
        score = sum(
            weight / (rrf_k + rank)
            for weight, rank in signal.branch_ranks
        )
        if heuristic_weight:
            score += heuristic_weight / (
                rrf_k + signal.heuristic_rank
            )
        if teacher_weight:
            if signal.teacher_rank is None:
                raise ValueError("teacher rank signal is missing")
            score += teacher_weight / (rrf_k + signal.teacher_rank)
        scores[candidate.term] = score

    return sorted(
        candidates,
        key=lambda candidate: (
            -scores[candidate.term],
            -candidate.heuristic_score,
            candidate.term,
        ),
    )[:limit]


def rank_reserved_union_pool(
    candidates: Sequence[RetrievedCandidate],
    *,
    rrf_ranked: Sequence[RetrievedCandidate],
    limit: int,
    hybrid_quota: int,
    direct_quota: int,
    context_quota: int,
    bridge_seed_limit: int = 0,
    bridge_quota: int = 0,
    branch_ranks: Mapping[str, Mapping[str, int]] | None = None,
) -> list[RetrievedCandidate]:
    """Reserve high-value branch prefixes, then backfill from fused ranking."""

    if limit <= 0 or limit > 512:
        raise ValueError("reserved union limit must be within [1, 512]")
    if min(
        hybrid_quota,
        direct_quota,
        context_quota,
        bridge_seed_limit,
        bridge_quota,
    ) < 0:
        raise ValueError("reserved union quotas cannot be negative")
    ranks = branch_ranks or source_rank_maps(candidates)
    by_term = {candidate.term: candidate for candidate in candidates}
    selected: list[RetrievedCandidate] = []
    selected_terms: set[str] = set()

    def reserve(
        prefix: str,
        quota: int,
        seed_limit: int | None = None,
    ) -> None:
        if quota <= 0:
            return
        for source in sorted(ranks):
            family = source_family(source)
            if (
                not family.startswith(prefix)
                or family.endswith("_assoc")
                or family.endswith("_tail")
            ):
                continue
            if seed_limit is not None:
                _, separator, seed_text = source.partition("@")
                if (
                    not separator
                    or not seed_text.isdigit()
                    or int(seed_text) >= seed_limit
                ):
                    continue
            for term, rank in sorted(
                ranks[source].items(),
                key=lambda item: (item[1], item[0]),
            ):
                if rank > quota or len(selected) >= limit:
                    break
                if term in selected_terms:
                    continue
                selected.append(by_term[term])
                selected_terms.add(term)

    reserve("hybrid", hybrid_quota)
    reserve("direct_multi", direct_quota)
    reserve("context", context_quota)
    reserve("bridge", bridge_quota, bridge_seed_limit)
    for candidate in rrf_ranked:
        if len(selected) >= limit:
            break
        if candidate.term in selected_terms:
            continue
        selected.append(candidate)
        selected_terms.add(candidate.term)
    return selected


def interleave_ranked_pools(
    rankings: Sequence[Sequence[RetrievedCandidate]],
    weights: Sequence[int],
) -> list[RetrievedCandidate]:
    """Merge complementary rankings with deterministic weighted round-robin."""

    if not rankings or len(rankings) != len(weights):
        raise ValueError("interleave rankings and weights must align")
    if any(weight <= 0 for weight in weights):
        raise ValueError("interleave weights must be positive")
    positions = [0] * len(rankings)
    result: list[RetrievedCandidate] = []
    seen: set[str] = set()
    while True:
        advanced = False
        for ranking_index, (ranking, weight) in enumerate(
            zip(rankings, weights, strict=True)
        ):
            for _ in range(weight):
                if positions[ranking_index] >= len(ranking):
                    break
                candidate = ranking[positions[ranking_index]]
                positions[ranking_index] += 1
                advanced = True
                if candidate.term in seen:
                    continue
                result.append(candidate)
                seen.add(candidate.term)
        if not advanced:
            break
    return result


def trial_cost(limits: DistillationLimits) -> int:
    """Monotonic proxy for compact table entries plus live heap capacity."""

    return (
        2 * (limits.direct_two + limits.direct_three)
        + 3 * (limits.context_two + limits.context_three)
        + limits.pool_two
        + limits.pool_three
    )
