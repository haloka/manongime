#!/usr/bin/env python3
"""Build the bounded train-only direct phrase index."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import build_phrase_index


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage-manifest", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--phrase-capacity", type=int, default=500_000)
    parser.add_argument("--bucket-capacity", type=int, default=12)
    parser.add_argument("--phrase-capacity-one", type=int, default=200_000)
    parser.add_argument("--phrase-capacity-two", type=int, default=350_000)
    parser.add_argument("--phrase-capacity-three", type=int, default=300_000)
    parser.add_argument("--chain-bucket-capacity-two", type=int, default=24)
    parser.add_argument("--chain-bucket-capacity-three", type=int, default=16)
    parser.add_argument("--bridge-capacity", type=int, default=0)
    parser.add_argument("--bridge-bucket-capacity-two", type=int, default=12)
    parser.add_argument("--bridge-bucket-capacity-three", type=int, default=8)
    parser.add_argument("--maximum-sentences", type=int, default=0)
    args = parser.parse_args()
    report = build_phrase_index(
        args.stage_manifest,
        args.out,
        phrase_capacity=args.phrase_capacity,
        phrase_capacities={
            1: args.phrase_capacity_one,
            2: args.phrase_capacity_two,
            3: args.phrase_capacity_three,
        },
        bucket_capacity=args.bucket_capacity,
        chain_bucket_capacities={
            2: args.chain_bucket_capacity_two,
            3: args.chain_bucket_capacity_three,
        },
        bridge_capacity=args.bridge_capacity,
        bridge_bucket_capacities={
            2: args.bridge_bucket_capacity_two,
            3: args.bridge_bucket_capacity_three,
        },
        maximum_sentences=args.maximum_sentences,
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
