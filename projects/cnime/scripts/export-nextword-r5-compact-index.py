#!/usr/bin/env python3
"""Export the R4 base plus train-only R5 tail layers to one mmap index."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.compact_phrase_index import export_compact_phrase_index
from cnime_train.phrase_retrieval import load_phrase_index
from cnime_train.r5_longtail import load_longtail_overlay


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-index", type=Path, required=True)
    parser.add_argument("--longtail-overlay", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    args = parser.parse_args()
    for output in (args.out, args.fixture, args.manifest):
        if output.exists():
            parser.error(f"output already exists: {output}")
    index = load_phrase_index(args.base_index)
    overlay = load_longtail_overlay(args.longtail_overlay)
    index["longtail_direct"] = overlay["longtail_direct"]
    index["longtail_context"] = overlay["longtail_context"]
    report = export_compact_phrase_index(
        index,
        source_index_path=args.base_index,
        output_path=args.out,
        fixture_path=args.fixture,
        manifest_path=args.manifest,
        direct_limit=128,
        context_limit=4,
        fixture_queries=1024,
    )
    report["longtail_overlay"] = str(args.longtail_overlay.resolve())
    report["longtail_overlay_schema"] = overlay["schema"]
    args.manifest.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0 if report["size_gate_passed"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
