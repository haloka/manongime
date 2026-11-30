#!/usr/bin/env python3
"""Create the one-shot R6 frozen gate from paired validation evidence."""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from collections.abc import Mapping
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r6_frozen import GATE_SCHEMA, verify_seal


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


def canonical_sha256(value: object) -> str:
    encoded = json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode()
    return hashlib.sha256(encoded).hexdigest()


def paired_validation(
    before: Mapping[str, object],
    after: Mapping[str, object],
) -> dict[str, object]:
    result: dict[str, object] = {}
    positive = False
    for span in ("two", "three"):
        old = before[span]
        new = after[span]
        assert isinstance(old, Mapping) and isinstance(new, Mapping)
        if int(old["eligible"]) != int(new["eligible"]):
            raise ValueError(f"R6 validation {span} eligibility differs")
        raw_delta = int(new["raw_hits"]) - int(old["raw_hits"])
        selected_delta = int(new["selected_hits"]) - int(
            old["selected_hits"]
        )
        if raw_delta < 0 or selected_delta < 0:
            raise ValueError(f"R6 validation {span} regressed")
        positive = positive or selected_delta > 0
        result[span] = {
            "eligible": int(old["eligible"]),
            "r4_raw_hits": int(old["raw_hits"]),
            "r6_raw_hits": int(new["raw_hits"]),
            "raw_delta_hits": raw_delta,
            "r4_selected_hits": int(old["selected_hits"]),
            "r6_selected_hits": int(new["selected_hits"]),
            "selected_delta_hits": selected_delta,
        }
    if not positive:
        raise ValueError("R6 validation has no positive selected lift")
    return result


def generation_lock(
    first: Mapping[str, object],
    repeat: Mapping[str, object],
) -> dict[str, object]:
    checks = {
        "validation_only": first.get("split") == "validation",
        "configuration_locked": first.get("configuration_locked") is True,
        "cuda": first.get("device") == "cuda",
        "cuda_available": first.get("runtime", {}).get("cuda_available")
        is True,
        "did_not_read_frozen": all(
            first.get(name) is False
            for name in ("test_read", "r5_frozen_read", "r6_frozen_read")
        ),
        "candidate_config_repeat": first.get("candidate_config")
        == repeat.get("candidate_config"),
        "input_lock_repeat": first.get("inputs") == repeat.get("inputs"),
        "output_deterministic": first.get("output", {}).get("sha256")
        == repeat.get("output", {}).get("sha256"),
        "runtime_repeat": first.get("runtime") == repeat.get("runtime"),
    }
    if not all(checks.values()):
        raise ValueError("R6 aligned generation lock failed")
    return {
        "checks": checks,
        "candidate_config": first["candidate_config"],
        "candidate_config_sha256": canonical_sha256(
            first["candidate_config"]
        ),
        "inputs": first["inputs"],
        "runtime": first["runtime"],
        "device": first["device"],
        "device_name": first["device_name"],
        "preflight_output_sha256": first["output"]["sha256"],
    }


def model_inventory(directory: Path) -> list[dict[str, object]]:
    expected = ["model.json", *[f"order-{order}.bin" for order in range(1, 6)]]
    result = []
    for name in expected:
        path = directory / name
        if not path.is_file():
            raise ValueError(f"missing five-gram model file: {path}")
        result.append(
            {
                "path": str(path.resolve()),
                "bytes": path.stat().st_size,
                "sha256": sha256_file(path),
            }
        )
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--frozen-manifest", type=Path, required=True)
    parser.add_argument("--validation-r4", type=Path, required=True)
    parser.add_argument("--validation-r6", type=Path, required=True)
    parser.add_argument("--paired-summary", type=Path, required=True)
    parser.add_argument("--index-manifest", type=Path, required=True)
    parser.add_argument("--benchmark", type=Path, required=True)
    parser.add_argument("--aligned-preflight", type=Path, required=True)
    parser.add_argument("--aligned-repeat", type=Path, required=True)
    parser.add_argument("--fivegram-model", type=Path, required=True)
    parser.add_argument("--locked-index", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    seal = verify_seal(args.frozen_manifest)
    r4 = read_json(args.validation_r4)
    r6 = read_json(args.validation_r6)
    paired = read_json(args.paired_summary)
    index = read_json(args.index_manifest)
    benchmark = read_json(args.benchmark)
    aligned = read_json(args.aligned_preflight)
    repeat = read_json(args.aligned_repeat)
    paired_result = paired_validation(r4, r6)
    generation = generation_lock(aligned, repeat)

    validation_checks = {
        "paired_split_validation": r4.get("split")
        == r6.get("split")
        == "validation",
        "paired_case_count": int(r4["cases"]) == int(r6["cases"]) >= 4096,
        "did_not_read_frozen": all(
            report.get("new_frozen_read") is False
            for report in (r4, r6)
        ),
        "paired_summary_matches": all(
            int(paired["paired"][span]["net_selected"])
            == int(paired_result[span]["selected_delta_hits"])
            and int(paired["paired"][span]["selected_losses"]) == 0
            for span in ("two", "three")
        ),
        "no_selected_span_regression": True,
        "positive_selected_lift": sum(
            int(paired_result[span]["selected_delta_hits"])
            for span in ("two", "three")
        )
        > 0,
    }
    promotion = seal["promotion_gate"]
    assert isinstance(promotion, Mapping)
    resource_checks = {
        "index_size": index.get("size_gate_passed") is True
        and int(index["bytes"]) <= int(promotion["maximum_compact_bytes"]),
        "index_hash_locked": index.get("output_sha256")
        == sha256_file(args.locked_index),
        "query_memory": benchmark.get("memory_gate_passed") is True,
        "batch_peak_memory": int(r6["peak_working_set_bytes"])
        <= 320 * 1024 * 1024,
        "batch_throughput": float(r6["cases_per_second"])
        >= float(promotion["minimum_rust_cases_per_second"]),
        "pool_limit": int(r6["maximum_selected_pool_size"])
        <= int(promotion["maximum_pool"]),
    }
    if not all(validation_checks.values()) or not all(
        resource_checks.values()
    ):
        raise SystemExit("R6 frozen authorization gates failed")

    gate = {
        "schema": GATE_SCHEMA,
        "milestone": "M0.8/Q1.5-R6-05",
        "frozen_manifest_sha256": sha256_file(args.frozen_manifest),
        "frozen_cases_sha256": seal["cases"]["sha256"],
        "validation_gates_passed": True,
        "resource_gates_passed": True,
        "configuration_locked": True,
        "generation_configuration_locked": True,
        "frozen_used_for_selection": False,
        "prior_frozen_opens": 0,
        "source_family_independent": not bool(
            seal["same_source_family_as_r5"]
        ),
        "paired_validation": paired_result,
        "validation_checks": validation_checks,
        "resource_checks": resource_checks,
        "generation_lock": generation,
        "fivegram_model_inventory": model_inventory(args.fivegram_model),
        "locked_index": {
            "path": str(args.locked_index.resolve()),
            "sha256": sha256_file(args.locked_index),
        },
        "evidence": {
            name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
            for name, path in (
                ("validation_r4", args.validation_r4),
                ("validation_r6", args.validation_r6),
                ("paired_summary", args.paired_summary),
                ("index_manifest", args.index_manifest),
                ("benchmark", args.benchmark),
                ("aligned_preflight", args.aligned_preflight),
                ("aligned_repeat", args.aligned_repeat),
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
                "generation_configuration_locked": True,
                "source_family_independent": gate[
                    "source_family_independent"
                ],
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
