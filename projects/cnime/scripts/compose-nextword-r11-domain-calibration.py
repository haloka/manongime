#!/usr/bin/env python3
"""Compose a protected per-domain R11 calibration after global-scale rejection."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def compose_choices(
    selection: dict[str, object],
    gate: dict[str, float],
) -> dict[str, dict[str, object]]:
    domains = sorted(
        {
            domain
            for candidate in selection["candidates"]
            for domain in candidate[
                "heuristic_domain_top1_deltas"
            ]
        }
    )
    choices = {}
    for domain in domains:
        eligible = [
            candidate
            for candidate in selection["candidates"]
            if candidate["heuristic_domain_top1_deltas"][domain]
            >= gate["minimum_general_vs_heuristic_worst_top1_delta"]
            and candidate["baseline_domain_top1_deltas"][domain]
            >= gate["minimum_worst_domain_top1_delta"]
            and candidate["checks"]["candidate_membership"]
        ]
        selected = max(
            eligible,
            key=lambda value: (
                value["heuristic_domain_top1_deltas"][domain],
                value["baseline_domain_top1_deltas"][domain],
                -value["general_residual_scale"],
            ),
            default=None,
        )
        if selected is None:
            choices[domain] = {
                "general_residual_scale": 0.0,
                "source": "exact-heuristic-fallback",
                "expected_heuristic_top1_delta": 0.0,
                "expected_baseline_top1_delta": None,
            }
        else:
            choices[domain] = {
                "general_residual_scale": selected[
                    "general_residual_scale"
                ],
                "source": selected["report"],
                "expected_heuristic_top1_delta": selected[
                    "heuristic_domain_top1_deltas"
                ][domain],
                "expected_baseline_top1_delta": selected[
                    "baseline_domain_top1_deltas"
                ][domain],
            }
    return choices


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protocol-lock", type=Path, required=True)
    parser.add_argument("--global-selection", type=Path, required=True)
    parser.add_argument("--grid-manifest", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    lock = json.loads(args.protocol_lock.read_text(encoding="utf-8"))
    selection = json.loads(
        args.global_selection.read_text(encoding="utf-8")
    )
    grid = json.loads(args.grid_manifest.read_text(encoding="utf-8"))
    if (
        lock.get("schema")
        != "cnime-nextword-r11-multidomain-ranker-protocol-lock-v1"
        or selection.get("schema")
        != "cnime-nextword-r11-fusion-calibration-selection-v1"
        or selection.get("status") != "no_eligible_scale"
        or selection.get("frozen_test_read") is not False
        or grid.get("schema")
        != "cnime-nextword-r11-fusion-calibration-grid-v1"
    ):
        raise ValueError("invalid protected domain calibration inputs")
    gate = lock["promotion_gate"]
    choices = compose_choices(selection, gate)
    scales = {
        domain: value["general_residual_scale"]
        for domain, value in choices.items()
    }
    expected_deltas = [
        value["expected_heuristic_top1_delta"]
        for value in choices.values()
    ]
    calibration = {
        "schema": "cnime-nextword-r11-fusion-calibration-v1",
        "milestone": "M0.8/Q1.5-R11-07",
        "feature_schema": 1,
        "general_residual_scale": 0.0,
        "domain_residual_scales": scales,
        "bank_query_policy": "unchanged-full-r11-score",
        "ranker_sha256": grid["ranker"]["sha256"],
        "selection_boundary": "existing validation only; no frozen/test read",
    }
    report = {
        "schema": (
            "cnime-nextword-r11-domain-fusion-calibration-selection-v1"
        ),
        "milestone": "M0.8/Q1.5-R11-07",
        "status": "composed_for_final_validation",
        "frozen_test_read": False,
        "policy": (
            "per domain, maximize validation Top-1 over the existing "
            "heuristic subject to the locked worst-domain and R10-baseline "
            "floors; use exact heuristic fallback when no positive scale "
            "is eligible"
        ),
        "choices": choices,
        "expected_heuristic_macro_top1_delta": (
            sum(expected_deltas) / max(1, len(expected_deltas))
        ),
        "expected_heuristic_worst_top1_delta": min(
            expected_deltas, default=0.0
        ),
        "calibration": calibration,
        "inputs": {
            "protocol_lock": {
                "path": str(args.protocol_lock.resolve()),
                "sha256": sha256_file(args.protocol_lock),
            },
            "global_selection": {
                "path": str(args.global_selection.resolve()),
                "sha256": sha256_file(args.global_selection),
            },
            "grid_manifest": {
                "path": str(args.grid_manifest.resolve()),
                "sha256": sha256_file(args.grid_manifest),
            },
        },
    }
    args.out.mkdir(parents=True)
    (args.out / "fusion-calibration.json").write_text(
        json.dumps(calibration, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    (args.out / "selection.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
