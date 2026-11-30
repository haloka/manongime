#!/usr/bin/env python3
"""Seal the disjoint, untouched R6 aligned-evaluation set."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r6_frozen import seal_independent_frozen


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--source-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r6/frozen-sources.lock.json",
    )
    parser.add_argument("--source-root", type=Path, required=True)
    parser.add_argument("--r5-manifest", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    manifest = seal_independent_frozen(
        args.source_lock.resolve(strict=True),
        args.source_root.resolve(strict=True),
        args.r5_manifest.resolve(strict=True),
        args.out.resolve(),
    )
    print(
        json.dumps(
            {
                "schema": manifest["schema"],
                "access_state": manifest["access_state"],
                "cases": manifest["cases"]["count"],
                "domains": manifest["cases"]["domains"],
                "r5_semantic_overlap": manifest["r5_exclusion"][
                    "final_semantic_overlap"
                ],
                "cases_sha256": manifest["cases"]["sha256"],
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
