#!/usr/bin/env python3
"""Create the one-shot R7 frozen gate from validation and resource evidence."""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r5_frozen import sha256_file
from cnime_train.r7_frozen import GATE_SCHEMA, verify_seal


def read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def case_map(report: Mapping[str, object]) -> dict[str, Mapping[str, object]]:
    rows = report.get("case_results")
    if not isinstance(rows, Sequence):
        raise ValueError("R7 validation report has no case ledger")
    result = {}
    for row in rows:
        if not isinstance(row, Mapping):
            raise ValueError("R7 validation case is invalid")
        case_id = str(row["case_id"])
        if case_id in result:
            raise ValueError(f"duplicate R7 validation case: {case_id}")
        result[case_id] = row
    return result


def paired_validation(
    before: Mapping[str, object], after: Mapping[str, object]
) -> dict[str, object]:
    old = case_map(before)
    new = case_map(after)
    if old.keys() != new.keys():
        raise ValueError("R7 validation case identities differ")
    result: dict[str, object] = {}
    for span in ("two", "three"):
        selected_wins = selected_losses = raw_wins = raw_losses = eligible = 0
        for case_id in old:
            old_hit = old[case_id].get(span)
            new_hit = new[case_id].get(span)
            if (old_hit is None) != (new_hit is None):
                raise ValueError(f"R7 {span} eligibility differs")
            if old_hit is None:
                continue
            assert isinstance(old_hit, Mapping) and isinstance(new_hit, Mapping)
            eligible += 1
            selected_wins += int(
                not bool(old_hit["selected"]) and bool(new_hit["selected"])
            )
            selected_losses += int(
                bool(old_hit["selected"]) and not bool(new_hit["selected"])
            )
            raw_wins += int(not bool(old_hit["raw"]) and bool(new_hit["raw"]))
            raw_losses += int(bool(old_hit["raw"]) and not bool(new_hit["raw"]))
        result[span] = {
            "eligible": eligible,
            "selected_wins": selected_wins,
            "selected_losses": selected_losses,
            "delta_selected_hits": selected_wins - selected_losses,
            "raw_wins": raw_wins,
            "raw_losses": raw_losses,
            "delta_raw_hits": raw_wins - raw_losses,
        }
    return result


def verify_generation_lock(
    r6_gate: Mapping[str, object],
) -> dict[str, object]:
    generation = r6_gate.get("generation_lock")
    if not isinstance(generation, Mapping):
        raise ValueError("R6 gate has no aligned generation lock")
    inputs = generation.get("inputs")
    if (
        generation.get("device") != "cuda"
        or not isinstance(inputs, Mapping)
        or generation.get("checks", {}).get("output_deterministic") is not True
    ):
        raise ValueError("aligned generation lock is incomplete")
    for name in ("model", "config", "vocab", "causal_index"):
        evidence = inputs.get(name)
        if not isinstance(evidence, Mapping):
            raise ValueError(f"generation input missing: {name}")
        path = Path(str(evidence["path"]))
        if sha256_file(path) != str(evidence["sha256"]):
            raise ValueError(f"generation input changed: {name}")
    return dict(generation)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--frozen-manifest", type=Path, required=True)
    parser.add_argument("--validation-r4", type=Path, required=True)
    parser.add_argument("--validation-r7", type=Path, required=True)
    parser.add_argument("--index-manifest", type=Path, required=True)
    parser.add_argument("--locked-index", type=Path, required=True)
    parser.add_argument("--generation-lock-gate", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    seal = verify_seal(args.frozen_manifest)
    r4 = read_json(args.validation_r4)
    r7 = read_json(args.validation_r7)
    index = read_json(args.index_manifest)
    paired = paired_validation(r4, r7)
    quality = seal["validation_promotion_gate"]
    resource = seal["resource_gate"]
    assert isinstance(quality, Mapping) and isinstance(resource, Mapping)
    validation_checks = {
        "paired_split_validation": r4.get("split")
        == r7.get("split")
        == "validation",
        "paired_case_count": int(r4["cases"]) == int(r7["cases"]) >= 4096,
        "no_selected_regression": all(
            int(paired[span]["selected_losses"]) == 0
            for span in ("two", "three")
        ),
        "no_raw_regression": all(
            int(paired[span]["raw_losses"]) == 0
            for span in ("two", "three")
        ),
        "minimum_two_selected_gain": int(
            paired["two"]["delta_selected_hits"]
        )
        >= int(quality["minimum_two_selected_gain_hits"]),
        "minimum_three_selected_gain": int(
            paired["three"]["delta_selected_hits"]
        )
        >= int(quality["minimum_three_selected_gain_hits"]),
    }
    resource_checks = {
        "index_hash_locked": index.get("output_sha256")
        == sha256_file(args.locked_index),
        "release_size": int(index["bytes"])
        <= int(resource["maximum_release_bytes"]),
        "preferred_standard_size": int(index["bytes"])
        <= int(resource["preferred_standard_bytes"]),
        "mapped_size": int(r7["mapped_bytes"]) == int(index["bytes"]),
        "batch_peak_memory": int(r7["peak_working_set_bytes"])
        <= int(resource["maximum_peak_working_set_bytes"]),
        "batch_throughput": float(r7["cases_per_second"])
        >= float(resource["minimum_rust_cases_per_second"]),
        "pool_limit": int(r7["maximum_selected_pool_size"])
        <= int(resource["maximum_pool"]),
    }
    if not all(validation_checks.values()) or not all(
        resource_checks.values()
    ):
        raise SystemExit("R7 frozen authorization gates failed")
    generation = verify_generation_lock(read_json(args.generation_lock_gate))
    gate = {
        "schema": GATE_SCHEMA,
        "milestone": "M0.8/Q1.5-R7-06",
        "frozen_manifest_sha256": sha256_file(args.frozen_manifest),
        "frozen_cases_sha256": seal["cases"]["sha256"],
        "validation_gates_passed": True,
        "resource_gates_passed": True,
        "configuration_locked": True,
        "generation_configuration_locked": True,
        "frozen_used_for_selection": False,
        "source_family_independent": True,
        "prior_frozen_opens": 0,
        "paired_validation": paired,
        "validation_checks": validation_checks,
        "resource_checks": resource_checks,
        "generation_lock": generation,
        "locked_index": {
            "path": str(args.locked_index.resolve()),
            "sha256": sha256_file(args.locked_index),
        },
        "evidence": {
            name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
            for name, path in (
                ("validation_r4", args.validation_r4),
                ("validation_r7", args.validation_r7),
                ("index_manifest", args.index_manifest),
                ("generation_lock_gate", args.generation_lock_gate),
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
                "paired_validation": paired,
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
