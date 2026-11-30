#!/usr/bin/env python3
"""Finalize Q1.5 R4 after the locked frozen-test application."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r4_closure import close_r4


def read_json(path: Path) -> dict[str, object]:
    return json.loads(path.read_text(encoding="utf-8"))


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--validation", type=Path, required=True)
    parser.add_argument("--index-manifest", type=Path, required=True)
    parser.add_argument("--parity", type=Path, required=True)
    parser.add_argument("--audit", type=Path, required=True)
    parser.add_argument("--benchmark", type=Path, required=True)
    parser.add_argument("--frozen-test", type=Path, required=True)
    parser.add_argument(
        "--full-test-status",
        choices=("completed", "timeout", "not_run"),
        required=True,
    )
    parser.add_argument("--full-test-seconds", type=float, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    result = close_r4(
        read_json(args.validation),
        read_json(args.index_manifest),
        read_json(args.parity),
        read_json(args.audit),
        read_json(args.benchmark),
        read_json(args.frozen_test),
        full_test_status=args.full_test_status,
        full_test_seconds=args.full_test_seconds,
    )
    args.out.mkdir(parents=True)
    (args.out / "result.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(result, ensure_ascii=False), flush=True)
    return 0 if result["product_shadow_allowed"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
