#!/usr/bin/env python3
"""Measure train-only direct-boundary depth against a locked validation set."""

from __future__ import annotations

import argparse
import json
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import (
    BoundedBucket,
    iter_token_sentences,
    valid_gold,
)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--train", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--baseline-report", type=Path, required=True)
    parser.add_argument("--span", type=int, choices=(2, 3), required=True)
    parser.add_argument("--maximum-rank", type=int, default=512)
    parser.add_argument(
        "--rank-thresholds",
        type=int,
        nargs="+",
        default=(128, 160, 192, 256, 384, 512),
    )
    args = parser.parse_args()
    if args.maximum_rank <= 0:
        parser.error("--maximum-rank must be positive")
    if any(
        value <= 0 or value > args.maximum_rank
        for value in args.rank_thresholds
    ):
        parser.error("rank thresholds must be within maximum rank")

    baseline = json.loads(args.baseline_report.read_text(encoding="utf-8"))
    baseline_cases = {
        row["case_id"]: row for row in baseline["case_results"]
    }
    wanted: dict[str, set[str]] = defaultdict(set)
    eligible = 0
    with args.cases.open(encoding="utf-8") as source:
        for line in source:
            case = json.loads(line)
            result = baseline_cases[case["case_id"]][
                "two" if args.span == 2 else "three"
            ]
            if result is None:
                continue
            eligible += 1
            if result["raw"] or not case["context_tokens"]:
                continue
            wanted[case["context_tokens"][-1]].add(
                case["gold"]["two" if args.span == 2 else "three"]
            )

    buckets = {
        key: BoundedBucket({args.span: args.maximum_rank})
        for key in wanted
    }
    scanned_sentences = 0
    scanned_positions = 0
    for tokens in iter_token_sentences(args.train):
        scanned_sentences += 1
        for position in range(1, len(tokens)):
            bucket = buckets.get(tokens[position - 1])
            if bucket is None:
                continue
            scanned_positions += 1
            term = valid_gold(tokens, position, args.span)
            if term is not None:
                bucket.add(term, args.span)

    ranks: dict[tuple[str, str], tuple[int, int]] = {}
    for key, bucket in buckets.items():
        for rank, (term, count, _) in enumerate(bucket.finish(), start=1):
            if term in wanted[key]:
                ranks[(key, term)] = (rank, count)

    reached = list(ranks.values())
    report = {
        "schema": "cnime-nextword-r7-direct-depth-analysis-v1",
        "span": args.span,
        "eligible_validation_cases": eligible,
        "missed_raw_gold_pairs": sum(len(terms) for terms in wanted.values()),
        "wanted_previous_tokens": len(wanted),
        "scanned_sentences": scanned_sentences,
        "scanned_matching_positions": scanned_positions,
        "maximum_rank": args.maximum_rank,
        "reachable": len(reached),
        "reachable_by_rank": {
            str(threshold): sum(rank <= threshold for rank, _ in reached)
            for threshold in args.rank_thresholds
        },
        "reachable_by_support": {
            str(threshold): sum(count >= threshold for _, count in reached)
            for threshold in (1, 2, 3, 5, 10)
        },
    }
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
