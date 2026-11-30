#!/usr/bin/env python3
"""Finalize R5 after the one-shot independent frozen comparison."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r5_closure import close_r5


def read(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def main() -> int:
    parser = argparse.ArgumentParser()
    for name in (
        "seal",
        "gate",
        "receipt",
        "ledger",
        "overlay",
        "index",
        "benchmark",
        "validation-python",
        "validation-rust",
        "frozen-r4",
        "frozen-r5",
    ):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    result = close_r5(
        seal=read(args.seal),
        gate=read(args.gate),
        receipt=read(args.receipt),
        ledger=read(args.ledger),
        overlay=read(args.overlay),
        index=read(args.index),
        benchmark=read(args.benchmark),
        validation_python=read(args.validation_python),
        validation_rust=read(args.validation_rust),
        frozen_r4=read(args.frozen_r4),
        frozen_r5=read(args.frozen_r5),
    )
    args.out.mkdir(parents=True)
    (args.out / "result.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result["status"] == "completed" else 2


if __name__ == "__main__":
    raise SystemExit(main())
