#!/usr/bin/env python3
"""Export one locked R8 tail-context validation candidate."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.compact_phrase_index import export_compact_phrase_index
from cnime_train.phrase_retrieval import load_phrase_index
from cnime_train.r8_tail import (
    load_lock,
    load_tail_context_inventory,
    select_tail_context_overlay,
)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--source-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r8/tail-context.lock.json",
    )
    parser.add_argument("--inventory", type=Path, required=True)
    parser.add_argument("--context-minimum-count", type=int, required=True)
    parser.add_argument(
        "--context-candidates-per-span", type=int, required=True
    )
    parser.add_argument(
        "--include-tail-direct", choices=("true", "false"), required=True
    )
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    args = parser.parse_args()
    for output in (args.out, args.fixture, args.manifest):
        if output.exists():
            parser.error(f"output already exists: {output}")
    lock = load_lock(args.source_lock.resolve(strict=True))
    contract = lock["candidate_contract"]
    allowed_counts = {
        int(value)
        for value in contract[
            "validation_may_select_context_minimum_count"
        ]
    }
    allowed_capacities = {
        int(value)
        for value in contract[
            "validation_may_select_context_candidates_per_span"
        ]
    }
    include_tail = args.include_tail_direct == "true"
    if (
        args.context_minimum_count not in allowed_counts
        or args.context_candidates_per_span not in allowed_capacities
        or include_tail
        not in contract["validation_may_select_tail_direct"]
    ):
        parser.error("selection is outside the locked R8 validation grid")
    inventory = load_tail_context_inventory(
        args.inventory.resolve(strict=True)
    )
    selected = select_tail_context_overlay(
        inventory,
        context_minimum_count=args.context_minimum_count,
        context_candidates_per_span=args.context_candidates_per_span,
        include_tail_direct=include_tail,
    )
    root = args.source_lock.resolve().parents[2]
    base_path = root / str(
        lock["source_contract"]["base_index"]["path"]
    )
    index = load_phrase_index(base_path)
    index["association_direct"] = selected["association_direct"]
    index["association_context"] = selected["association_context"]
    report = export_compact_phrase_index(
        index,
        source_index_path=base_path,
        output_path=args.out,
        fixture_path=args.fixture,
        manifest_path=args.manifest,
        direct_limit=128,
        context_limit=4,
        association_direct_limit=(
            256 if include_tail else 128
        ),
        association_context_limit=args.context_candidates_per_span,
        fixture_queries=1024,
        maximum_bytes=int(
            lock["promotion_gate"]["maximum_standard_index_bytes"]
        ),
        milestone="M0.8/Q1.5-R8-03",
    )
    report["source_lock"] = str(args.source_lock.resolve())
    report["inventory"] = str(args.inventory.resolve())
    report["selection"] = selected["selection"]
    args.manifest.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0 if report["size_gate_passed"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
