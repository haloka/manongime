#!/usr/bin/env python3
"""Create the one-shot R5 frozen gate from validation and resource evidence."""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r5_frozen import GATE_SCHEMA, verify_seal


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--frozen-manifest", type=Path, required=True)
    parser.add_argument("--validation", type=Path, required=True)
    parser.add_argument("--rust-validation", type=Path, required=True)
    parser.add_argument("--index-manifest", type=Path, required=True)
    parser.add_argument("--benchmark", type=Path, required=True)
    parser.add_argument("--locked-index", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    seal = verify_seal(args.frozen_manifest)
    validation = read_json(args.validation)
    rust = read_json(args.rust_validation)
    index = read_json(args.index_manifest)
    benchmark = read_json(args.benchmark)
    validation_checks = {
        "python_quality_floor": validation.get("quality_floor_passed") is True,
        "python_pool_limit": validation.get("candidate_pool_gate_passed") is True,
        "rust_split_validation": rust.get("split") == "validation",
        "rust_did_not_read_frozen": rust.get("new_frozen_read") is False,
        "rust_two_raw_parity": int(rust["two"]["raw_hits"])
        == int(validation["upper_hits"]["two"]),
        "rust_two_selected_parity": int(rust["two"]["selected_hits"])
        == int(validation["hits"]["two"]),
        "rust_three_raw_parity": int(rust["three"]["raw_hits"])
        == int(validation["upper_hits"]["three"]),
        "rust_three_selected_parity": int(rust["three"]["selected_hits"])
        == int(validation["hits"]["three"]),
    }
    resource_checks = {
        "index_size": index.get("size_gate_passed") is True,
        "index_hash_locked": index.get("output_sha256")
        == sha256_file(args.locked_index),
        "query_memory": benchmark.get("memory_gate_passed") is True,
        "batch_peak_memory": int(rust["peak_working_set_bytes"])
        <= 320 * 1024 * 1024,
        "batch_throughput": float(rust["cases_per_second"]) >= 20.0,
        "pool_limit": int(rust["maximum_selected_pool_size"]) <= 512,
    }
    if not all(validation_checks.values()) or not all(resource_checks.values()):
        raise SystemExit("R5 frozen authorization gates failed")
    gate = {
        "schema": GATE_SCHEMA,
        "milestone": "M0.8/Q1.5-R5-04",
        "frozen_manifest_sha256": sha256_file(args.frozen_manifest),
        "frozen_cases_sha256": seal["cases"]["sha256"],
        "validation_gates_passed": True,
        "resource_gates_passed": True,
        "configuration_locked": True,
        "locked_index": {
            "path": str(args.locked_index.resolve()),
            "sha256": sha256_file(args.locked_index),
        },
        "frozen_used_for_selection": False,
        "prior_frozen_opens": 0,
        "validation_checks": validation_checks,
        "resource_checks": resource_checks,
        "evidence": {
            name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
            for name, path in (
                ("validation", args.validation),
                ("rust_validation", args.rust_validation),
                ("index_manifest", args.index_manifest),
                ("benchmark", args.benchmark),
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
                "validation_gates_passed": True,
                "resource_gates_passed": True,
                "configuration_locked": True,
                "frozen_manifest_sha256": gate["frozen_manifest_sha256"],
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
