#!/usr/bin/env python3
"""Create the one-shot R8 frozen gate from locked validation evidence."""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Mapping
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r5_frozen import sha256_file
from cnime_train.r8_frozen import (
    GATE_SCHEMA,
    load_source_lock,
    verify_seal,
)


def read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def verify_generation_lock(
    source_lock: Mapping[str, object],
) -> dict[str, object]:
    evidence = source_lock.get("generation_lock")
    if not isinstance(evidence, Mapping):
        raise ValueError("R8 source lock has no generation evidence")
    r7_gate = Path(str(evidence["r7_gate_path"]))
    runtime_manifest = Path(str(evidence["current_runtime_manifest_path"]))
    if (
        sha256_file(r7_gate) != str(evidence["r7_gate_sha256"])
        or sha256_file(runtime_manifest)
        != str(evidence["current_runtime_manifest_sha256"])
    ):
        raise ValueError("R8 generation evidence changed")
    gate = read_json(r7_gate)
    current = read_json(runtime_manifest)
    generation = gate.get("generation_lock")
    if not isinstance(generation, Mapping):
        raise ValueError("R7 gate has no locked generation configuration")
    inputs = generation.get("inputs")
    if (
        generation.get("device") != "cuda"
        or not isinstance(inputs, Mapping)
        or generation.get("checks", {}).get("output_deterministic") is not True
    ):
        raise ValueError("R8 aligned generation lock is incomplete")
    for name in ("model", "config", "vocab", "causal_index"):
        item = inputs.get(name)
        if not isinstance(item, Mapping):
            raise ValueError(f"R8 generation input missing: {name}")
        if sha256_file(Path(str(item["path"]))) != str(item["sha256"]):
            raise ValueError(f"R8 generation input changed: {name}")
    if (
        current.get("candidate_config_sha256")
        != generation.get("candidate_config_sha256")
        or current.get("candidate_config") != generation.get("candidate_config")
    ):
        raise ValueError("R8 current generator differs from locked R7 generator")
    result = dict(generation)
    result["runtime"] = current["runtime"]
    result["runtime_manifest"] = {
        "path": str(runtime_manifest.resolve()),
        "sha256": sha256_file(runtime_manifest),
    }
    result["domain_compatibility"] = evidence["domain_compatibility"]
    result["domain_mapping_locked_before_open"] = evidence[
        "domain_mapping_locked_before_open"
    ]
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--frozen-manifest", type=Path, required=True)
    parser.add_argument("--selection", type=Path, required=True)
    parser.add_argument("--selected-manifest", type=Path, required=True)
    parser.add_argument("--selected-index", type=Path, required=True)
    parser.add_argument("--selected-report", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    seal = verify_seal(args.frozen_manifest)
    source_lock_path = Path(str(seal["source_lock"]["path"]))
    source_lock = load_source_lock(source_lock_path)
    locked = source_lock["validation_selection"]
    assert isinstance(locked, Mapping)
    supplied = {
        "selection": (args.selection, locked["sha256"]),
        "selected_index": (
            args.selected_index,
            locked["selected_index_sha256"],
        ),
        "selected_report": (
            args.selected_report,
            locked["selected_validation_report_sha256"],
        ),
    }
    for name, (path, expected) in supplied.items():
        if sha256_file(path) != str(expected):
            raise ValueError(f"R8 locked {name} changed")

    selection = read_json(args.selection)
    index = read_json(args.selected_manifest)
    report = read_json(args.selected_report)
    selected = selection.get("selected")
    if not isinstance(selected, Mapping):
        raise ValueError("R8 validation selection has no winner")
    checks = selected.get("checks")
    if not isinstance(checks, Mapping):
        raise ValueError("R8 validation selection has no checks")
    validation_checks = {
        "selection_configuration_locked": selection.get(
            "configuration_locked"
        )
        is True,
        "frozen_not_used_for_selection": selection.get(
            "frozen_used_for_selection"
        )
        is False,
        "selected_candidate_eligible": selected.get("eligible") is True,
        "all_selected_checks": all(value is True for value in checks.values()),
        "selected_manifest_hash": selected.get("manifest", {}).get("sha256")
        == sha256_file(args.selected_manifest),
        "selected_report_hash": selected.get("report", {}).get("sha256")
        == sha256_file(args.selected_report),
        "selected_index_hash": index.get("output_sha256")
        == sha256_file(args.selected_index),
    }
    resource = source_lock["resource_gate"]
    assert isinstance(resource, Mapping)
    resource_checks = {
        "index_size": int(args.selected_index.stat().st_size)
        <= int(resource["maximum_index_bytes"]),
        "mapped_size": int(report["mapped_bytes"])
        == args.selected_index.stat().st_size,
        "batch_peak_memory": int(report["peak_working_set_bytes"])
        <= int(resource["maximum_peak_working_set_bytes"]),
        "batch_throughput": float(report["cases_per_second"])
        >= float(resource["minimum_rust_cases_per_second"]),
        "pool_limit": int(report["maximum_selected_pool_size"])
        <= int(resource["maximum_pool"]),
    }
    if not all(validation_checks.values()) or not all(
        resource_checks.values()
    ):
        raise SystemExit("R8 frozen authorization gates failed")
    generation = verify_generation_lock(source_lock)
    gate = {
        "schema": GATE_SCHEMA,
        "milestone": "M0.8/Q1.5-R8-06",
        "frozen_manifest_sha256": sha256_file(args.frozen_manifest),
        "frozen_cases_sha256": seal["cases"]["sha256"],
        "validation_gates_passed": True,
        "resource_gates_passed": True,
        "configuration_locked": True,
        "generation_configuration_locked": True,
        "frozen_used_for_selection": False,
        "source_family_independent": True,
        "prior_frozen_opens": 0,
        "validation_checks": validation_checks,
        "resource_checks": resource_checks,
        "generation_lock": generation,
        "locked_index": {
            "path": str(args.selected_index.resolve()),
            "sha256": sha256_file(args.selected_index),
        },
        "evidence": {
            name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
            for name, path in (
                ("selection", args.selection),
                ("selected_manifest", args.selected_manifest),
                ("selected_report", args.selected_report),
            )
        },
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(
        json.dumps(gate, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(
        json.dumps(
            {
                "schema": gate["schema"],
                "validation_checks": validation_checks,
                "resource_checks": resource_checks,
                "source_family_independent": True,
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
