#!/usr/bin/env python3
"""Build a seed-free previous-token to multi-word continuation table."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import build_multiword_direct_index


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage-manifest", type=Path, required=True)
    parser.add_argument("--base-index", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--capacity-two", type=int, default=32)
    parser.add_argument("--capacity-three", type=int, default=24)
    parser.add_argument("--maximum-sentences", type=int, default=0)
    args = parser.parse_args()
    if min(args.capacity_two, args.capacity_three) <= 0:
        parser.error("multi-direct capacities must be positive")
    if args.maximum_sentences < 0:
        parser.error("--maximum-sentences cannot be negative")
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    report = build_multiword_direct_index(
        args.stage_manifest,
        args.base_index,
        args.out,
        bucket_capacities={
            2: args.capacity_two,
            3: args.capacity_three,
        },
        maximum_sentences=args.maximum_sentences,
    )
    print(json.dumps(report, ensure_ascii=False), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
