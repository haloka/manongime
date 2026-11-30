#!/usr/bin/env python3
"""Build candidate-independent multi-word next-word labels."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import write_gold_cases


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage-manifest", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--train-modulus", type=int, default=512)
    parser.add_argument("--validation-modulus", type=int, default=128)
    parser.add_argument("--test-modulus", type=int, default=128)
    parser.add_argument("--train-cases", type=int, default=50_000)
    parser.add_argument("--validation-cases", type=int, default=30_000)
    parser.add_argument("--test-cases", type=int, default=30_000)
    args = parser.parse_args()
    report = write_gold_cases(
        args.stage_manifest,
        args.out,
        {
            "train": args.train_modulus,
            "validation": args.validation_modulus,
            "test": args.test_modulus,
        },
        {
            "train": args.train_cases,
            "validation": args.validation_cases,
            "test": args.test_cases,
        },
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
