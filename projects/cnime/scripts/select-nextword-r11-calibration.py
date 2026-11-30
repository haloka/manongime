#!/usr/bin/env python3
"""Select an R11 residual scale using existing validation reports only."""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "r11_validation_selection",
    ROOT / "scripts" / "select-nextword-r11-validation.py",
)
assert SPEC is not None and SPEC.loader is not None
VALIDATION = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(VALIDATION)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def macro_and_worst(
    comparison: dict[str, object],
) -> tuple[float, float]:
    deltas = [
        float(value["top1_delta"])
        for value in comparison["domains"].values()
    ]
    return (
        sum(deltas) / max(1, len(deltas)),
        min(deltas, default=0.0),
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protocol-lock", type=Path, required=True)
    parser.add_argument("--grid-manifest", type=Path, required=True)
    parser.add_argument("--heuristic", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--reports", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    lock = json.loads(args.protocol_lock.read_text(encoding="utf-8"))
    grid = json.loads(args.grid_manifest.read_text(encoding="utf-8"))
    if (
        lock.get("schema")
        != "cnime-nextword-r11-multidomain-ranker-protocol-lock-v1"
        or grid.get("schema")
        != "cnime-nextword-r11-fusion-calibration-grid-v1"
        or grid.get("frozen_test_read") is not False
    ):
        raise ValueError("invalid R11 calibration selection inputs")
    heuristic = VALIDATION.load_report(args.heuristic)
    baseline = VALIDATION.load_report(args.baseline)
    gate = lock["promotion_gate"]
    candidates = []
    for entry in grid["entries"]:
        scale = float(entry["general_residual_scale"])
        report_path = args.reports / str(entry["path"])
        if not report_path.is_file():
            raise ValueError(f"missing calibration report for scale {scale}")
        report = VALIDATION.load_report(report_path)
        if (
            report.get("fusion_calibration_used") is not True
            or abs(float(report["general_residual_scale"]) - scale) > 1e-9
            or report.get("fusion_calibration_ranker_sha256")
            != grid["ranker"]["sha256"]
        ):
            raise ValueError(
                f"{report_path}: calibration receipt does not match grid"
            )
        versus_heuristic = VALIDATION.compare_pair(heuristic, report)
        versus_baseline = VALIDATION.compare_pair(baseline, report)
        heuristic_macro, heuristic_worst = macro_and_worst(
            versus_heuristic
        )
        baseline_macro, baseline_worst = macro_and_worst(versus_baseline)
        heuristic_domain_deltas = {
            domain: float(value["top1_delta"])
            for domain, value in versus_heuristic["domains"].items()
        }
        baseline_domain_deltas = {
            domain: float(value["top1_delta"])
            for domain, value in versus_baseline["domains"].items()
        }
        runtime = versus_heuristic["runtime"]
        checks = {
            "macro_domain_top1": (
                baseline_macro
                >= gate["minimum_macro_domain_top1_delta"]
            ),
            "worst_domain_top1": (
                baseline_worst
                >= gate["minimum_worst_domain_top1_delta"]
            ),
            "general_heuristic_top1": (
                heuristic_macro
                >= gate[
                    "minimum_general_vs_heuristic_macro_top1_delta"
                ]
            ),
            "general_heuristic_worst_top1": (
                heuristic_worst
                >= gate[
                    "minimum_general_vs_heuristic_worst_top1_delta"
                ]
            ),
            "candidate_membership": (
                versus_heuristic["candidate_membership_exact"]
                and versus_baseline["candidate_membership_exact"]
            ),
            "ranker_bytes": (
                runtime["candidate_ranker_bytes"]
                <= gate["maximum_ranker_bytes"]
            ),
            "rust_throughput": (
                runtime["candidate_cases_per_second"]
                >= gate["minimum_rust_cases_per_second"]
            ),
            "peak_working_set": (
                runtime["candidate_peak_working_set_bytes"]
                <= gate["maximum_peak_working_set_bytes"]
            ),
        }
        candidates.append(
            {
                "general_residual_scale": scale,
                "report": {
                    "path": str(report_path.resolve()),
                    "sha256": sha256_file(report_path),
                },
                "heuristic_macro_top1_delta": heuristic_macro,
                "heuristic_worst_top1_delta": heuristic_worst,
                "heuristic_domain_top1_deltas": heuristic_domain_deltas,
                "baseline_macro_top1_delta": baseline_macro,
                "baseline_worst_top1_delta": baseline_worst,
                "baseline_domain_top1_deltas": baseline_domain_deltas,
                "checks": checks,
                "eligible": all(checks.values()),
            }
        )
    eligible = [value for value in candidates if value["eligible"]]
    selected = max(
        eligible,
        key=lambda value: (
            value["heuristic_macro_top1_delta"],
            value["baseline_macro_top1_delta"],
            -value["general_residual_scale"],
        ),
        default=None,
    )
    report = {
        "schema": "cnime-nextword-r11-fusion-calibration-selection-v1",
        "milestone": "M0.8/Q1.5-R11-06",
        "status": "selected" if selected is not None else "no_eligible_scale",
        "frozen_test_read": False,
        "selection_objective": grid["selection_objective"],
        "selected": selected,
        "candidates": candidates,
        "inputs": {
            "protocol_lock": {
                "path": str(args.protocol_lock.resolve()),
                "sha256": sha256_file(args.protocol_lock),
            },
            "grid_manifest": {
                "path": str(args.grid_manifest.resolve()),
                "sha256": sha256_file(args.grid_manifest),
            },
            "heuristic": {
                "path": str(args.heuristic.resolve()),
                "sha256": sha256_file(args.heuristic),
            },
            "baseline": {
                "path": str(args.baseline.resolve()),
                "sha256": sha256_file(args.baseline),
            },
        },
    }
    args.out.mkdir(parents=True)
    (args.out / "calibration-selection.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0 if selected is not None else 2


if __name__ == "__main__":
    raise SystemExit(main())
