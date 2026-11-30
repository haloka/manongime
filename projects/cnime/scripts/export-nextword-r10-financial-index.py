#!/usr/bin/env python3
"""Export a protected R10 BQ+ATEC overlay on the R8 compact baseline."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.compact_phrase_index import export_compact_phrase_index
from cnime_train.phrase_retrieval import load_phrase_index, sha256_file
from cnime_train.r10_financial import (
    load_inventory,
    load_protocol_lock,
    select_protected_overlay,
)
from cnime_train.r8_tail import (
    load_tail_context_inventory,
    select_tail_context_overlay,
)
from cnime_train.r9_bank import load_inventory as load_r9_inventory


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r10/protocol.lock.json",
    )
    parser.add_argument("--r9-inventory", type=Path, required=True)
    parser.add_argument("--r10-inventory", type=Path, required=True)
    parser.add_argument("--r9-index-manifest", type=Path, required=True)
    parser.add_argument("--direct-minimum-count", type=int, required=True)
    parser.add_argument("--direct-candidates-per-key", type=int, required=True)
    parser.add_argument("--context2-minimum-count", type=int, required=True)
    parser.add_argument(
        "--context2-candidates-per-key", type=int, required=True
    )
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    args = parser.parse_args()
    for output in (args.out, args.fixture, args.manifest):
        if output.exists():
            parser.error(f"output already exists: {output}")

    lock_path = args.protocol_lock.resolve(strict=True)
    lock = load_protocol_lock(lock_path)
    grid = lock["retrieval_grid"]
    if (
        args.direct_minimum_count not in grid["direct_minimum_count"]
        or args.direct_candidates_per_key
        not in grid["direct_candidates_per_key"]
        or args.context2_minimum_count
        not in grid["context2_minimum_count"]
        or args.context2_candidates_per_key
        not in grid["context2_candidates_per_key"]
    ):
        parser.error("selection is outside the locked R10 retrieval grid")

    root = lock_path.parents[2]
    r9_protocol_evidence = lock["sources"]["bq_train_union"][
        "protocol_lock"
    ]
    r9_lock_path = root / str(r9_protocol_evidence["path"])
    if (
        r9_lock_path.stat().st_size != int(r9_protocol_evidence["bytes"])
        or sha256_file(r9_lock_path) != r9_protocol_evidence["sha256"]
    ):
        raise ValueError("R10 locked R9 protocol changed")
    r9_lock = json.loads(r9_lock_path.read_text(encoding="utf-8"))
    r8 = r9_lock["r8_baseline"]
    base_path = root / str(r8["python_base_index"]["path"])
    r8_inventory_path = root / str(r8["tail_inventory"]["path"])
    for path, evidence in (
        (base_path, r8["python_base_index"]),
        (r8_inventory_path, r8["tail_inventory"]),
    ):
        if sha256_file(path) != evidence["sha256"]:
            raise ValueError(f"R10 locked R8 source changed: {path}")

    r8_selection = r8["selection"]
    r8_overlay = select_tail_context_overlay(
        load_tail_context_inventory(r8_inventory_path),
        context_minimum_count=int(
            r8_selection["context_minimum_count"]
        ),
        context_candidates_per_span=int(
            r8_selection["context_candidates_per_span"]
        ),
        include_tail_direct=bool(r8_selection["include_tail_direct"]),
    )
    r9_manifest = json.loads(
        args.r9_index_manifest.read_text(encoding="utf-8")
    )
    r9_selection = r9_manifest["bank_selection"]
    financial_overlay = select_protected_overlay(
        load_r9_inventory(args.r9_inventory.resolve(strict=True)),
        load_inventory(args.r10_inventory.resolve(strict=True)),
        baseline_direct_minimum_count=int(
            r9_selection["direct_minimum_count"]
        ),
        baseline_direct_candidates_per_key=int(
            r9_selection["direct_candidates_per_key"]
        ),
        baseline_context2_minimum_count=int(
            r9_selection["context2_minimum_count"]
        ),
        baseline_context2_candidates_per_key=int(
            r9_selection["context2_candidates_per_key"]
        ),
        direct_minimum_count=args.direct_minimum_count,
        direct_candidates_per_key=args.direct_candidates_per_key,
        context2_minimum_count=args.context2_minimum_count,
        context2_candidates_per_key=args.context2_candidates_per_key,
    )
    index = load_phrase_index(base_path)
    index["association_direct"] = r8_overlay["association_direct"]
    index["association_context"] = r8_overlay["association_context"]
    index["domain_direct"] = financial_overlay["domain_direct"]
    index["domain_context2"] = financial_overlay["domain_context2"]
    report = export_compact_phrase_index(
        index,
        source_index_path=base_path,
        output_path=args.out,
        fixture_path=args.fixture,
        manifest_path=args.manifest,
        direct_limit=128,
        context_limit=4,
        association_direct_limit=128,
        association_context_limit=2,
        domain_direct_limit=args.direct_candidates_per_key,
        domain_context_limit=args.context2_candidates_per_key,
        fixture_queries=1024,
        maximum_bytes=int(lock["promotion_gate"]["maximum_index_bytes"]),
        milestone="M0.8/Q1.5-R10-05",
    )
    report["protocol_lock"] = {
        "path": str(lock_path),
        "sha256": sha256_file(lock_path),
    }
    report["r9_inventory"] = {
        "path": str(args.r9_inventory.resolve()),
        "sha256": sha256_file(args.r9_inventory),
    }
    report["r10_inventory"] = {
        "path": str(args.r10_inventory.resolve()),
        "sha256": sha256_file(args.r10_inventory),
    }
    report["r8_selection"] = r8_overlay["selection"]
    report["r9_selection"] = r9_selection
    report["financial_selection"] = financial_overlay["selection"]
    args.manifest.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0 if report["size_gate_passed"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
