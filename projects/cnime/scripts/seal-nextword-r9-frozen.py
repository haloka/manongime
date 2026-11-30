#!/usr/bin/env python3
"""Seal the different-source untouched R9 evaluation set."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r9_frozen import seal_independent_frozen


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--source-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r9/frozen-sources.lock.json",
    )
    parser.add_argument("--source-root", type=Path, required=True)
    parser.add_argument(
        "--prior-manifest", type=Path, action="append", required=True
    )
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    manifest = seal_independent_frozen(
        args.source_lock.resolve(strict=True),
        args.source_root.resolve(strict=True),
        [path.resolve(strict=True) for path in args.prior_manifest],
        args.out.resolve(),
    )
    print(
        json.dumps(
            {
                "schema": manifest["schema"],
                "cases": manifest["cases"],
                "prior_frozen_exclusion": manifest[
                    "prior_frozen_exclusion"
                ],
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
