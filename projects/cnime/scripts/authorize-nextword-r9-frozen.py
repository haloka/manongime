#!/usr/bin/env python3
"""Create the one-shot R9 frozen gate from locked validation evidence."""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Mapping
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r5_frozen import sha256_file
from cnime_train.r9_frozen import GATE_SCHEMA, load_source_lock, verify_seal


def read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--frozen-manifest", type=Path, required=True)
    parser.add_argument("--source-lock", type=Path, required=True)
    parser.add_argument("--selection", type=Path, required=True)
    parser.add_argument("--selected-index", type=Path, required=True)
    parser.add_argument("--selected-index-manifest", type=Path, required=True)
    parser.add_argument("--selected-report", type=Path, required=True)
    parser.add_argument("--teacher-metrics", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    seal = verify_seal(args.frozen_manifest)
    lock = load_source_lock(args.source_lock)
    selection = read_json(args.selection)
    report = read_json(args.selected_report)
    index_manifest = read_json(args.selected_index_manifest)
    teacher = read_json(args.teacher_metrics)
    locked_selection = lock["validation_selection"]
    locked_config = lock["selected_configuration"]
    assert isinstance(locked_selection, Mapping)
    assert isinstance(locked_config, Mapping)
    supplied = {
        "selection": (args.selection, locked_selection["sha256"]),
        "index": (args.selected_index, locked_config["index"]["sha256"]),
        "index_manifest": (
            args.selected_index_manifest,
            locked_config["index_manifest"]["sha256"],
        ),
        "report": (
            args.selected_report,
            locked_config["validation_report"]["sha256"],
        ),
    }
    hash_checks = {
        name: sha256_file(path) == str(expected)
        for name, (path, expected) in supplied.items()
    }
    retrieval_checks = selection.get("retrieval_checks")
    teacher_checks = selection.get("teacher_checks")
    validation_checks = {
        "selection_locked": selection.get("configuration_locked") is True,
        "frozen_not_used": selection.get("frozen_used_for_selection") is False,
        "retrieval_checks": isinstance(retrieval_checks, Mapping)
        and all(value is True for value in retrieval_checks.values()),
        "teacher_checks": isinstance(teacher_checks, Mapping)
        and all(value is True for value in teacher_checks.values()),
        "all_hashes": all(hash_checks.values()),
    }
    teacher_gate = (
        teacher.get("schema") == "cnime-nextword-r9-domain-adapter-v1"
        and teacher.get("gpu_training_used") is True
        and teacher.get("shared_and_prior_domain_parameter_parity") is True
        and float(teacher["delta"]["recall_at_3"]) >= 0
        and float(teacher["delta"]["recall_at_64"]) >= 0
    )
    resource = lock["resource_gate"]
    assert isinstance(resource, Mapping)
    resource_checks = {
        "index_size": args.selected_index.stat().st_size
        <= int(resource["maximum_index_bytes"]),
        "mapped_size": int(report["mapped_bytes"])
        == args.selected_index.stat().st_size,
        "peak_memory": int(report["peak_working_set_bytes"])
        <= int(resource["maximum_peak_working_set_bytes"]),
        "throughput": float(report["cases_per_second"])
        >= float(resource["minimum_rust_cases_per_second"]),
        "pool": int(report["maximum_selected_pool_size"])
        <= int(resource["maximum_pool"]),
        "compact_layout": index_manifest.get("mmap_layout") is True
        and int(index_manifest["candidate_record_bytes"]) == 4,
    }
    if (
        not all(validation_checks.values())
        or not teacher_gate
        or not all(resource_checks.values())
    ):
        raise SystemExit("R9 frozen authorization gates failed")
    gate = {
        "schema": GATE_SCHEMA,
        "milestone": "M0.8/Q1.5-R9-10",
        "frozen_manifest_sha256": sha256_file(args.frozen_manifest),
        "frozen_cases_sha256": seal["cases"]["sha256"],
        "validation_gates_passed": True,
        "teacher_gates_passed": True,
        "resource_gates_passed": True,
        "configuration_locked": True,
        "generation_configuration_locked": True,
        "frozen_used_for_selection": False,
        "source_family_independent": True,
        "bank_specific_retrieval_scoped": (
            lock["generation_lock"]["retrieval_domain_mapping"] == {}
        ),
        "prior_frozen_opens": 0,
        "validation_checks": validation_checks,
        "resource_checks": resource_checks,
        "generation_lock": lock["generation_lock"],
        "locked_index": {
            "path": str(args.selected_index.resolve()),
            "sha256": sha256_file(args.selected_index),
        },
        "evidence": {
            name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
            for name, path in (
                ("selection", args.selection),
                ("selected_index_manifest", args.selected_index_manifest),
                ("selected_report", args.selected_report),
                ("teacher_metrics", args.teacher_metrics),
            )
        },
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(
        json.dumps(gate, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(gate, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
