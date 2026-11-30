#!/usr/bin/env python3
"""Attach a train-only context/first-word bridge to a phrase index."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import build_phrase_bridge_index


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage-manifest", type=Path, required=True)
    parser.add_argument("--base-index", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--bridge-capacity", type=int, default=150_000)
    parser.add_argument("--bucket-capacity-two", type=int, default=6)
    parser.add_argument("--bucket-capacity-three", type=int, default=4)
    parser.add_argument("--bridge-seed-limit", type=int, default=16)
    parser.add_argument("--maximum-sentences", type=int, default=0)
    args = parser.parse_args()
    report = build_phrase_bridge_index(
        args.stage_manifest,
        args.base_index,
        args.out,
        bridge_capacity=args.bridge_capacity,
        bridge_bucket_capacities={
            2: args.bucket_capacity_two,
            3: args.bucket_capacity_three,
        },
        bridge_seed_limit=args.bridge_seed_limit,
        maximum_sentences=args.maximum_sentences,
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
