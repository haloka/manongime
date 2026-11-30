#!/usr/bin/env python3
"""Close the bounded insertion + hard-negative FTRL experiment with explicit gates."""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
from datetime import datetime, timezone
from pathlib import Path
from typing import Any


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--baseline-noise", type=Path, required=True)
    parser.add_argument("--decoder-noise", type=Path, required=True)
    parser.add_argument("--ftrl-noise", type=Path, required=True)
    parser.add_argument("--baseline-hard-evaluation", type=Path, required=True)
    parser.add_argument("--candidate-hard-evaluation", type=Path, required=True)
    parser.add_argument("--hard-training-data", type=Path, required=True)
    parser.add_argument("--hard-training-manifest", type=Path, required=True)
    parser.add_argument("--training-report", type=Path, required=True)
    parser.add_argument("--decoder-case-results", type=Path, required=True)
    parser.add_argument("--ftrl-case-results", type=Path, required=True)
    parser.add_argument("--engine-current-result", type=Path, required=True)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--output-directory", type=Path, required=True)
    return parser.parse_args()


def read_json(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8-sig"))


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest().upper()


def audit_hard_training_data(path: Path) -> dict[str, Any]:
    cases: set[str] = set()
    splits: set[str] = set()
    correction_kinds: set[str] = set()
    rows = 0
    with path.open("r", encoding="utf-8-sig", newline="") as handle:
        for row in csv.DictReader(handle, delimiter="\t"):
            rows += 1
            cases.add(row["case_id"])
            splits.add(row["split"])
            correction_kinds.add(row["correction_kind"])
    return {
        "rows": rows,
        "cases": len(cases),
        "splits": sorted(splits),
        "correction_kinds": sorted(correction_kinds),
    }


def find_test(result: dict[str, Any], name: str) -> dict[str, Any] | None:
    return next((test for test in result["tests"] if test["name"] == name), None)


def main() -> None:
    args = parse_args()
    baseline_noise = read_json(args.baseline_noise)
    decoder_noise = read_json(args.decoder_noise)
    ftrl_noise = read_json(args.ftrl_noise)
    baseline_hard = read_json(args.baseline_hard_evaluation)
    candidate_hard = read_json(args.candidate_hard_evaluation)
    hard_manifest = read_json(args.hard_training_manifest)
    training_report = read_json(args.training_report)
    engine_current = read_json(args.engine_current_result)
    hard_audit = audit_hard_training_data(args.hard_training_data)

    baseline_insert = baseline_noise["operations"]["insert"]
    decoder_insert = decoder_noise["operations"]["insert"]
    baseline_exact = baseline_noise["operations"]["exact"]
    ftrl_exact = ftrl_noise["operations"]["exact"]
    contextual_test = find_test(
        engine_current,
        "contextual_correction_ranker_selects_expected_top_candidate",
    )
    baseline_generation_test = find_test(engine_current, "baseline_generation_validates")
    installed_ranker = (
        baseline_generation_test["detail"]["files"].get("correction-ranker.ftrl")
        if baseline_generation_test
        else None
    )
    model_sha = sha256(args.model)
    decoder_cases_sha = sha256(args.decoder_case_results)
    ftrl_cases_sha = sha256(args.ftrl_case_results)

    measurements = {
        "insertion_replay": {
            "cases": decoder_insert["cases"],
            "baseline_top1": baseline_insert["final_top1"],
            "candidate_top1": decoder_insert["final_top1"],
            "top1_absolute_gain": (
                decoder_insert["final_top1"] - baseline_insert["final_top1"]
            ),
            "baseline_recall_at_5": baseline_insert["final_recall_at_5"],
            "candidate_recall_at_5": decoder_insert["final_recall_at_5"],
            "exact_baseline_top1": baseline_exact["final_top1"],
            "exact_candidate_top1": ftrl_exact["final_top1"],
            "deadline_timeouts": len(ftrl_noise["deadline_timeouts"]),
            "latency_us": ftrl_noise["engine_scored_overall"]["latency_us"],
            "decoder_case_results_sha256": decoder_cases_sha,
            "ftrl_case_results_sha256": ftrl_cases_sha,
        },
        "hard_negative_training": {
            **hard_audit,
            "generated_cases": hard_manifest["generated_cases"],
            "one_insertion_cases": hard_manifest["one_insertion_cases"],
            "two_insertion_cases": hard_manifest["two_insertion_cases"],
            "total_train_cases": training_report["train_cases"],
            "epochs": training_report["epochs"],
            "dimension": training_report["dimension"],
            "nonzero_weights": training_report["nonzero_weights"],
        },
        "held_out_hard_test": {
            "cases": candidate_hard["cases"],
            "baseline_top1": baseline_hard["model"]["top1"],
            "candidate_top1": candidate_hard["model"]["top1"],
            "top1_absolute_gain": (
                candidate_hard["model"]["top1"] - baseline_hard["model"]["top1"]
            ),
            "baseline_mrr": baseline_hard["model"]["mrr"],
            "candidate_mrr": candidate_hard["model"]["mrr"],
            "mrr_absolute_gain": (
                candidate_hard["model"]["mrr"] - baseline_hard["model"]["mrr"]
            ),
        },
        "runtime": {
            "model_sha256": model_sha,
            "installed_model_sha256": (
                installed_ranker["sha256"] if installed_ranker else None
            ),
            "engine_current_status": engine_current["status"],
            "engine_current_tests": len(engine_current["tests"]),
            "contextual_ipc": contextual_test,
        },
    }

    gates = [
        {
            "name": "insert_top1_absolute_gain_at_least_50pp",
            "passed": measurements["insertion_replay"]["top1_absolute_gain"] >= 0.50,
        },
        {
            "name": "insert_recall_at_5_at_least_90_percent",
            "passed": decoder_insert["final_recall_at_5"] >= 0.90,
        },
        {
            "name": "exact_top1_does_not_regress",
            "passed": ftrl_exact["final_top1"] >= baseline_exact["final_top1"],
        },
        {
            "name": "no_engine_deadline_timeout",
            "passed": len(ftrl_noise["deadline_timeouts"]) == 0,
        },
        {
            "name": "engine_p99_below_45ms",
            "passed": ftrl_noise["engine_scored_overall"]["latency_us"]["p99"] < 45_000,
        },
        {
            "name": "empty_context_ftrl_gate_preserves_decoder_result",
            "passed": decoder_cases_sha == ftrl_cases_sha,
        },
        {
            "name": "hard_negatives_are_train_only_real_extra_letter_confusers",
            "passed": (
                hard_audit["splits"] == ["train"]
                and hard_audit["correction_kinds"] == ["extra-letter"]
                and hard_audit["cases"] == hard_manifest["generated_cases"]
                and hard_manifest["two_insertion_cases"] > 0
            ),
        },
        {
            "name": "held_out_hard_test_top1_gain_at_least_10pp",
            "passed": measurements["held_out_hard_test"]["top1_absolute_gain"] >= 0.10,
        },
        {
            "name": "held_out_hard_test_mrr_improves",
            "passed": measurements["held_out_hard_test"]["mrr_absolute_gain"] > 0.0,
        },
        {
            "name": "content_addressed_model_matches_engine_current",
            "passed": installed_ranker is not None
            and installed_ranker["sha256"] == model_sha,
        },
        {
            "name": "contextual_real_ipc_selects_expected_top_candidate",
            "passed": contextual_test is not None and contextual_test["passed"],
        },
        {
            "name": "hot_switch_rollback_and_hash_validation_pass",
            "passed": engine_current["status"] == "passed"
            and all(test["passed"] for test in engine_current["tests"]),
        },
    ]
    status = "passed" if all(gate["passed"] for gate in gates) else "failed"
    result = {
        "schema": "cnime-q0-correction-ftrl-closure-v1",
        "status": status,
        "created_at_utc": datetime.now(timezone.utc).isoformat(),
        "measurements": measurements,
        "gates": gates,
        "scope": {
            "completed": [
                "bounded one/two-key QWERTY-neighbor insertion channel",
                "decoder-observed hard-negative mining with train-only fitting",
                "FTRL context features in corrected candidate generation",
                "content-addressed optional model with atomic switch and rollback",
            ],
            "not_claimed": [
                "superiority over Microsoft or Sogou",
                "production promotion without competitor black-box and human host gates",
            ],
        },
    }

    args.output_directory.mkdir(parents=True, exist_ok=True)
    result_path = args.output_directory / "final-result.json"
    result_path.write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    report = f"""# Q0 bounded insertion + correction FTRL closure

Status: **{status}**

- Insertion Top1: {baseline_insert["final_top1"]:.1%} -> {decoder_insert["final_top1"]:.1%}
- Insertion Recall@5: {baseline_insert["final_recall_at_5"]:.1%} -> {decoder_insert["final_recall_at_5"]:.1%}
- Exact Top1: {baseline_exact["final_top1"]:.1%} -> {ftrl_exact["final_top1"]:.1%}
- Held-out hard-test Top1: {baseline_hard["model"]["top1"]:.2%} -> {candidate_hard["model"]["top1"]:.2%}
- Held-out hard-test MRR: {baseline_hard["model"]["mrr"]:.4f} -> {candidate_hard["model"]["mrr"]:.4f}
- Engine latency P99: {ftrl_noise["engine_scored_overall"]["latency_us"]["p99"]} us
- Empty-context replay rank changes: {0 if decoder_cases_sha == ftrl_cases_sha else "detected"}
- Contextual real IPC gate: {"passed" if contextual_test and contextual_test["passed"] else "failed"}
- Atomic switch/rollback/hash gate: {engine_current["status"]}

This closes the engineering experiment, not a competitor-superiority claim.
"""
    (args.output_directory / "final-report.md").write_text(report, encoding="utf-8")
    print(json.dumps({"status": status, "result": str(result_path)}, ensure_ascii=False))
    if status != "passed":
        raise SystemExit(1)


if __name__ == "__main__":
    main()
