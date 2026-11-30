#!/usr/bin/env python3
"""Apply the locked R4 compact-pool policy without fitting any parameters."""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.compact_phrase_index import CompactPhraseIndex
from cnime_train.compact_span_pools import build_compact_span_pools
from cnime_train.hybrid_pool import load_hybrid_rows
from cnime_train.phrase_retrieval import (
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


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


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
    splits = {str(case["split"]) for case in cases}
    if len(splits) != 1:
        raise ValueError("compact pool evaluation mixes data splits")
    split = next(iter(splits))
    case_ids = {str(case["case_id"]) for case in cases}
    baselines = load_baseline_tsv(args.baseline, case_ids)
    multi = load_baseline_tsv(
        args.multi_baseline,
        case_ids,
        "ngram_multi",
    )
    for case_id, values in multi.items():
        baselines.setdefault(case_id, []).extend(values)
    hybrid = load_hybrid_rows(args.hybrid, case_ids=case_ids)

    eligible = {"two": 0, "three": 0}
    upper_hits = {"two": 0, "three": 0}
    selected_hits = {"two": 0, "three": 0}
    raw_sizes = {"two": 0, "three": 0}
    selected_sizes = {"two": 0, "three": 0}
    maximum_selected = 0
    misses = []
    with CompactPhraseIndex(args.index) as index:
        for case in cases:
            case_id = str(case["case_id"])
            pools = build_compact_span_pools(
                index,
                case,
                baselines.get(case_id, ()),
                hybrid[case_id],
                chain_seed_limit=128,
                bridge_seed_limit=128,
            )
            for span, name in ((2, "two"), (3, "three")):
                target = case["gold"].get(name)
                if target is None:
                    continue
                eligible[name] += 1
                pool = pools.for_span(span)
                raw_sizes[name] += len(pool)
                target_candidate = next(
                    (
                        candidate
                        for candidate in pool
                        if candidate.term == target
                    ),
                    None,
                )
                upper_hits[name] += int(target_candidate is not None)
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
                selected_sizes[name] += len(selected)
                maximum_selected = max(maximum_selected, len(selected))
                hit = any(
                    candidate.term == target for candidate in selected
                )
                selected_hits[name] += int(hit)
                if target_candidate is not None and not hit:
                    misses.append(
                        {
                            "case_id": case_id,
                            "span": span,
                            "term": target,
                            "sources": target_candidate.sources,
                            "source_ranks": target_candidate.source_ranks,
                        }
                    )

    recall = {
        name: selected_hits[name] / eligible[name]
        for name in ("two", "three")
    }
    report = {
        "schema": "cnime-nextword-r4-compact-pool-evaluation-v1",
        "milestone": "M0.8/Q1.5-R4-05",
        "split": split,
        "selection_split": "validation",
        "configuration_locked_before_test": True,
        "test_used_for_selection": False,
        "test_read": split == "test",
        "cases_total": len(all_cases),
        "cases_used": len(cases),
        "sampling": "stable-fnv1a-case-id",
        "eligible": eligible,
        "upper_hits": upper_hits,
        "upper_recall": {
            name: upper_hits[name] / eligible[name]
            for name in ("two", "three")
        },
        "hits": selected_hits,
        "recall": recall,
        "average_raw_pool_size": {
            name: raw_sizes[name] / eligible[name]
            for name in ("two", "three")
        },
        "average_selected_pool_size": {
            name: selected_sizes[name] / eligible[name]
            for name in ("two", "three")
        },
        "maximum_selected_pool_size": maximum_selected,
        "candidate_pool_gate_passed": maximum_selected <= 512,
        "quality_floor": {"two": 0.25, "three": 0.12},
        "quality_floor_passed": recall["two"] >= 0.25
        and recall["three"] >= 0.12,
        "policy": {
            "rrf_k": 4.0,
            "heuristic_weight": 0.5,
            "teacher_weight": 0.0,
            "pool": 512,
            "hybrid_quota": 200,
            "direct_quota": 128,
            "context_quota": 4,
            "bridge_seed_limit": 4,
            "bridge_quota": 6,
        },
        "inputs": {
            "index": {
                "path": str(args.index.resolve()),
                "sha256": sha256_file(args.index),
            },
            "cases": {
                "path": str(args.cases.resolve()),
                "sha256": sha256_file(args.cases),
            },
            "baseline": {
                "path": str(args.baseline.resolve()),
                "sha256": sha256_file(args.baseline),
            },
            "multi_baseline": {
                "path": str(args.multi_baseline.resolve()),
                "sha256": sha256_file(args.multi_baseline),
            },
            "hybrid": {
                "path": str(args.hybrid.resolve()),
                "sha256": sha256_file(args.hybrid),
            },
        },
    }
    args.out.mkdir(parents=True)
    (args.out / "result.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    with (args.out / "misses.jsonl").open(
        "w", encoding="utf-8", newline="\n"
    ) as sink:
        for row in misses:
            sink.write(json.dumps(row, ensure_ascii=False) + "\n")
    print(json.dumps(report, ensure_ascii=False))
    return (
        0
        if report["candidate_pool_gate_passed"]
        and report["quality_floor_passed"]
        else 2
    )


if __name__ == "__main__":
    raise SystemExit(main())
