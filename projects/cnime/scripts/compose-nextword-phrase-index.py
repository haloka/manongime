#!/usr/bin/env python3
"""Compose already-built next-word phrase-index retrieval layers."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import compose_phrase_index_layers


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-index", type=Path, required=True)
    parser.add_argument("--overlay-index", type=Path, required=True)
    parser.add_argument(
        "--layer",
        action="append",
        choices=("multi_direct", "multi_context"),
        required=True,
    )
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    report = compose_phrase_index_layers(
        args.base_index,
        args.overlay_index,
        args.out,
        layers=args.layer,
    )
    print(json.dumps(report, ensure_ascii=False), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
