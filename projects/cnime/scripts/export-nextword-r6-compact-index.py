#!/usr/bin/env python3
"""Export R4 base plus the selected R6 association layer."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.compact_phrase_index import export_compact_phrase_index
from cnime_train.phrase_retrieval import load_phrase_index
from cnime_train.r6_association import load_association_overlay


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-index", type=Path, required=True)
    parser.add_argument("--association-overlay", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--association-direct-limit", type=int, default=16)
    parser.add_argument("--association-context-limit", type=int, default=4)
    args = parser.parse_args()
    for output in (args.out, args.fixture, args.manifest):
        if output.exists():
            parser.error(f"output already exists: {output}")
    if min(
        args.association_direct_limit,
        args.association_context_limit,
    ) <= 0:
        parser.error("association limits must be positive")
    index = load_phrase_index(args.base_index)
    overlay = load_association_overlay(args.association_overlay)
    index["association_direct"] = overlay["association_direct"]
    index["association_context"] = overlay["association_context"]
    report = export_compact_phrase_index(
        index,
        source_index_path=args.base_index,
        output_path=args.out,
        fixture_path=args.fixture,
        manifest_path=args.manifest,
        direct_limit=128,
        context_limit=4,
        association_direct_limit=args.association_direct_limit,
        association_context_limit=args.association_context_limit,
        fixture_queries=1024,
    )
    report["association_overlay"] = str(args.association_overlay.resolve())
    report["association_overlay_schema"] = overlay["schema"]
    args.manifest.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0 if report["size_gate_passed"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
