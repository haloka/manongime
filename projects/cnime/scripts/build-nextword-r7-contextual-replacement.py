#!/usr/bin/env python3
"""Build train-only context evidence for locked R7 direct candidates."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r7_boundary import build_contextual_replacement_overlay


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--source-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r7/train-boundary.lock.json",
    )
    parser.add_argument("--boundary-overlay", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--direct-limit-two", type=int, default=128)
    parser.add_argument("--direct-limit-three", type=int, default=128)
    parser.add_argument("--minimum-count-two", type=int, default=3)
    parser.add_argument("--minimum-count-three", type=int, default=2)
    parser.add_argument("--context-candidates-per-span", type=int, default=4)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    report = build_contextual_replacement_overlay(
        args.source_lock.resolve(strict=True),
        args.boundary_overlay.resolve(strict=True),
        args.out.resolve(),
        direct_limits={
            2: args.direct_limit_two,
            3: args.direct_limit_three,
        },
        minimum_counts={
            2: args.minimum_count_two,
            3: args.minimum_count_three,
        },
        context_candidates_per_span=args.context_candidates_per_span,
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
