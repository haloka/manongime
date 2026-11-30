#!/usr/bin/env python3
"""Verify that an R12 solo replay changed resources, not quality."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r12_resource_repeat import write_resource_repeat_receipt


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--contended", type=Path, required=True)
    parser.add_argument("--uncontended", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--minimum-cases-per-second", type=float, required=True)
    parser.add_argument(
        "--maximum-peak-working-set-bytes", type=int, required=True
    )
    args = parser.parse_args()
    result = write_resource_repeat_receipt(
        args.contended.resolve(strict=True),
        args.uncontended.resolve(strict=True),
        args.out.resolve(),
        minimum_cases_per_second=args.minimum_cases_per_second,
        maximum_peak_working_set_bytes=args.maximum_peak_working_set_bytes,
    )
    print(json.dumps(result, ensure_ascii=False))
    return (
        0
        if result["status"] == "verified-uncontended-resource-repeat"
        else 2
    )


if __name__ == "__main__":
    raise SystemExit(main())
