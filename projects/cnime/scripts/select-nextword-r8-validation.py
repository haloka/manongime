#!/usr/bin/env python3
"""Select the byte-efficient R8 validation profile from the locked grid."""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r5_frozen import sha256_file
from cnime_train.r8_tail import load_lock


def read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def case_map(report: Mapping[str, object]) -> dict[str, Mapping[str, object]]:
    rows = report.get("case_results")
    if not isinstance(rows, Sequence):
        raise ValueError("R8 report has no per-case ledger")
    result = {}
    for row in rows:
        if not isinstance(row, Mapping):
            raise ValueError("R8 report contains an invalid case ledger row")
        case_id = str(row["case_id"])
        if case_id in result:
            raise ValueError(f"duplicate R8 validation case: {case_id}")
        result[case_id] = row
    return result


def compare(
    baseline: Mapping[str, object],
    candidate: Mapping[str, object],
) -> dict[str, object]:
    old = case_map(baseline)
    new = case_map(candidate)
    if old.keys() != new.keys():
        raise ValueError("R8 validation case identities differ")
    spans = {}
    for span in ("two", "three"):
        selected_wins = selected_losses = raw_wins = raw_losses = 0
        for case_id, old_row in old.items():
            old_hit = old_row.get(span)
            new_hit = new[case_id].get(span)
            if (old_hit is None) != (new_hit is None):
                raise ValueError(f"R8 {span} eligibility differs")
            if old_hit is None:
                continue
            assert isinstance(old_hit, Mapping) and isinstance(new_hit, Mapping)
            selected_wins += int(
                not bool(old_hit["selected"]) and bool(new_hit["selected"])
            )
            selected_losses += int(
                bool(old_hit["selected"]) and not bool(new_hit["selected"])
            )
            raw_wins += int(not bool(old_hit["raw"]) and bool(new_hit["raw"]))
            raw_losses += int(bool(old_hit["raw"]) and not bool(new_hit["raw"]))
        spans[span] = {
            "selected_wins": selected_wins,
            "selected_losses": selected_losses,
            "delta_selected_hits": selected_wins - selected_losses,
            "raw_wins": raw_wins,
            "raw_losses": raw_losses,
            "delta_raw_hits": raw_wins - raw_losses,
        }
    return spans


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--source-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r8/tail-context.lock.json",
    )
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument(
        "--candidate-manifest", type=Path, action="append", required=True
    )
    parser.add_argument(
        "--candidate-report", type=Path, action="append", required=True
    )
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    if len(args.candidate_manifest) != len(args.candidate_report):
        parser.error("candidate manifest/report counts differ")
    lock = load_lock(args.source_lock.resolve(strict=True))
    validation = lock["locked_validation"]
    if (
        sha256_file(args.baseline)
        != validation["r7_lightweight_report_sha256"]
    ):
        raise ValueError("R8 validation baseline changed")
    baseline = read_json(args.baseline)
    baseline_bytes = int(
        Path(str(validation["r7_lightweight_index_path"])).stat().st_size
        if Path(str(validation["r7_lightweight_index_path"])).is_absolute()
        else (
            args.source_lock.resolve().parents[2]
            / str(validation["r7_lightweight_index_path"])
        ).stat().st_size
    )
    gate = lock["promotion_gate"]
    candidates = []
    for manifest_path, report_path in zip(
        args.candidate_manifest, args.candidate_report, strict=True
    ):
        manifest = read_json(manifest_path)
        report = read_json(report_path)
        paired = compare(baseline, report)
        total_gain = sum(
            int(paired[span]["delta_selected_hits"])
            for span in ("two", "three")
        )
        incremental_bytes = int(report["mapped_bytes"]) - baseline_bytes
        bytes_per_hit = (
            incremental_bytes / total_gain if total_gain > 0 else None
        )
        checks = {
            "no_raw_or_selected_regression": all(
                int(paired[span]["selected_losses"]) == 0
                and int(paired[span]["raw_losses"]) == 0
                for span in ("two", "three")
            ),
            "minimum_gain_each_span": all(
                int(paired[span]["delta_selected_hits"])
                >= int(gate["minimum_incremental_selected_gain_each_span"])
                for span in ("two", "three")
            ),
            "minimum_gain_total": total_gain
            >= int(gate["minimum_incremental_selected_gain_total"]),
            "maximum_bytes_per_hit": bytes_per_hit is not None
            and bytes_per_hit
            <= int(gate["maximum_bytes_per_incremental_selected_hit"]),
            "index_size": int(report["mapped_bytes"])
            <= int(gate["maximum_standard_index_bytes"]),
            "pool": int(report["maximum_selected_pool_size"])
            <= int(gate["maximum_pool"]),
            "memory": int(report["peak_working_set_bytes"])
            <= int(gate["maximum_peak_working_set_bytes"]),
            "throughput": float(report["cases_per_second"])
            >= float(gate["minimum_rust_cases_per_second"]),
        }
        candidates.append(
            {
                "name": manifest_path.parent.name,
                "manifest": {
                    "path": str(manifest_path.resolve()),
                    "sha256": sha256_file(manifest_path),
                },
                "report": {
                    "path": str(report_path.resolve()),
                    "sha256": sha256_file(report_path),
                },
                "selection": manifest["selection"],
                "paired": paired,
                "total_selected_gain": total_gain,
                "incremental_bytes": incremental_bytes,
                "bytes_per_incremental_selected_hit": bytes_per_hit,
                "preferred_cost": bytes_per_hit is not None
                and bytes_per_hit
                <= int(gate["preferred_bytes_per_incremental_selected_hit"]),
                "checks": checks,
                "eligible": all(checks.values()),
                "resource": {
                    name: report[name]
                    for name in (
                        "mapped_bytes",
                        "peak_working_set_bytes",
                        "maximum_selected_pool_size",
                        "cases_per_second",
                    )
                },
            }
        )
    eligible = [candidate for candidate in candidates if candidate["eligible"]]
    if not eligible:
        raise SystemExit("no R8 validation candidate passed the locked gates")
    selected = min(
        eligible,
        key=lambda candidate: (
            float(candidate["bytes_per_incremental_selected_hit"]),
            int(candidate["incremental_bytes"]),
            -int(candidate["total_selected_gain"]),
            str(candidate["name"]),
        ),
    )
    result = {
        "schema": "cnime-nextword-r8-validation-selection-v1",
        "milestone": "M0.8/Q1.5-R8-04",
        "configuration_locked": True,
        "frozen_used_for_selection": False,
        "source_lock": {
            "path": str(args.source_lock.resolve()),
            "sha256": sha256_file(args.source_lock),
        },
        "baseline": {
            "path": str(args.baseline.resolve()),
            "sha256": sha256_file(args.baseline),
            "mapped_bytes": baseline_bytes,
        },
        "candidates": candidates,
        "selected": selected,
        "selection_rule": (
            "minimum bytes per incremental selected hit among candidates "
            "passing all locked quality and resource gates"
        ),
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
                "selected": selected,
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
