#!/usr/bin/env python3
"""Lock R10 retrieval, teacher, and INT8 student after validation gates."""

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
        raise ValueError("R10 Rust report has no case ledger")
    result = {}
    for row in rows:
        if not isinstance(row, Mapping):
            raise ValueError("R10 Rust case ledger row is invalid")
        case_id = str(row["case_id"])
        if case_id in result:
            raise ValueError(f"duplicate R10 case: {case_id}")
        result[case_id] = row
    return result


def paired(
    before: Mapping[str, object],
    after: Mapping[str, object],
) -> dict[str, object]:
    old = case_map(before)
    new = case_map(after)
    if old.keys() != new.keys():
        raise ValueError("R10 paired case identities differ")
    result = {}
    for span in ("two", "three"):
        counts = {
            "eligible": 0,
            "selected_wins": 0,
            "selected_losses": 0,
            "raw_wins": 0,
            "raw_losses": 0,
            "rank_differences": 0,
        }
        for case_id in old:
            left = old[case_id].get(span)
            right = new[case_id].get(span)
            if (left is None) != (right is None):
                raise ValueError(f"R10 {span} eligibility differs")
            if left is None:
                continue
            assert isinstance(left, Mapping) and isinstance(right, Mapping)
            counts["eligible"] += 1
            counts["selected_wins"] += int(
                not bool(left["selected"]) and bool(right["selected"])
            )
            counts["selected_losses"] += int(
                bool(left["selected"]) and not bool(right["selected"])
            )
            counts["raw_wins"] += int(
                not bool(left["raw"]) and bool(right["raw"])
            )
            counts["raw_losses"] += int(
                bool(left["raw"]) and not bool(right["raw"])
            )
            counts["rank_differences"] += int(
                left.get("selected_rank") != right.get("selected_rank")
            )
        counts["delta_selected_hits"] = (
            counts["selected_wins"] - counts["selected_losses"]
        )
        counts["delta_raw_hits"] = (
            counts["raw_wins"] - counts["raw_losses"]
        )
        result[span] = counts
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protocol-lock", type=Path, required=True)
    parser.add_argument("--atec-r9", type=Path, required=True)
    parser.add_argument("--atec-r10", type=Path, required=True)
    parser.add_argument("--bq-r9", type=Path, required=True)
    parser.add_argument("--bq-r10", type=Path, required=True)
    parser.add_argument("--general-r9", type=Path, required=True)
    parser.add_argument("--general-r10", type=Path, required=True)
    parser.add_argument("--student-off", type=Path, required=True)
    parser.add_argument("--student-on", type=Path, required=True)
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--index-manifest", type=Path, required=True)
    parser.add_argument("--teacher-metrics", type=Path, required=True)
    parser.add_argument("--student-metrics", type=Path, required=True)
    parser.add_argument("--ranker", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    lock = read_json(args.protocol_lock)
    if (
        lock.get("schema")
        != "cnime-nextword-r10-financial-transfer-protocol-lock-v1"
    ):
        raise ValueError("invalid R10 protocol lock")
    gate = lock["promotion_gate"]
    reports = {
        name: read_json(path)
        for name, path in (
            ("atec_r9", args.atec_r9),
            ("atec_r10", args.atec_r10),
            ("bq_r9", args.bq_r9),
            ("bq_r10", args.bq_r10),
            ("general_r9", args.general_r9),
            ("general_r10", args.general_r10),
            ("student_off", args.student_off),
            ("student_on", args.student_on),
        )
    }
    atec = paired(reports["atec_r9"], reports["atec_r10"])
    bq = paired(reports["bq_r9"], reports["bq_r10"])
    general = paired(reports["general_r9"], reports["general_r10"])
    student = paired(reports["student_off"], reports["student_on"])
    teacher = read_json(args.teacher_metrics)
    student_metrics = read_json(args.student_metrics)
    index_manifest = read_json(args.index_manifest)
    index_increment = args.index.stat().st_size - int(
        lock["r9_baseline"]["index"]["bytes"]
    )
    retrieval_checks = {
        "atec_selected_gain": int(
            atec["two"]["delta_selected_hits"]
        )
        >= int(gate["minimum_atec_validation_two_word_selected_gain"]),
        "atec_no_loss": all(
            int(atec[span][name]) == 0
            for span in ("two", "three")
            for name in ("selected_losses", "raw_losses")
        ),
        "bq_no_loss": all(
            int(bq[span][name]) == 0
            for span in ("two", "three")
            for name in ("selected_losses", "raw_losses")
        ),
        "general_exact_parity": all(
            int(general[span][name]) == 0
            for span in ("two", "three")
            for name in (
                "selected_wins",
                "selected_losses",
                "raw_wins",
                "raw_losses",
                "rank_differences",
            )
        ),
        "index_hash": index_manifest.get("output_sha256")
        == sha256_file(args.index),
        "index_size": args.index.stat().st_size
        <= int(gate["maximum_index_bytes"]),
        "index_increment": index_increment
        <= int(gate["maximum_incremental_index_bytes"]),
        "pool": int(reports["atec_r10"]["maximum_selected_pool_size"])
        <= int(gate["maximum_pool"]),
        "memory": int(reports["atec_r10"]["peak_working_set_bytes"])
        <= int(gate["maximum_peak_working_set_bytes"]),
        "throughput": float(reports["atec_r10"]["cases_per_second"])
        >= float(gate["minimum_rust_cases_per_second"]),
    }
    teacher_checks = {
        "schema": teacher.get("schema")
        == "cnime-nextword-r10-teacher-selection-v1",
        "test_isolation": teacher.get("atec_test_read") is False,
        "old_parameter_parity": teacher.get(
            "shared_and_prior_domain_parameter_parity"
        )
        is True,
        "atec_recall_at_64": float(
            teacher["delta"]["atec"]["recall_at_64"]
        )
        >= float(gate["minimum_atec_teacher_recall_at_64_delta"]),
        "bq_recall_at_64": float(
            teacher["delta"]["bq"]["recall_at_64"]
        )
        >= float(gate["minimum_bq_teacher_recall_at_64_delta"]),
    }
    student_checks = {
        "schema": student_metrics.get("schema")
        == "cnime-nextword-r10-int8-shortlist-v1",
        "full_train": student_metrics.get(
            "full_reachable_train_cases"
        )
        is True
        and student_metrics.get("training_position_cap") is None,
        "test_isolation": student_metrics.get("atec_test_read") is False,
        "runtime_used": reports["student_on"].get(
            "int8_ranker_used"
        )
        is True,
        "membership_no_loss": all(
            int(student[span]["selected_losses"]) == 0
            and int(student[span]["raw_losses"]) == 0
            for span in ("two", "three")
        ),
        "model_hash": student_metrics["outputs"]["model"]["sha256"]
        == sha256_file(args.ranker),
        "model_size": args.ranker.stat().st_size
        <= int(gate["maximum_int8_ranker_bytes"]),
    }
    if not all(retrieval_checks.values()):
        raise SystemExit("R10 retrieval validation gates failed")
    if not all(teacher_checks.values()):
        raise SystemExit("R10 teacher validation gates failed")
    if not all(student_checks.values()):
        raise SystemExit("R10 student validation gates failed")
    result = {
        "schema": "cnime-nextword-r10-validation-selection-v1",
        "milestone": "M0.8/Q1.5-R10-09",
        "status": "selected_for_one_shot_atec_test",
        "configuration_locked": True,
        "atec_test_read": False,
        "paired": {
            "atec_r9_vs_r10": atec,
            "bq_r9_vs_r10": bq,
            "general_r9_vs_r10": general,
            "student_off_vs_on": student,
        },
        "retrieval_checks": retrieval_checks,
        "teacher_checks": teacher_checks,
        "student_checks": student_checks,
        "resources": {
            "index_bytes": args.index.stat().st_size,
            "index_incremental_bytes": index_increment,
            "ranker_bytes": args.ranker.stat().st_size,
            "pool": reports["atec_r10"]["maximum_selected_pool_size"],
            "peak_working_set_bytes": reports["atec_r10"][
                "peak_working_set_bytes"
            ],
            "cases_per_second": reports["atec_r10"][
                "cases_per_second"
            ],
        },
        "selected": {
            "index": {
                "path": str(args.index.resolve()),
                "sha256": sha256_file(args.index),
            },
            "ranker": {
                "path": str(args.ranker.resolve()),
                "sha256": sha256_file(args.ranker),
            },
            "teacher": teacher["outputs"],
        },
        "evidence": {
            name: {
                "path": str(path.resolve()),
                "sha256": sha256_file(path),
            }
            for name, path in vars(args).items()
            if isinstance(path, Path) and name != "out"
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
