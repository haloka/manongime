#!/usr/bin/env python3
"""Close R10 after the single authorized ATEC test opening."""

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
            raise ValueError(f"duplicate R10 test case: {case_id}")
        result[case_id] = row
    return result


def paired(
    before: Mapping[str, object],
    after: Mapping[str, object],
) -> dict[str, object]:
    old = case_map(before)
    new = case_map(after)
    if old.keys() != new.keys():
        raise ValueError("R10 paired test case identities differ")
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
                raise ValueError(f"R10 {span} test eligibility differs")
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
    parser.add_argument("--selection", type=Path, required=True)
    parser.add_argument("--test-manifest", type=Path, required=True)
    parser.add_argument("--generation-manifest", type=Path, required=True)
    parser.add_argument("--r9", type=Path, required=True)
    parser.add_argument("--r10", type=Path, required=True)
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--ranker", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    lock = read_json(args.protocol_lock)
    selection = read_json(args.selection)
    test_manifest = read_json(args.test_manifest)
    generation = read_json(args.generation_manifest)
    r9 = read_json(args.r9)
    r10 = read_json(args.r10)
    if (
        lock.get("schema")
        != "cnime-nextword-r10-financial-transfer-protocol-lock-v1"
        or selection.get("schema")
        != "cnime-nextword-r10-validation-selection-v1"
        or selection.get("status") != "selected_for_one_shot_atec_test"
        or selection.get("configuration_locked") is not True
    ):
        raise ValueError("R10 validation selection is not locked")
    if (
        test_manifest.get("schema")
        != "cnime-nextword-r10-atec-test-seal-v1"
        or test_manifest.get("test_open_count") != 1
        or test_manifest.get("maximum_test_opens") != 1
        or test_manifest.get("configuration_locked_before_open") is not True
        or test_manifest.get("used_for_training_or_selection") is not False
    ):
        raise ValueError("R10 ATEC test was not opened under the locked policy")
    if (
        generation.get("schema")
        != "cnime-nextword-r10-aligned-test-v1"
        or generation.get("split") != "r10-test"
        or generation.get("mode") != "r9"
        or generation.get("configuration_locked") is not True
        or generation.get("atec_test_read") is not True
        or generation["inputs"]["cases"]["sha256"]
        != test_manifest["output"]["sha256"]
        or generation["selection"]["sha256"]
        != sha256_file(args.selection)
    ):
        raise ValueError("R10 test generation did not use the sealed input")
    for name, report, ranker_used in (
        ("r9", r9, False),
        ("r10", r10, True),
    ):
        if (
            report.get("schema")
            != "cnime-nextword-r10-rust-batch-evaluation-v1"
            or report.get("split") != "r10-test"
            or report.get("r10_test_read") is not True
            or report.get("test_read") is not True
            or report.get("cases") != test_manifest.get("cases")
            or report.get("int8_ranker_used") is not ranker_used
        ):
            raise ValueError(f"invalid R10 {name} frozen report")

    index_sha = sha256_file(args.index)
    ranker_sha = sha256_file(args.ranker)
    if (
        selection["selected"]["index"]["sha256"] != index_sha
        or selection["selected"]["ranker"]["sha256"] != ranker_sha
        or int(r10["mapped_bytes"]) != args.index.stat().st_size
        or int(r10["int8_ranker_bytes"]) != args.ranker.stat().st_size
    ):
        raise ValueError("R10 frozen runtime artifacts changed after selection")

    comparison = paired(r9, r10)
    gate = lock["promotion_gate"]
    quality_checks = {
        "minimum_test_gain": int(
            comparison["two"]["delta_selected_hits"]
        )
        >= int(gate["minimum_atec_test_two_word_selected_gain"]),
        "two_word_no_loss": all(
            int(comparison["two"][name]) == 0
            for name in ("selected_losses", "raw_losses")
        ),
        "three_word_no_loss": all(
            int(comparison["three"][name]) == 0
            for name in ("selected_losses", "raw_losses")
        ),
    }
    resource_checks = {
        "index_size": args.index.stat().st_size
        <= int(gate["maximum_index_bytes"]),
        "ranker_size": args.ranker.stat().st_size
        <= int(gate["maximum_int8_ranker_bytes"]),
        "pool": int(r10["maximum_selected_pool_size"])
        <= int(gate["maximum_pool"]),
        "memory": int(r10["peak_working_set_bytes"])
        <= int(gate["maximum_peak_working_set_bytes"]),
        "throughput": float(r10["cases_per_second"])
        >= float(gate["minimum_rust_cases_per_second"]),
    }
    if not all(quality_checks.values()):
        raise SystemExit("R10 one-shot test quality gates failed")
    if not all(resource_checks.values()):
        raise SystemExit("R10 one-shot test resource gates failed")

    result = {
        "schema": "cnime-nextword-r10-closure-v1",
        "milestone": "M0.8/Q1.5-R10-11",
        "status": "promoted",
        "scope": "offline-retrieval-teacher-and-int8-shortlist-baseline",
        "product_pointer_changed": False,
        "ipc_changed": False,
        "manual_three_host_gate_triggered": False,
        "atec_test_open_count": 1,
        "configuration_locked_before_test": True,
        "validation": selection,
        "test": comparison,
        "quality_checks": quality_checks,
        "resource_checks": resource_checks,
        "resources": {
            "index_bytes": args.index.stat().st_size,
            "ranker_bytes": args.ranker.stat().st_size,
            "pool": r10["maximum_selected_pool_size"],
            "peak_working_set_bytes": r10["peak_working_set_bytes"],
            "cases_per_second": r10["cases_per_second"],
        },
        "selected": {
            "index_sha256": index_sha,
            "ranker_sha256": ranker_sha,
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
    print(
        json.dumps(
            {
                "schema": result["schema"],
                "status": result["status"],
                "test": result["test"],
                "quality_checks": quality_checks,
                "resource_checks": resource_checks,
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
