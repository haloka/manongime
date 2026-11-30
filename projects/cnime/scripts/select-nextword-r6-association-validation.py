#!/usr/bin/env python3
"""Select bounded R6 association caps on validation without new inventory."""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from collections.abc import Sequence
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.compact_phrase_index import CompactPhraseIndex
from cnime_train.compact_span_pools import build_compact_span_pools
from cnime_train.hybrid_pool import load_hybrid_rows
from cnime_train.phrase_retrieval import (
    RetrievedCandidate,
    load_baseline_tsv,
    load_gold,
    stable_hash,
)
from cnime_train.r4_distillation import (
    build_union_rank_signals,
    rank_reserved_union_pool,
    rank_union_rrf_pool,
    source_rank_maps,
)
from cnime_train.span_pools import SpanCandidatePools


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def filtered_candidates(
    values: Sequence[RetrievedCandidate],
    direct_limit: int,
    context_limit: int,
) -> tuple[RetrievedCandidate, ...]:
    result = []
    for value in values:
        candidate = RetrievedCandidate(term=value.term)
        for source, score in value.sources.items():
            rank = value.source_ranks[source]
            if source.startswith("direct_multi") and source.endswith("_assoc"):
                if rank > direct_limit:
                    continue
            if source.startswith("context2_multi") and source.endswith("_assoc"):
                if rank > context_limit:
                    continue
            candidate.add(
                source,
                score,
                rank,
                value.source_spans[source],
            )
        if candidate.sources:
            candidate.finish()
            result.append(candidate)
    result.sort(key=lambda value: (-value.heuristic_score, value.term))
    return tuple(result)


def evaluate(
    cases: Sequence[dict[str, object]],
    cached: dict[str, SpanCandidatePools],
    direct_limit: int,
    context_limit: int,
) -> dict[str, object]:
    eligible = {"two": 0, "three": 0}
    upper_hits = {"two": 0, "three": 0}
    selected_hits = {"two": 0, "three": 0}
    for case in cases:
        case_id = str(case["case_id"])
        original = cached[case_id]
        pools = SpanCandidatePools(
            one=original.one,
            two=filtered_candidates(
                original.two, direct_limit, context_limit
            ),
            three=filtered_candidates(
                original.three, direct_limit, context_limit
            ),
        )
        for span, name in ((2, "two"), (3, "three")):
            target = case["gold"].get(name)
            if target is None:
                continue
            eligible[name] += 1
            pool = pools.for_span(span)
            upper_hits[name] += int(
                any(candidate.term == target for candidate in pool)
            )
            signals = build_union_rank_signals(pool)
            branch_ranks = source_rank_maps(pool)
            rrf = rank_union_rrf_pool(
                pool,
                limit=512,
                rrf_k=4.0,
                heuristic_weight=0.5,
                signals=signals,
            )
            selected = rank_reserved_union_pool(
                pool,
                rrf_ranked=rrf,
                limit=512,
                hybrid_quota=200,
                direct_quota=128,
                context_quota=4,
                bridge_seed_limit=4,
                bridge_quota=6,
                branch_ranks=branch_ranks,
            )
            selected_hits[name] += int(
                any(candidate.term == target for candidate in selected)
            )
    return {
        "association_direct_limit": direct_limit,
        "association_context_limit": context_limit,
        "eligible": eligible,
        "upper_hits": upper_hits,
        "selected_hits": selected_hits,
        "upper_recall": {
            name: upper_hits[name] / eligible[name] for name in eligible
        },
        "selected_recall": {
            name: selected_hits[name] / eligible[name] for name in eligible
        },
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--multi-baseline", type=Path, required=True)
    parser.add_argument("--hybrid", type=Path, required=True)
    parser.add_argument("--maximum-cases", type=int, default=256)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    all_cases = load_gold(args.cases)
    cases = sorted(
        all_cases,
        key=lambda case: (
            stable_hash(str(case["case_id"])),
            str(case["case_id"]),
        ),
    )[: args.maximum_cases]
    if {str(case["split"]) for case in cases} != {"validation"}:
        parser.error("R6 association selection accepts validation only")
    case_ids = {str(case["case_id"]) for case in cases}
    baselines = load_baseline_tsv(args.baseline, case_ids)
    multi = load_baseline_tsv(
        args.multi_baseline, case_ids, "ngram_multi"
    )
    for case_id, values in multi.items():
        baselines.setdefault(case_id, []).extend(values)
    hybrid = load_hybrid_rows(args.hybrid, case_ids=case_ids)
    cached = {}
    with CompactPhraseIndex(args.index) as index:
        for case in cases:
            case_id = str(case["case_id"])
            cached[case_id] = build_compact_span_pools(
                index,
                case,
                baselines.get(case_id, ()),
                hybrid[case_id],
                chain_seed_limit=128,
                bridge_seed_limit=128,
            )
    grid = (
        (0, 0),
        (2, 1),
        (4, 1),
        (8, 1),
        (8, 2),
        (16, 2),
        (16, 4),
    )
    trials = [
        evaluate(cases, cached, direct_limit, context_limit)
        for direct_limit, context_limit in grid
    ]
    baseline = trials[0]
    accepted = [
        trial
        for trial in trials
        if all(
            int(trial["selected_hits"][name])
            >= int(baseline["selected_hits"][name])
            for name in ("two", "three")
        )
    ]
    selected = max(
        accepted,
        key=lambda trial: (
            sum(int(value) for value in trial["selected_hits"].values()),
            sum(int(value) for value in trial["upper_hits"].values()),
            -int(trial["association_direct_limit"]),
            -int(trial["association_context_limit"]),
        ),
    )
    report = {
        "schema": "cnime-nextword-r6-association-validation-selection-v1",
        "milestone": "M0.8/Q1.5-R6-03",
        "selection_split": "validation",
        "test_read": False,
        "r5_frozen_read": False,
        "r6_frozen_read": False,
        "inventory_locked_before_selection": True,
        "cases_total": len(all_cases),
        "cases_used": len(cases),
        "baseline": baseline,
        "selected": selected,
        "trials": trials,
        "inputs": {
            name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
            for name, path in (
                ("index", args.index),
                ("cases", args.cases),
                ("baseline", args.baseline),
                ("multi_baseline", args.multi_baseline),
                ("hybrid", args.hybrid),
            )
        },
    }
    args.out.mkdir(parents=True)
    (args.out / "result.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
