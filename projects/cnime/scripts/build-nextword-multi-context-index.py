#!/usr/bin/env python3
"""Build seed-free multi-word continuation tables for longer contexts."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import build_multiword_context_index


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage-manifest", type=Path, required=True)
    parser.add_argument("--base-index", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--context-capacity-two", type=int, default=500_000)
    parser.add_argument("--context-capacity-three", type=int, default=0)
    parser.add_argument("--context-capacity-four", type=int, default=0)
    parser.add_argument("--bucket-capacity-two", type=int, default=16)
    parser.add_argument("--bucket-capacity-three", type=int, default=12)
    parser.add_argument("--maximum-sentences", type=int, default=0)
    args = parser.parse_args()
    context_capacities = {
        order: capacity
        for order, capacity in (
            (2, args.context_capacity_two),
            (3, args.context_capacity_three),
            (4, args.context_capacity_four),
        )
        if capacity > 0
    }
    if not context_capacities:
        parser.error("at least one context capacity must be positive")
    if min(args.bucket_capacity_two, args.bucket_capacity_three) <= 0:
        parser.error("multi-context bucket capacities must be positive")
    if args.maximum_sentences < 0:
        parser.error("--maximum-sentences cannot be negative")
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    report = build_multiword_context_index(
        args.stage_manifest,
        args.base_index,
        args.out,
        context_capacities=context_capacities,
        bucket_capacities={
            2: args.bucket_capacity_two,
            3: args.bucket_capacity_three,
        },
        maximum_sentences=args.maximum_sentences,
    )
    print(json.dumps(report, ensure_ascii=False), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
