#!/usr/bin/env python3
"""Build the source-only R6 conditional-lift association inventory."""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r6_association import build_association_overlay


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--source-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r6/train-sources.lock.json",
    )
    parser.add_argument("--lmdg-root", type=Path, required=True)
    parser.add_argument("--sogou-candidates", type=Path, required=True)
    parser.add_argument("--base-index", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--direct-capacity", type=int, default=16)
    parser.add_argument("--context-capacity", type=int, default=4)
    parser.add_argument("--prior-strength", type=float, default=8.0)
    parser.add_argument("--minimum-lift", type=float, default=0.15)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    lock = json.loads(args.source_lock.read_text(encoding="utf-8"))
    expected_revision = str(lock["rime_lmdg"]["revision"])
    root = args.lmdg_root.resolve(strict=True)
    observed_revision = subprocess.check_output(
        [
            "git",
            "-c",
            f"safe.directory={root.as_posix()}",
            "-C",
            str(root),
            "rev-parse",
            "HEAD",
        ],
        text=True,
    ).strip()
    if observed_revision != expected_revision:
        parser.error(
            f"RIME-LMDG revision mismatch: {observed_revision} != "
            f"{expected_revision}"
        )
    report = build_association_overlay(
        args.source_lock.resolve(strict=True),
        root,
        args.sogou_candidates.resolve(strict=True),
        args.base_index.resolve(strict=True),
        args.out.resolve(),
        direct_capacity=args.direct_capacity,
        context_capacity=args.context_capacity,
        prior_strength=args.prior_strength,
        minimum_lift=args.minimum_lift,
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
