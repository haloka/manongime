#!/usr/bin/env python3
"""Seal the different-source untouched R8 evaluation set."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r8_frozen import seal_independent_frozen


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--source-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r8/frozen-sources.lock.json",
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
                "access_state": manifest["access_state"],
                "different_source_family": manifest[
                    "different_source_family"
                ],
                "cases": manifest["cases"]["count"],
                "eligible": manifest["cases"]["eligible"],
                "prior_semantic_overlap": manifest[
                    "prior_frozen_exclusion"
                ]["final_semantic_overlap"],
                "cases_sha256": manifest["cases"]["sha256"],
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
