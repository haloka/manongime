#!/usr/bin/env python3
"""Freeze the full train-only causal stream and its boundary/OOV audit."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.causal_stream import build_causal_index, sha256_file


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--encoded", type=Path, required=True)
    parser.add_argument("--stage-manifest", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--block-sentences", type=int, default=4096)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    index = build_causal_index(
        args.encoded,
        args.stage_manifest,
        split="train",
        block_sentences=args.block_sentences,
    )
    args.out.mkdir(parents=True)
    index_path = args.out / "causal-index.json"
    index_path.write_text(
        json.dumps(index, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    report = {
        "schema": "cnime-nextword-causal-index-build-v1",
        "heldout_used_for_training": False,
        "index": str(index_path.resolve()),
        "index_bytes": index_path.stat().st_size,
        "index_sha256": sha256_file(index_path),
        "counts": index["counts"],
        "domains": index["domains"],
        "block_count": index["block_count"],
    }
    (args.out / "manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
