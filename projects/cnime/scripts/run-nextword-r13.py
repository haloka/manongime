#!/usr/bin/env python3
"""Reproducible R13 source, inventory, validation, selection and export CLI."""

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
    load_inventory as load_r10_inventory,
    select_protected_overlay,
)
from cnime_train.r13_recall import (
    build_inventory,
    build_source_lock,
    build_validation,
    load_inventory,
    merge_protected_overlay,
    read_json,
    select_grid,
    select_overlay,
)
from cnime_train.r8_tail import (
    load_tail_context_inventory,
    select_tail_context_overlay,
)
from cnime_train.r9_bank import load_inventory as load_r9_inventory

DEFAULT_PROTOCOL = ROOT / "experiments" / "nextword-r13" / "protocol.lock.json"
DEFAULT_SOURCE_LOCK = ROOT / "experiments" / "nextword-r13" / "sources.lock.json"
DEFAULT_RUN = ROOT / "data-local" / "runs" / "nextword-r13"


def _active_file(asset_id: str, filename: str) -> Path:
    active = read_json(ROOT / "data-local" / "active-assets.json")
    matches = [
        row
        for row in active["assets"]
        if row.get("asset_id") == asset_id
    ]
    if len(matches) != 1:
        raise ValueError(f"active asset is not unique: {asset_id}")
    kind = {
        "nextword-phrase-index": "indexes",
        "general-regression-validation": "datasets",
        "bank-regression-validation": "datasets",
        "atec-regression-validation": "datasets",
    }[asset_id]
    return (
        ROOT
        / "data-local"
        / kind
        / asset_id
        / str(matches[0]["content_id"])
        / "files"
        / filename
    ).resolve(strict=True)


def _legacy(name: str) -> Path:
    return (
        ROOT
        / "artifacts"
        / "quality"
        / "accuracy-association-v5"
        / name
    )


def export_selected(
    protocol: Path,
    inventory_path: Path,
    selection_path: Path,
    output_directory: Path,
) -> dict[str, object]:
    output = output_directory / "phrase-index.cpi"
    fixture = output_directory / "parity-fixture.jsonl"
    manifest_path = output_directory / "manifest.json"
    for path in (output, fixture, manifest_path):
        if path.exists():
            raise FileExistsError(f"R13 export exists: {path}")
    selected = read_json(selection_path)
    if selected.get("promotion_gate_passed") is not True:
        raise ValueError("R13 validation selection did not pass")
    parameters = selected["selected"]
    addition = select_overlay(
        load_inventory(inventory_path),
        minimum_count=int(parameters["minimum_count"]),
        direct_candidates_per_key=int(
            parameters["direct_candidates_per_key"]
        ),
        context_candidates_per_key=int(
            parameters["context_candidates_per_key"]
        ),
    )

    r10_manifest_path = _legacy(
        "q1.5-r10-financial-min2-d64-c2-8-v1"
    ) / "manifest.json"
    r10_manifest = read_json(r10_manifest_path)
    active_index = _active_file(
        "nextword-phrase-index", "phrase-index.cpi"
    )
    if (
        sha256_file(active_index) != r10_manifest["output_sha256"]
        or active_index.stat().st_size != int(r10_manifest["bytes"])
    ):
        raise ValueError("active phrase index is not the promoted R10 baseline")

    r9_inventory_path = _legacy(
        "q1.5-r9-bank-inventory-v1"
    ) / "inventory.bin"
    r10_inventory_path = _legacy(
        "q1.5-r10-financial-inventory-v1"
    ) / "inventory.bin"
    r9_selection = r10_manifest["r9_selection"]
    financial_selection = r10_manifest["financial_selection"]
    financial = select_protected_overlay(
        load_r9_inventory(r9_inventory_path),
        load_r10_inventory(r10_inventory_path),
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
        direct_minimum_count=int(
            financial_selection["direct_minimum_count"]
        ),
        direct_candidates_per_key=int(
            financial_selection["direct_candidates_per_key"]
        ),
        context2_minimum_count=int(
            financial_selection["context2_minimum_count"]
        ),
        context2_candidates_per_key=int(
            financial_selection["context2_candidates_per_key"]
        ),
    )
    merged = merge_protected_overlay(financial, addition)

    r9_protocol = read_json(
        ROOT / "experiments" / "nextword-r9" / "protocol.lock.json"
    )
    r8 = r9_protocol["r8_baseline"]
    base_path = ROOT / str(r8["python_base_index"]["path"])
    tail_inventory_path = ROOT / str(r8["tail_inventory"]["path"])
    if (
        sha256_file(base_path) != r8["python_base_index"]["sha256"]
        or sha256_file(tail_inventory_path)
        != r8["tail_inventory"]["sha256"]
    ):
        raise ValueError("locked R8 reconstruction input changed")
    r8_selection = r8["selection"]
    tail = select_tail_context_overlay(
        load_tail_context_inventory(tail_inventory_path),
        context_minimum_count=int(
            r8_selection["context_minimum_count"]
        ),
        context_candidates_per_span=int(
            r8_selection["context_candidates_per_span"]
        ),
        include_tail_direct=bool(r8_selection["include_tail_direct"]),
    )
    index = load_phrase_index(base_path)
    index["association_direct"] = tail["association_direct"]
    index["association_context"] = tail["association_context"]
    index["domain_direct"] = merged["domain_direct"]
    index["domain_context2"] = merged["domain_context2"]
    output_directory.mkdir(parents=True, exist_ok=True)
    report = export_compact_phrase_index(
        index,
        source_index_path=base_path,
        output_path=output,
        fixture_path=fixture,
        manifest_path=manifest_path,
        direct_limit=128,
        context_limit=4,
        association_direct_limit=128,
        association_context_limit=2,
        domain_direct_limit=64
        + int(parameters["direct_candidates_per_key"]),
        domain_context_limit=8
        + int(parameters["context_candidates_per_key"]),
        fixture_queries=2048,
        maximum_bytes=1_073_741_824,
        milestone="M0.8/Q1.5-R13-06",
    )
    report["protocol"] = {
        "path": str(protocol.resolve()),
        "sha256": sha256_file(protocol),
    }
    report["baseline"] = {
        "path": str(active_index),
        "bytes": active_index.stat().st_size,
        "sha256": sha256_file(active_index),
    }
    report["selection"] = parameters
    report["protected_overlay"] = merged["selection"]
    report["r10_core_reconstructed_from_locked_inputs"] = True
    report["old_validation_membership_loss_by_construction"] = 0
    manifest_path.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol", type=Path, default=DEFAULT_PROTOCOL
    )
    parser.add_argument(
        "--source-lock", type=Path, default=DEFAULT_SOURCE_LOCK
    )
    parser.add_argument("--run-root", type=Path, default=DEFAULT_RUN)
    subparsers = parser.add_subparsers(dest="command", required=True)
    subparsers.add_parser("lock-sources")
    subparsers.add_parser("build-inventory")
    subparsers.add_parser("build-validation")
    subparsers.add_parser("select")
    subparsers.add_parser("export")
    subparsers.add_parser("all")
    args = parser.parse_args()

    protocol = args.protocol.resolve(strict=True)
    source_lock = args.source_lock.resolve()
    run = args.run_root.resolve()
    inventory = run / "inventory" / "inventory.bin"
    database = run / "inventory" / "inventory.sqlite"
    fingerprints = run / "inventory" / "train.text-sha256.txt"
    inventory_manifest = run / "inventory" / "manifest.json"
    validation = run / "validation" / "cases.jsonl"
    validation_manifest = run / "validation" / "manifest.json"
    selection = run / "selection.json"
    export_directory = run / "selected-index"

    commands = (
        (
            "lock-sources",
            "build-inventory",
            "build-validation",
            "select",
            "export",
        )
        if args.command == "all"
        else (args.command,)
    )
    report: dict[str, object] = {}
    for command in commands:
        if command == "lock-sources":
            report = build_source_lock(
                protocol,
                ROOT / "data-local",
                source_lock,
            )
        elif command == "build-inventory":
            report = build_inventory(
                protocol,
                source_lock.resolve(strict=True),
                database,
                inventory,
                fingerprints,
                inventory_manifest,
            )
        elif command == "build-validation":
            report = build_validation(
                protocol,
                source_lock.resolve(strict=True),
                fingerprints.resolve(strict=True),
                [
                    _active_file(
                        "general-regression-validation", "cases.jsonl"
                    ),
                    _active_file(
                        "bank-regression-validation", "cases.jsonl"
                    ),
                    _active_file(
                        "atec-regression-validation", "cases.jsonl"
                    ),
                ],
                validation,
                validation_manifest,
            )
        elif command == "select":
            report = select_grid(
                protocol,
                inventory.resolve(strict=True),
                _active_file("nextword-phrase-index", "phrase-index.cpi"),
                validation.resolve(strict=True),
                selection,
            )
        elif command == "export":
            report = export_selected(
                protocol,
                inventory.resolve(strict=True),
                selection.resolve(strict=True),
                export_directory,
            )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
