#!/usr/bin/env python3
"""Seal candidate-independent R5 cases from pinned, independent CLUE sources."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r5_frozen import seal_independent_frozen


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--source-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r5/frozen-sources.lock.json",
    )
    parser.add_argument("--source-root", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    manifest = seal_independent_frozen(
        args.source_lock.resolve(strict=True),
        args.source_root.resolve(strict=True),
        args.out.resolve(),
    )
    summary = {
        "schema": manifest["schema"],
        "milestone": manifest["milestone"],
        "access_state": manifest["access_state"],
        "cases": manifest["cases"]["count"],
        "domains": manifest["cases"]["domains"],
        "cases_sha256": manifest["cases"]["sha256"],
    }
    print(json.dumps(summary, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
