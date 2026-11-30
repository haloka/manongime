#!/usr/bin/env python3
"""Build and seal the candidate-independent R12 multi-source set."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r12_frozen import seal_total_frozen


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r12/protocol.lock.json",
    )
    parser.add_argument(
        "--source-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r12/frozen-sources.lock.json",
    )
    parser.add_argument("--source-root", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    manifest = seal_total_frozen(
        args.protocol_lock.resolve(strict=True),
        args.source_lock.resolve(strict=True),
        args.source_root.resolve(strict=True),
        args.out.resolve(),
        project_root=ROOT,
    )
    print(
        json.dumps(
            {
                "schema": manifest["schema"],
                "sources": manifest["sources"],
                "exclusions": manifest["exclusions"],
                "cases": manifest["cases"],
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
