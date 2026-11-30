#!/usr/bin/env python3
"""Finalize Q1.5 R3 without reading frozen test evidence."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r3_closure import close_r3


def read_json(path: Path) -> dict[str, object]:
    return json.loads(path.read_text(encoding="utf-8"))


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--span-selection", type=Path, required=True)
    parser.add_argument("--ranker-training", type=Path, required=True)
    parser.add_argument("--ranker-selection", type=Path, required=True)
    parser.add_argument("--index-composition", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    result = close_r3(
        read_json(args.span_selection),
        read_json(args.ranker_training),
        read_json(args.ranker_selection),
        read_json(args.index_composition),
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
