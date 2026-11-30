#!/usr/bin/env python3
"""Close R12 from paired one-shot Rust reports without retuning."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r12_evaluation import write_confirmation


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r12/protocol.lock.json",
    )
    parser.add_argument("--heuristic", type=Path, required=True)
    parser.add_argument("--r10-bank", type=Path, required=True)
    parser.add_argument("--r11", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    result = write_confirmation(
        args.protocol_lock.resolve(strict=True),
        args.heuristic.resolve(strict=True),
        args.r10_bank.resolve(strict=True),
        args.r11.resolve(strict=True),
        args.out.resolve(),
    )
    print(json.dumps(result, ensure_ascii=False))
    return (
        0
        if result["status"] == "confirmed-r11-on-multisource-frozen"
        else 2
    )


if __name__ == "__main__":
    raise SystemExit(main())
