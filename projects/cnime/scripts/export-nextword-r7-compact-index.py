#!/usr/bin/env python3
"""Export the R4 base plus selected locked R7 direct-boundary sections."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.compact_phrase_index import export_compact_phrase_index
from cnime_train.phrase_retrieval import load_phrase_index
from cnime_train.r7_boundary import load_boundary_overlay


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-index", type=Path, required=True)
    parser.add_argument("--boundary-overlay", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--boundary-direct-limit-two", type=int, required=True)
    parser.add_argument("--boundary-direct-limit-three", type=int, required=True)
    parser.add_argument(
        "--boundary-minimum-count-two", type=int, default=1
    )
    parser.add_argument(
        "--boundary-minimum-count-three", type=int, default=1
    )
    parser.add_argument("--boundary-context-limit", type=int, default=4)
    parser.add_argument("--maximum-bytes", type=int, default=1073741824)
    args = parser.parse_args()
    for output in (args.out, args.fixture, args.manifest):
        if output.exists():
            parser.error(f"output already exists: {output}")
    if not 0 <= args.boundary_direct_limit_two <= 256:
        parser.error("two-word direct limit must be within [0, 256]")
    if not 0 <= args.boundary_direct_limit_three <= 256:
        parser.error("three-word direct limit must be within [0, 256]")
    if min(
        args.boundary_minimum_count_two,
        args.boundary_minimum_count_three,
    ) <= 0:
        parser.error("boundary minimum counts must be positive")
    index = load_phrase_index(args.base_index)
    overlay = load_boundary_overlay(args.boundary_overlay)
    selected_direct = {}
    for key, values in overlay["association_direct"].items():
        selected = []
        for span, limit, minimum_count in (
            (
                2,
                args.boundary_direct_limit_two,
                args.boundary_minimum_count_two,
            ),
            (
                3,
                args.boundary_direct_limit_three,
                args.boundary_minimum_count_three,
            ),
        ):
            selected.extend(
                [
                value
                for value in values
                if int(value[2]) == span
                and int(value[1]) >= minimum_count
                ][:limit]
            )
        if selected:
            selected_direct[key] = selected
    index["association_direct"] = selected_direct
    if overlay["association_context"]:
        index["association_context"] = overlay["association_context"]
    report = export_compact_phrase_index(
        index,
        source_index_path=args.base_index,
        output_path=args.out,
        fixture_path=args.fixture,
        manifest_path=args.manifest,
        direct_limit=128,
        context_limit=4,
        association_direct_limit=max(
            args.boundary_direct_limit_two,
            args.boundary_direct_limit_three,
            1,
        ),
        association_context_limit=args.boundary_context_limit,
        fixture_queries=1024,
        maximum_bytes=args.maximum_bytes,
        milestone="M0.8/Q1.5-R7-04",
    )
    report["boundary_overlay"] = str(args.boundary_overlay.resolve())
    report["boundary_overlay_schema"] = overlay["schema"]
    report["boundary_direct_limit_two"] = (
        args.boundary_direct_limit_two
    )
    report["boundary_direct_limit_three"] = (
        args.boundary_direct_limit_three
    )
    report["boundary_minimum_count_two"] = (
        args.boundary_minimum_count_two
    )
    report["boundary_minimum_count_three"] = (
        args.boundary_minimum_count_three
    )
    report["boundary_context_limit"] = args.boundary_context_limit
    args.manifest.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0 if report["size_gate_passed"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
