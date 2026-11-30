#!/usr/bin/env python3
"""Select R11 from validation-only Rust rank reports."""

from __future__ import annotations

import argparse
import hashlib
import json
from collections import defaultdict
from pathlib import Path


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def load_report(path: Path) -> dict[str, object]:
    report = json.loads(path.read_text(encoding="utf-8"))
    forbidden = (
        "test_read",
        "new_frozen_read",
        "r5_frozen_read",
        "r6_frozen_read",
        "r7_frozen_read",
        "r8_frozen_read",
        "r9_frozen_read",
        "r10_test_read",
    )
    if any(report.get(name) is True for name in forbidden):
        raise ValueError(f"{path}: validation selection read a forbidden test")
    return report


def rank_metrics(report: dict[str, object]) -> dict[str, object]:
    domains: dict[str, dict[str, float]] = defaultdict(
        lambda: {
            "eligible": 0.0,
            "raw_hits": 0.0,
            "selected_hits": 0.0,
            "top1": 0.0,
            "top3": 0.0,
            "mrr": 0.0,
        }
    )
    membership = {}
    for row in report["case_results"]:
        value = row.get("two")
        if value is None:
            continue
        domain = str(row["domain"])
        target = domains[domain]
        target["eligible"] += 1
        target["raw_hits"] += int(value["raw"])
        target["selected_hits"] += int(value["selected"])
        rank = value["selected_rank"]
        if rank is not None:
            rank = int(rank)
            target["top1"] += int(rank == 1)
            target["top3"] += int(rank <= 3)
            target["mrr"] += 1.0 / rank
        membership[str(row["case_id"])] = (
            bool(value["raw"]),
            bool(value["selected"]),
        )
    output = {}
    for domain, values in sorted(domains.items()):
        eligible = max(1.0, values["eligible"])
        output[domain] = {
            "eligible": int(values["eligible"]),
            "raw_hits": int(values["raw_hits"]),
            "selected_hits": int(values["selected_hits"]),
            "top1": values["top1"] / eligible,
            "top3": values["top3"] / eligible,
            "mean_reciprocal_rank": values["mrr"] / eligible,
        }
    return {"domains": output, "membership": membership}


def compare_pair(
    baseline: dict[str, object],
    candidate: dict[str, object],
) -> dict[str, object]:
    left = rank_metrics(baseline)
    right = rank_metrics(candidate)
    if left["membership"] != right["membership"]:
        raise ValueError("R11 ranker changed validation candidate membership")
    if (
        baseline.get("membership_checksum") is None
        or baseline["membership_checksum"]
        != candidate.get("membership_checksum")
    ):
        raise ValueError("R11 ranker changed the exact selected candidate set")
    domains = {}
    for domain in sorted(left["domains"].keys() | right["domains"].keys()):
        before = left["domains"][domain]
        after = right["domains"][domain]
        domains[domain] = {
            "baseline": before,
            "candidate": after,
            "top1_delta": after["top1"] - before["top1"],
            "top3_delta": after["top3"] - before["top3"],
            "mrr_delta": (
                after["mean_reciprocal_rank"]
                - before["mean_reciprocal_rank"]
            ),
        }
    return {
        "candidate_membership_exact": True,
        "membership_checksum": candidate["membership_checksum"],
        "domains": domains,
        "runtime": {
            "baseline_cases_per_second": baseline["cases_per_second"],
            "candidate_cases_per_second": candidate["cases_per_second"],
            "candidate_peak_working_set_bytes": candidate[
                "peak_working_set_bytes"
            ],
            "candidate_ranker_bytes": candidate["int8_ranker_bytes"],
        },
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protocol-lock", type=Path, required=True)
    parser.add_argument("--training-metrics", type=Path, required=True)
    parser.add_argument("--general-heuristic", type=Path, required=True)
    parser.add_argument("--fusion-calibration", type=Path)
    for name in ("general", "bq", "atec"):
        parser.add_argument(f"--{name}-baseline", type=Path, required=True)
        parser.add_argument(f"--{name}-candidate", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    lock = json.loads(args.protocol_lock.read_text(encoding="utf-8"))
    training = json.loads(args.training_metrics.read_text(encoding="utf-8"))
    if (
        lock.get("schema")
        != "cnime-nextword-r11-multidomain-ranker-protocol-lock-v1"
        or training.get("schema")
        != "cnime-nextword-r11-multidomain-ranker-v1"
        or training.get("smoke_mode") is not False
        or training.get("forbidden_test_read") is not False
    ):
        raise ValueError("invalid full R11 validation selection inputs")
    comparisons = {}
    inputs = {}
    candidate_reports = {}
    for name in ("general", "bq", "atec"):
        baseline_path = getattr(args, f"{name}_baseline")
        candidate_path = getattr(args, f"{name}_candidate")
        candidate_report = load_report(candidate_path)
        comparisons[name] = compare_pair(
            load_report(baseline_path),
            candidate_report,
        )
        candidate_reports[name] = candidate_report
        inputs[f"{name}_baseline"] = {
            "path": str(baseline_path.resolve()),
            "sha256": sha256_file(baseline_path),
        }
        inputs[f"{name}_candidate"] = {
            "path": str(candidate_path.resolve()),
            "sha256": sha256_file(candidate_path),
        }
    comparisons["general_heuristic"] = compare_pair(
        load_report(args.general_heuristic),
        load_report(args.general_candidate),
    )
    inputs["general_heuristic"] = {
        "path": str(args.general_heuristic.resolve()),
        "sha256": sha256_file(args.general_heuristic),
    }
    calibration = None
    if args.fusion_calibration is not None:
        calibration = json.loads(
            args.fusion_calibration.read_text(encoding="utf-8")
        )
        general_report = candidate_reports["general"]
        expected_model_sha = training["outputs"]["model"]["sha256"]
        if (
            calibration.get("schema")
            != "cnime-nextword-r11-fusion-calibration-v1"
            or calibration.get("feature_schema") != 1
            or calibration.get("ranker_sha256") != expected_model_sha
            or general_report.get("fusion_calibration_used") is not True
            or general_report.get("fusion_calibration_ranker_sha256")
            != expected_model_sha
            or abs(
                float(general_report["general_residual_scale"])
                - float(calibration["general_residual_scale"])
            )
            > 1e-9
            or general_report.get("domain_residual_scales", {})
            != calibration.get("domain_residual_scales", {})
        ):
            raise ValueError(
                "R11 fusion calibration does not match the general report"
            )
        inputs["fusion_calibration"] = {
            "path": str(args.fusion_calibration.resolve()),
            "sha256": sha256_file(args.fusion_calibration),
        }
    general_deltas = [
        float(value["top1_delta"])
        for value in comparisons["general"]["domains"].values()
    ]
    macro_delta = sum(general_deltas) / max(1, len(general_deltas))
    worst_delta = min(general_deltas, default=0.0)
    heuristic_deltas = [
        float(value["top1_delta"])
        for value in comparisons["general_heuristic"][
            "domains"
        ].values()
    ]
    heuristic_macro_delta = (
        sum(heuristic_deltas) / max(1, len(heuristic_deltas))
    )
    heuristic_worst_delta = min(heuristic_deltas, default=0.0)

    def only_delta(name: str) -> float:
        values = list(comparisons[name]["domains"].values())
        if len(values) != 1:
            raise ValueError(f"{name} validation must contain one domain")
        return float(values[0]["top1_delta"])

    atec_delta = only_delta("atec")
    bq_delta = only_delta("bq")
    gate = lock["promotion_gate"]
    checks = {
        "macro_domain_top1": (
            macro_delta >= gate["minimum_macro_domain_top1_delta"]
        ),
        "worst_domain_top1": (
            worst_delta >= gate["minimum_worst_domain_top1_delta"]
        ),
        "general_heuristic_top1": (
            heuristic_macro_delta
            >= gate["minimum_general_vs_heuristic_macro_top1_delta"]
        ),
        "general_heuristic_worst_top1": (
            heuristic_worst_delta
            >= gate["minimum_general_vs_heuristic_worst_top1_delta"]
        ),
        "atec_top1": atec_delta >= gate["minimum_atec_top1_delta"],
        "bq_top1": bq_delta >= gate["minimum_bq_top1_delta"],
        "candidate_membership": all(
            value["candidate_membership_exact"]
            for value in comparisons.values()
        ),
        "ranker_bytes": all(
            value["runtime"]["candidate_ranker_bytes"]
            <= gate["maximum_ranker_bytes"]
            for value in comparisons.values()
        ),
        "rust_throughput": all(
            value["runtime"]["candidate_cases_per_second"]
            >= gate["minimum_rust_cases_per_second"]
            for value in comparisons.values()
        ),
        "peak_working_set": all(
            value["runtime"]["candidate_peak_working_set_bytes"]
            <= gate["maximum_peak_working_set_bytes"]
            for value in comparisons.values()
        ),
    }
    selected = all(checks.values())
    report = {
        "schema": "cnime-nextword-r11-validation-selection-v1",
        "milestone": "M0.8/Q1.5-R11-04",
        "status": (
            "selected_for_r12_total_frozen"
            if selected
            else "rejected_before_r12"
        ),
        "frozen_test_read": False,
        "fusion_calibration": calibration,
        "comparisons": comparisons,
        "summary": {
            "macro_general_top1_delta": macro_delta,
            "worst_general_domain_top1_delta": worst_delta,
            "general_vs_heuristic_macro_top1_delta": (
                heuristic_macro_delta
            ),
            "general_vs_heuristic_worst_top1_delta": (
                heuristic_worst_delta
            ),
            "atec_top1_delta": atec_delta,
            "bq_top1_delta": bq_delta,
        },
        "checks": checks,
        "r12_unlocked": selected,
        "inputs": {
            "protocol_lock": {
                "path": str(args.protocol_lock.resolve()),
                "sha256": sha256_file(args.protocol_lock),
            },
            "training_metrics": {
                "path": str(args.training_metrics.resolve()),
                "sha256": sha256_file(args.training_metrics),
            },
            **inputs,
        },
    }
    args.out.mkdir(parents=True)
    (args.out / "selection.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0 if selected else 2


if __name__ == "__main__":
    raise SystemExit(main())
