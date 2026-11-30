#!/usr/bin/env python3
"""Lock R9 retrieval and native-domain teacher after validation gates."""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import sha256_file


def read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def case_map(
    report: Mapping[str, object],
) -> dict[str, Mapping[str, object]]:
    rows = report.get("case_results")
    if not isinstance(rows, Sequence):
        raise ValueError("R9 report has no case ledger")
    result = {}
    for row in rows:
        if not isinstance(row, Mapping):
            raise ValueError("R9 case ledger row is invalid")
        case_id = str(row["case_id"])
        if case_id in result:
            raise ValueError(f"duplicate R9 case: {case_id}")
        result[case_id] = row
    return result


def paired(
    before: Mapping[str, object], after: Mapping[str, object]
) -> dict[str, object]:
    old = case_map(before)
    new = case_map(after)
    if old.keys() != new.keys():
        raise ValueError("R9 paired case identities differ")
    result = {}
    for span in ("two", "three"):
        values = {
            "selected_wins": 0,
            "selected_losses": 0,
            "raw_wins": 0,
            "raw_losses": 0,
        }
        for case_id in old:
            left = old[case_id].get(span)
            right = new[case_id].get(span)
            if (left is None) != (right is None):
                raise ValueError(f"R9 {span} eligibility differs")
            if left is None:
                continue
            assert isinstance(left, Mapping) and isinstance(right, Mapping)
            values["selected_wins"] += int(
                not bool(left["selected"]) and bool(right["selected"])
            )
            values["selected_losses"] += int(
                bool(left["selected"]) and not bool(right["selected"])
            )
            values["raw_wins"] += int(
                not bool(left["raw"]) and bool(right["raw"])
            )
            values["raw_losses"] += int(
                bool(left["raw"]) and not bool(right["raw"])
            )
        values["delta_selected_hits"] = (
            values["selected_wins"] - values["selected_losses"]
        )
        values["delta_raw_hits"] = (
            values["raw_wins"] - values["raw_losses"]
        )
        result[span] = values
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protocol-lock", type=Path, required=True)
    parser.add_argument("--r8-general", type=Path, required=True)
    parser.add_argument("--r9-general", type=Path, required=True)
    parser.add_argument("--r8-bank", type=Path, required=True)
    parser.add_argument("--r9-bank", type=Path, required=True)
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--index-manifest", type=Path, required=True)
    parser.add_argument("--teacher-metrics", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    lock = read_json(args.protocol_lock)
    gate = lock["promotion_gate"]
    r8_general = read_json(args.r8_general)
    r9_general = read_json(args.r9_general)
    r8_bank = read_json(args.r8_bank)
    r9_bank = read_json(args.r9_bank)
    index_manifest = read_json(args.index_manifest)
    teacher = read_json(args.teacher_metrics)
    general = paired(r8_general, r9_general)
    bank = paired(r8_bank, r9_bank)
    bank_gain = int(bank["two"]["delta_selected_hits"])
    incremental_bytes = int(r9_bank["mapped_bytes"]) - int(
        r8_bank["mapped_bytes"]
    )
    bytes_per_hit = incremental_bytes / max(bank_gain, 1)
    retrieval_checks = {
        "general_no_raw_or_selected_regression": all(
            int(general[span][name]) == 0
            for span in ("two", "three")
            for name in (
                "selected_wins",
                "selected_losses",
                "raw_wins",
                "raw_losses",
            )
        ),
        "bank_no_raw_or_selected_regression": all(
            int(bank[span]["selected_losses"]) == 0
            and int(bank[span]["raw_losses"]) == 0
            for span in ("two", "three")
        ),
        "minimum_bank_selected_gain": bank_gain
        >= int(gate["minimum_bank_validation_selected_gain"]),
        "index_hash": index_manifest.get("output_sha256")
        == sha256_file(args.index),
        "index_size": args.index.stat().st_size
        <= int(gate["maximum_index_bytes"]),
        "incremental_size": incremental_bytes
        <= int(gate["maximum_incremental_index_bytes"]),
        "bytes_per_hit": bytes_per_hit
        <= int(gate["maximum_bytes_per_incremental_selected_hit"]),
        "pool": int(r9_bank["maximum_selected_pool_size"])
        <= int(gate["maximum_pool"]),
        "memory": int(r9_bank["peak_working_set_bytes"])
        <= int(gate["maximum_peak_working_set_bytes"]),
        "throughput": float(r9_bank["cases_per_second"])
        >= float(gate["minimum_rust_cases_per_second"]),
    }
    teacher_checks = {
        "schema": teacher.get("schema")
        == "cnime-nextword-r9-domain-adapter-v1",
        "gpu": teacher.get("gpu_training_used") is True,
        "old_parameter_parity": teacher.get(
            "shared_and_prior_domain_parameter_parity"
        )
        is True,
        "heldout_isolation": teacher.get("heldout_used_for_training")
        is False
        and teacher.get("r8_frozen_read") is False,
        "recall_at_3": float(teacher["delta"]["recall_at_3"])
        >= float(gate["minimum_native_teacher_recall_at_3_delta"]),
        "recall_at_64": float(teacher["delta"]["recall_at_64"])
        >= float(gate["minimum_native_teacher_recall_at_64_delta"]),
    }
    if not all(retrieval_checks.values()) or not all(
        teacher_checks.values()
    ):
        raise SystemExit("R9 validation promotion gates failed")
    result = {
        "schema": "cnime-nextword-r9-validation-selection-v1",
        "milestone": "M0.8/Q1.5-R9-08",
        "status": "selected_for_untouched_frozen_confirmation",
        "configuration_locked": True,
        "frozen_used_for_selection": False,
        "paired_general_r8_vs_r9": general,
        "paired_bank_r8_vs_r9": bank,
        "efficiency": {
            "incremental_bytes": incremental_bytes,
            "bank_incremental_selected_hits": bank_gain,
            "bytes_per_incremental_selected_hit": bytes_per_hit,
            "mapped_bytes": r9_bank["mapped_bytes"],
            "peak_working_set_bytes": r9_bank[
                "peak_working_set_bytes"
            ],
            "maximum_selected_pool_size": r9_bank[
                "maximum_selected_pool_size"
            ],
            "cases_per_second": r9_bank["cases_per_second"],
        },
        "teacher_delta": teacher["delta"],
        "retrieval_checks": retrieval_checks,
        "teacher_checks": teacher_checks,
        "selected": {
            "index": {
                "path": str(args.index.resolve()),
                "sha256": sha256_file(args.index),
            },
            "index_manifest": {
                "path": str(args.index_manifest.resolve()),
                "sha256": sha256_file(args.index_manifest),
            },
            "teacher_model": teacher["outputs"]["model"],
            "teacher_config": teacher["outputs"]["config"],
            "teacher_domains": teacher["outputs"]["domains"],
        },
        "evidence": {
            name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
            for name, path in (
                ("protocol_lock", args.protocol_lock),
                ("r8_general", args.r8_general),
                ("r9_general", args.r9_general),
                ("r8_bank", args.r8_bank),
                ("r9_bank", args.r9_bank),
                ("teacher_metrics", args.teacher_metrics),
            )
        },
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(result, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
