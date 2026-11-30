"""Candidate generation directly from the compact R4 mmap phrase index."""

from __future__ import annotations

from collections.abc import Mapping, Sequence

from .compact_phrase_index import CompactCandidate, CompactPhraseIndex
from .phrase_retrieval import RetrievedCandidate
from .span_pools import SpanCandidatePools, merge_hybrid_span_pools


def _merge_query(
    buckets: dict[int, dict[str, RetrievedCandidate]],
    source: str,
    values: Sequence[CompactCandidate],
    *,
    seed_score: float | None = None,
) -> None:
    seed_factor = (
        1.0
        if seed_score is None
        else 0.55 + 0.45 * max(0.0, min(1.0, seed_score))
    )
    for value in values:
        score = value.score_q / 63.0 * seed_factor
        candidate = buckets[value.span].setdefault(
            value.term,
            RetrievedCandidate(term=value.term),
        )
        candidate.add(source, score, value.rank, value.span)


def _merge_baseline(
    buckets: dict[int, dict[str, RetrievedCandidate]],
    baseline: Sequence[Mapping[str, object]],
) -> None:
    if not baseline:
        return
    maximum = max(float(row.get("base_weight", 0.0)) for row in baseline) or 1.0
    for row in baseline:
        span = int(row.get("span", 1))
        if span not in buckets:
            continue
        term = str(row["term"])
        candidate = buckets[span].setdefault(
            term,
            RetrievedCandidate(term=term),
        )
        candidate.add(
            str(row.get("source", "ngram")),
            max(0.0, float(row.get("base_weight", 0.0)) / maximum),
            int(row.get("rank", 128)),
            span,
        )


def _finish(values: dict[str, RetrievedCandidate]) -> tuple[RetrievedCandidate, ...]:
    result = list(values.values())
    for candidate in result:
        candidate.finish()
    result.sort(key=lambda candidate: (-candidate.heuristic_score, candidate.term))
    return tuple(result)


def build_compact_span_pools(
    index: CompactPhraseIndex,
    case: Mapping[str, object],
    baseline: Sequence[Mapping[str, object]] = (),
    hybrid_row: Mapping[str, object] | None = None,
    *,
    chain_seed_limit: int = 128,
    bridge_seed_limit: int = 128,
) -> SpanCandidatePools:
    context_tokens = [str(value) for value in case["context_tokens"]]
    buckets: dict[int, dict[str, RetrievedCandidate]] = {
        1: {},
        2: {},
        3: {},
    }
    for order in range(min(4, len(context_tokens)), 0, -1):
        _merge_query(
            buckets,
            f"word{order}",
            index.query(order, context_tokens[-order:]),
        )
    context_chars = "".join(context_tokens[-4:])
    for section_id, width in ((5, 4), (6, 8), (7, 16)):
        _merge_query(
            buckets,
            f"char{width}",
            index.query(section_id, [context_chars[-width:]]),
        )
    _merge_query(
        buckets,
        "domain",
        index.query(8, [str(case["domain"])]),
    )
    _merge_query(buckets, "global", index.query(9, []))
    if context_tokens:
        last = context_tokens[-1]
        _merge_query(
            buckets,
            "direct_multi2",
            index.query(14, [last]),
        )
        _merge_query(
            buckets,
            "direct_multi3",
            index.query(15, [last]),
        )
        for order in (2, 3, 4):
            if len(context_tokens) < order:
                continue
            for span in (2, 3):
                section_id = 16 + (order - 2) * 2 + (span - 2)
                if section_id not in index.sections:
                    continue
                _merge_query(
                    buckets,
                    f"context{order}_multi{span}",
                    index.query(section_id, context_tokens[-order:]),
                )
        for span, section_id in ((2, 30), (3, 31)):
            if section_id in index.sections:
                _merge_query(
                    buckets,
                    f"domain_direct_multi{span}_assoc",
                    index.query(
                        section_id,
                        [str(case["domain"]), last],
                    ),
                )
        if len(context_tokens) >= 2:
            for span, section_id in ((2, 32), (3, 33)):
                if section_id in index.sections:
                    _merge_query(
                        buckets,
                        f"domain_context2_multi{span}_assoc",
                        index.query(
                            section_id,
                            [
                                str(case["domain"]),
                                context_tokens[-2],
                                last,
                            ],
                        ),
                    )
        for span, section_id in ((2, 22), (3, 23)):
            if section_id in index.sections:
                suffix = (
                    "assoc" if index.section_tag(section_id) == 1 else "tail"
                )
                _merge_query(
                    buckets,
                    f"direct_multi{span}_{suffix}",
                    index.query(section_id, [last]),
                )
        for order in (2, 3, 4):
            if len(context_tokens) < order:
                continue
            for span in (2, 3):
                section_id = 24 + (order - 2) * 2 + (span - 2)
                if section_id not in index.sections:
                    continue
                suffix = (
                    "assoc" if index.section_tag(section_id) == 1 else "tail"
                )
                _merge_query(
                    buckets,
                    f"context{order}_multi{span}_{suffix}",
                    index.query(section_id, context_tokens[-order:]),
                )
    _merge_baseline(buckets, baseline)

    seeds = sorted(
        buckets[1].values(),
        key=lambda candidate: (-candidate.heuristic_score, candidate.term),
    )[: max(chain_seed_limit, bridge_seed_limit)]
    for seed_index, seed in enumerate(seeds):
        for span, chain_section, bridge_section in (
            (2, 10, 12),
            (3, 11, 13),
        ):
            if seed_index < chain_seed_limit:
                _merge_query(
                    buckets,
                    f"chain{span}@{seed_index}",
                    index.query(chain_section, [seed.term]),
                    seed_score=seed.heuristic_score,
                )
            if context_tokens and seed_index < bridge_seed_limit:
                _merge_query(
                    buckets,
                    f"bridge{span}@{seed_index}",
                    index.query(
                        bridge_section,
                        [context_tokens[-1], seed.term],
                    ),
                    seed_score=seed.heuristic_score,
                )
    pools = SpanCandidatePools(
        one=_finish(buckets[1]),
        two=_finish(buckets[2]),
        three=_finish(buckets[3]),
    )
    return (
        merge_hybrid_span_pools(pools, hybrid_row)
        if hybrid_row is not None
        else pools
    )
