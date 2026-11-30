#!/usr/bin/env python3
"""Select generic R7 direct-boundary caps on locked validation."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r7_boundary import load_boundary_overlay


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--overlay", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--baseline-report", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    overlay = load_boundary_overlay(args.overlay)
    baseline = json.loads(args.baseline_report.read_text(encoding="utf-8"))
    baseline_cases = {
        row["case_id"]: row for row in baseline["case_results"]
    }
    cases = [
        json.loads(line)
        for line in args.cases.read_text(encoding="utf-8").splitlines()
    ]
    grids = {
        2: ((64, 3), (64, 5), (128, 3), (128, 5), (192, 5)),
        3: ((64, 2), (64, 3), (128, 2), (128, 3), (192, 3)),
    }
    trials = []
    for span in (2, 3):
        name = "two" if span == 2 else "three"
        for limit, minimum_count in grids[span]:
            filtered = {
                key: set(
                    [
                    term
                    for term, count, candidate_span in values
                    if int(candidate_span) == span
                    and int(count) >= minimum_count
                    ][:limit]
                )
                for key, values in overlay["association_direct"].items()
            }
            gain = 0
            for case in cases:
                result = baseline_cases[case["case_id"]][name]
                if (
                    result is None
                    or result["raw"]
                    or not case["context_tokens"]
                ):
                    continue
                if case["gold"][name] in filtered.get(
                    case["context_tokens"][-1], ()
                ):
                    gain += 1
            trials.append(
                {
                    "span": span,
                    "limit": limit,
                    "minimum_train_count": minimum_count,
                    "entries": sum(len(values) for values in filtered.values()),
                    "new_raw_hits_over_r4": gain,
                }
            )
    report = {
        "schema": "cnime-nextword-r7-boundary-validation-selection-v1",
        "milestone": "M0.8/Q1.5-R7-03",
        "selection_split": "validation",
        "test_read": False,
        "r5_frozen_read": False,
        "r6_frozen_read": False,
        "validation_used_for_inventory_terms": False,
        "trials": trials,
    }
    args.out.mkdir(parents=True)
    (args.out / "result.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
