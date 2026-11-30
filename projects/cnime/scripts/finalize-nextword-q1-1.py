#!/usr/bin/env python3
"""Aggregate Q1.1 continuation, teacher, distillation, and INT8 evidence."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--ranking", type=Path, required=True)
    parser.add_argument("--continuation-test-manifest", type=Path, required=True)
    parser.add_argument("--sampled-teacher", type=Path, required=True)
    parser.add_argument("--adaptive-teacher", type=Path, required=True)
    parser.add_argument("--list-teacher", type=Path, required=True)
    parser.add_argument("--student", type=Path, required=True)
    parser.add_argument("--hard-student", type=Path)
    parser.add_argument("--quantization", type=Path, required=True)
    parser.add_argument("--benchmark", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    return parser.parse_args()


def read_json(path: Path) -> dict[str, object]:
    return json.loads(path.read_text(encoding="utf-8"))


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def base_metrics(path: Path) -> dict[str, dict[str, float]]:
    stats: dict[str, list[float]] = {}
    with path.open(encoding="utf-8") as source:
        for raw in source:
            case = json.loads(raw)
            split = str(case["split"])
            values = stats.setdefault(split, [0.0, 0.0, 0.0, 0.0])
            rank = next(
                index + 1
                for index, candidate in enumerate(case["candidates"])
                if candidate["term"] == case["target"]
            )
            values[0] += 1
            values[1] += rank == 1
            values[2] += rank <= 3
            values[3] += 1.0 / rank
    return {
        split: {
            "cases": int(values[0]),
            "top1": values[1] / values[0],
            "recall_at_3": values[2] / values[0],
            "mrr": values[3] / values[0],
        }
        for split, values in sorted(stats.items())
    }


def main() -> int:
    args = parse_args()
    continuation = read_json(args.continuation_test_manifest)
    sampled = read_json(args.sampled_teacher)
    adaptive = read_json(args.adaptive_teacher)
    teacher = read_json(args.list_teacher)
    student = read_json(args.student)
    hard_student = read_json(args.hard_student) if args.hard_student else None
    quantization = read_json(args.quantization)
    benchmark = read_json(args.benchmark) if args.benchmark else None
    baseline = base_metrics(args.ranking)
    pool_recall = continuation["target_recalled"] / continuation["sampled_cases"]
    span_eligible = continuation.get(
        "gold_span_eligible", [continuation["sampled_cases"]] * 3
    )
    span_recall = {
        str(index + 1): (
            continuation["gold_span_recalled"][index] / eligible if eligible else 0.0
        )
        for index, eligible in enumerate(span_eligible)
    }
    teacher_test = teacher["splits"]["test"]
    student_test = student["splits"]["test"]
    hard_test = hard_student["splits"]["test"] if hard_student else None
    teacher_e2e = pool_recall * teacher_test["recall_at_3"]
    student_e2e = pool_recall * student_test["recall_at_3"]
    result = {
        "schema": "cnime-q1-1-nextword-closure-v1",
        "release_asset_allowed": False,
        "quality_claim": "local frozen evaluation only; no competitor-superiority claim",
        "continuation": {
            "candidate_pool_recall": pool_recall,
            "candidate_pool_recall_by_span": span_recall,
            "gold_span_eligible": span_eligible,
            "gold_span_recalled": continuation["gold_span_recalled"],
            "selected_target_tokens": continuation["selected_target_tokens"],
            "conditional_baseline": baseline["test"],
        },
        "open_vocabulary_teachers": {
            "sampled_softmax": sampled["splits"]["test"],
            "adaptive_softmax": adaptive["splits"]["test"],
            "decision": "candidate-expansion research only unless Top-3 beats the frozen 5-gram",
        },
        "list_teacher": {
            "parameters": teacher["parameter_count"],
            "conditional": teacher_test,
            "estimated_end_to_end_recall_at_3": teacher_e2e,
        },
        "student": {
            "parameters": student["parameter_count"],
            "conditional": student_test,
            "estimated_end_to_end_recall_at_3": student_e2e,
            "teacher_retention": student_test["recall_at_3"]
            / max(teacher_test["recall_at_3"], 1e-12),
            "distillation": student["distillation"],
            "quantization": quantization,
        },
        "gates": {
            "teacher_beats_strict_base": teacher_test["recall_at_3"]
            > baseline["test"]["recall_at_3"],
            "student_beats_strict_base": student_test["recall_at_3"]
            > baseline["test"]["recall_at_3"],
            "student_retains_95_percent_teacher": student_test["recall_at_3"]
            >= 0.95 * teacher_test["recall_at_3"],
            "student_end_to_end_top3_at_least_25_percent": student_e2e >= 0.25,
            "int8_sample_top1_equal": quantization["sample_top1_equal"],
            "quantized_operators_present": quantization["quantized_operator_count"] > 0,
        },
        "evidence_sha256": {
            "ranking": sha256(args.ranking),
            "continuation_test_manifest": sha256(args.continuation_test_manifest),
            "sampled_teacher": sha256(args.sampled_teacher),
            "adaptive_teacher": sha256(args.adaptive_teacher),
            "list_teacher": sha256(args.list_teacher),
            "student": sha256(args.student),
            "quantization": sha256(args.quantization),
        },
    }
    if hard_test is not None:
        result["student"]["hard_label_ablation"] = {
            "conditional": hard_test,
            "distillation_delta": {
                metric: student_test[metric] - hard_test[metric]
                for metric in (
                    "top1",
                    "recall_at_3",
                    "mrr",
                    "top3_accepted_chars_per_case",
                )
            },
        }
        result["evidence_sha256"]["hard_student"] = sha256(args.hard_student)
    if benchmark is not None:
        result["student"]["python_cpu_screening"] = {
            "success": benchmark["success"],
            "measurement_scope": benchmark["measurement_scope"],
            "runtime": benchmark["runtime"],
            "protocol": benchmark["protocol"],
            "latency_ms": benchmark["latency_ms"],
            "memory": benchmark["memory"],
            "hardware": benchmark["hardware"],
            "gates": benchmark["gates"],
        }
        result["gates"]["python_cpu_screening"] = benchmark["success"]
        result["evidence_sha256"]["benchmark"] = sha256(args.benchmark)
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "result.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    report = f"""# Q1.1 next-word teacher and distillation closure

- Candidate-pool recall: {pool_recall:.2%}.
- Candidate-pool recall by 1/2/3-token span: {span_recall['1']:.2%} /
  {span_recall['2']:.2%} / {span_recall['3']:.2%}.
- Strict continuation base conditional Top-3: {baseline['test']['recall_at_3']:.2%}.
- List teacher conditional/end-to-end Top-3: {teacher_test['recall_at_3']:.2%} / {teacher_e2e:.2%}.
- List teacher accepted chars per case at Top-3: {teacher_test['top3_accepted_chars_per_case']:.3f}.
- Student conditional/end-to-end Top-3: {student_test['recall_at_3']:.2%} / {student_e2e:.2%}.
- Student accepted chars per case at Top-3: {student_test['top3_accepted_chars_per_case']:.3f}.
- Student teacher retention: {result['student']['teacher_retention']:.2%}.
{f"- Distillation delta vs same-size hard-label student, Top-1/Top-3/MRR: {student_test['top1'] - hard_test['top1']:+.2%} / {student_test['recall_at_3'] - hard_test['recall_at_3']:+.2%} / {student_test['mrr'] - hard_test['mrr']:+.2%}." if hard_test is not None else ""}
{f"- Python INT8 CPU screening p50/p95/p99: {benchmark['latency_ms']['p50']:.3f} / {benchmark['latency_ms']['p95']:.3f} / {benchmark['latency_ms']['p99']:.3f} ms." if benchmark is not None else ""}

No Q1.1 model is promoted automatically.
"""
    (args.out / "report.md").write_text(report, encoding="utf-8")
    print(json.dumps(result["gates"], ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
