#!/usr/bin/env python3
"""Build candidate-independent direct/context tails from train only."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r5_longtail import build_longtail_overlay


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage-manifest", type=Path, required=True)
    parser.add_argument("--base-index", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--direct-tail-two", type=int, default=4)
    parser.add_argument("--direct-tail-three", type=int, default=4)
    parser.add_argument("--context-tail-two", type=int, default=1)
    parser.add_argument("--context-tail-three", type=int, default=1)
    parser.add_argument("--maximum-sentences", type=int, default=0)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    report = build_longtail_overlay(
        args.stage_manifest,
        args.base_index,
        args.out,
        direct_tail_capacities={
            2: args.direct_tail_two,
            3: args.direct_tail_three,
        },
        context_tail_capacities={
            2: args.context_tail_two,
            3: args.context_tail_three,
        },
        maximum_sentences=args.maximum_sentences,
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
