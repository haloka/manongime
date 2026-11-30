#!/usr/bin/env python3
"""Write a compact validation-only ledger for R4 pool compression misses."""

from __future__ import annotations

import argparse
import json
import pickle
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import load_gold, stable_hash
from cnime_train.r4_distillation import (
    build_union_rank_signals,
    rank_reserved_union_pool,
    rank_union_rrf_pool,
    source_rank_maps,
)


def term_rank(values: list[object] | tuple[object, ...], term: str) -> int | None:
    return next(
        (
            rank
            for rank, candidate in enumerate(values, 1)
            if candidate.term == term
        ),
        None,
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--pool-cache", type=Path, required=True)
    parser.add_argument("--maximum-cases", type=int, default=256)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    cases = sorted(
        load_gold(args.cases),
        key=lambda case: (
            stable_hash(str(case["case_id"])),
            str(case["case_id"]),
        ),
    )[: args.maximum_cases]
    args.out.mkdir(parents=True)
    ledger = []
    summary = {
        "schema": "cnime-nextword-r4-compression-ledger-v1",
        "selection_split": "validation",
        "test_read": False,
        "eligible": {"two": 0, "three": 0},
        "upper": {"two": 0, "three": 0},
        "short": {"two": 0, "three": 0},
        "long": {"two": 0, "three": 0},
        "union_oracle": {"two": 0, "three": 0},
        "bridge_trials": [],
        "compact_context_trials": [],
    }
    bridge_trials = [
        {
            "bridge_seed_limit": seed_limit,
            "bridge_quota": quota,
            "hits": {"two": 0, "three": 0},
        }
        for seed_limit in (2, 4, 8, 16)
        for quota in (2, 4, 6, 8)
    ]
    compact_context_trials = [
        {
            "context_quota": quota,
            "hits": {"two": 0, "three": 0},
        }
        for quota in (4, 5, 6, 7, 8)
    ]
    with args.pool_cache.open("rb") as source:
        header = pickle.load(source)
        expected_ids = [str(case["case_id"]) for case in cases]
        if header.get("case_ids") != expected_ids:
            raise ValueError("R4 cache case identity mismatch")
        for case in cases:
            case_id, pools, _ = pickle.load(source)
            if case_id != case["case_id"]:
                raise ValueError("R4 cache case order mismatch")
            for span, name in ((2, "two"), (3, "three")):
                target = case["gold"].get(name)
                if target is None:
                    continue
                summary["eligible"][name] += 1
                pool = pools.for_span(span)
                target_candidate = next(
                    (
                        candidate
                        for candidate in pool
                        if candidate.term == target
                    ),
                    None,
                )
                if target_candidate is None:
                    continue
                summary["upper"][name] += 1
                branch_ranks = source_rank_maps(pool)
                signals = build_union_rank_signals(pool)
                short_rrf = rank_union_rrf_pool(
                    pool,
                    limit=512,
                    rrf_k=4.0,
                    heuristic_weight=0.5,
                    signals=signals,
                )
                long_rrf = rank_union_rrf_pool(
                    pool,
                    limit=512,
                    rrf_k=60.0,
                    heuristic_weight=0.5,
                    signals=signals,
                )
                short = rank_reserved_union_pool(
                    pool,
                    rrf_ranked=short_rrf,
                    limit=512,
                    hybrid_quota=200,
                    direct_quota=128,
                    context_quota=8,
                    branch_ranks=branch_ranks,
                )
                long = rank_reserved_union_pool(
                    pool,
                    rrf_ranked=long_rrf,
                    limit=512,
                    hybrid_quota=200,
                    direct_quota=128,
                    context_quota=8,
                    branch_ranks=branch_ranks,
                )
                short_hit = term_rank(short, str(target)) is not None
                long_hit = term_rank(long, str(target)) is not None
                summary["short"][name] += int(short_hit)
                summary["long"][name] += int(long_hit)
                summary["union_oracle"][name] += int(short_hit or long_hit)
                for trial in bridge_trials:
                    selected = rank_reserved_union_pool(
                        pool,
                        rrf_ranked=short_rrf,
                        limit=512,
                        hybrid_quota=200,
                        direct_quota=128,
                        context_quota=8,
                        bridge_seed_limit=trial["bridge_seed_limit"],
                        bridge_quota=trial["bridge_quota"],
                        branch_ranks=branch_ranks,
                    )
                    trial["hits"][name] += int(
                        term_rank(selected, str(target)) is not None
                    )
                for trial in compact_context_trials:
                    selected = rank_reserved_union_pool(
                        pool,
                        rrf_ranked=short_rrf,
                        limit=512,
                        hybrid_quota=200,
                        direct_quota=128,
                        context_quota=trial["context_quota"],
                        bridge_seed_limit=4,
                        bridge_quota=6,
                        branch_ranks=branch_ranks,
                    )
                    trial["hits"][name] += int(
                        term_rank(selected, str(target)) is not None
                    )
                if short_hit and long_hit:
                    continue
                ledger.append(
                    {
                        "case_id": case_id,
                        "span": span,
                        "term": target,
                        "short_hit": short_hit,
                        "long_hit": long_hit,
                        "heuristic_rank": term_rank(pool, str(target)),
                        "short_rrf_rank": term_rank(short_rrf, str(target)),
                        "long_rrf_rank": term_rank(long_rrf, str(target)),
                        "sources": target_candidate.sources,
                        "stored_source_ranks": target_candidate.source_ranks,
                        "merged_branch_ranks": {
                            source_name: branch_ranks[source_name][str(target)]
                            for source_name in target_candidate.sources
                        },
                    }
                )
        try:
            pickle.load(source)
        except EOFError:
            pass
        else:
            raise ValueError("R4 cache has trailing records")

    for trial in bridge_trials:
        trial["accepted"] = (
            trial["hits"]["two"] >= 62
            and trial["hits"]["three"] >= 28
        )
    summary["bridge_trials"] = bridge_trials
    for trial in compact_context_trials:
        trial["accepted"] = (
            trial["hits"]["two"] >= 62
            and trial["hits"]["three"] >= 28
        )
    summary["compact_context_trials"] = compact_context_trials
    (args.out / "summary.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    with (args.out / "ledger.jsonl").open(
        "w", encoding="utf-8", newline="\n"
    ) as sink:
        for row in ledger:
            sink.write(json.dumps(row, ensure_ascii=False) + "\n")
    print(json.dumps(summary, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
