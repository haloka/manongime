#!/usr/bin/env python3
"""Seal candidate-independent ATEC validation after the R10 train union."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r10_financial import seal_validation_cases


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r10/protocol.lock.json",
    )
    parser.add_argument("--train-manifest", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    report = seal_validation_cases(
        args.protocol_lock.resolve(strict=True),
        args.train_manifest.resolve(strict=True),
        args.out.resolve(),
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
