from __future__ import annotations

import argparse
import json
import sys
from collections import Counter
from pathlib import Path

import numpy as np
import onnxruntime as ort

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from python.cnime_train.structured_v2 import (
    TENSOR_INPUT_NAMES,
    StructuredCollator,
    StructuredModelConfig,
    StructuredVocab,
    load_structured_cases,
    tensor_inputs,
)
from python.cnime_train.structured_calibration import (
    SelectiveRecord,
    evaluate_selective_gate,
)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Explain structured-v2 wins and regressions")
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--vocab", type=Path, required=True)
    parser.add_argument("--split", choices=["validation", "test"], default="test")
    parser.add_argument("--batch-size", type=int, default=32)
    parser.add_argument("--examples", type=int, default=20)
    parser.add_argument("--gate-report", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    return parser.parse_args()


def main() -> None:
    args = parse_args()
    config = StructuredModelConfig.from_dict(json.loads(args.config.read_text(encoding="utf-8")))
    vocab_value = json.loads(args.vocab.read_text(encoding="utf-8"))
    vocab = StructuredVocab(
        chars={str(key): int(value) for key, value in vocab_value["chars"].items()},
        pinyin={str(key): int(value) for key, value in vocab_value["pinyin"].items()},
    )
    collator = StructuredCollator(vocab, config)
    cases = [case for case in load_structured_cases(args.data) if case.split == args.split]
    options = ort.SessionOptions()
    options.intra_op_num_threads = 2
    options.inter_op_num_threads = 1
    options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    session = ort.InferenceSession(
        str(args.model), sess_options=options, providers=["CPUExecutionProvider"]
    )
    gate_threshold = None
    if args.gate_report:
        gate_report = json.loads(args.gate_report.read_text(encoding="utf-8"))
        gate_threshold = gate_report["quantized_evaluation"]["validation"][
            "selective_gate"
        ]["threshold"]
    buckets: dict[str, list[dict[str, object]]] = {
        "model_improved": [],
        "model_harmed": [],
        "both_correct": [],
        "both_wrong": [],
    }
    counts: Counter[str] = Counter()
    selective_buckets: dict[str, list[dict[str, object]]] = {
        "model_improved": [],
        "model_harmed": [],
        "both_correct": [],
        "both_wrong": [],
    }
    selective_counts: Counter[str] = Counter()
    selective_records: list[SelectiveRecord] = []
    for offset in range(0, len(cases), args.batch_size):
        current = cases[offset : offset + args.batch_size]
        batch = collator(current)
        inputs = tensor_inputs(batch)
        scores = session.run(
            ["scores"],
            {
                name: tensor.numpy()
                for name, tensor in zip(TENSOR_INPUT_NAMES, inputs)
            },
        )[0]
        for row, case in enumerate(current):
            target_index = next(
                index
                for index, candidate in enumerate(case.candidates)
                if candidate.stable_id == case.target_stable_id
            )
            model_order = np.argsort(-scores[row, : len(case.candidates)])
            model_top_index = int(model_order[0])
            model_target_rank = int(np.where(model_order == target_index)[0][0]) + 1
            baseline_correct = target_index == 0
            model_correct = model_top_index == target_index
            if model_correct and not baseline_correct:
                bucket = "model_improved"
            elif baseline_correct and not model_correct:
                bucket = "model_harmed"
            elif model_correct:
                bucket = "both_correct"
            else:
                bucket = "both_wrong"
            counts[bucket] += 1
            active_scores = scores[row, : len(case.candidates)]
            shifted = active_scores - np.max(active_scores)
            probabilities = np.exp(shifted) / np.sum(np.exp(shifted))
            model_advantage = float(
                active_scores[model_top_index] - active_scores[0]
            )
            target_advantage = float(active_scores[target_index] - active_scores[0])
            detail = {
                "case_id": case.case_id,
                "context": case.context,
                "raw_pinyin": case.raw_pinyin,
                "target": case.candidates[target_index].text,
                "baseline_top1": case.candidates[0].text,
                "baseline_target_rank": target_index + 1,
                "model_top1": case.candidates[model_top_index].text,
                "model_target_rank": model_target_rank,
                "candidate_count": len(case.candidates),
                "model_advantage_over_baseline": model_advantage,
                "target_advantage_over_baseline": target_advantage,
                "model_top1_probability": float(probabilities[model_top_index]),
                "model_entropy": float(
                    -np.sum(probabilities * np.log(np.maximum(probabilities, 1e-12)))
                ),
            }
            selective_records.append(
                SelectiveRecord(
                    baseline_target_rank=target_index + 1,
                    model_target_rank=model_target_rank,
                    model_top_index=model_top_index,
                    model_advantage_over_baseline=model_advantage,
                )
            )
            if bucket in {"model_improved", "model_harmed", "both_wrong"}:
                buckets[bucket].append(detail)
            use_model = (
                gate_threshold is not None
                and model_top_index != 0
                and model_advantage >= gate_threshold
            )
            selective_correct = model_correct if use_model else baseline_correct
            if selective_correct and not baseline_correct:
                selective_bucket = "model_improved"
            elif baseline_correct and not selective_correct:
                selective_bucket = "model_harmed"
            elif selective_correct:
                selective_bucket = "both_correct"
            else:
                selective_bucket = "both_wrong"
            selective_counts[selective_bucket] += 1
            if selective_bucket in {"model_improved", "model_harmed", "both_wrong"}:
                selective_buckets[selective_bucket].append(
                    {**detail, "gate_accepted": use_model}
                )
    value = {
        "schema": "cnime-structured-v2-error-analysis-v1",
        "split": args.split,
        "cases": len(cases),
        "counts": dict(counts),
        "net_correct_change": counts["model_improved"] - counts["model_harmed"],
        "selective_gate": {
            "threshold": gate_threshold,
            "counts": dict(selective_counts),
            "net_correct_change": (
                selective_counts["model_improved"] - selective_counts["model_harmed"]
            ),
            "examples": {
                key: values[: args.examples]
                for key, values in selective_buckets.items()
                if key != "both_correct"
            },
        },
        "gate_sweep": [
            evaluate_selective_gate(selective_records, threshold)
            for threshold in (0.0, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 2.5, 3.0)
        ],
        "examples": {
            key: values[: args.examples]
            for key, values in buckets.items()
            if key != "both_correct"
        },
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(
        f"analyzed cases={len(cases)} improved={counts['model_improved']} "
        f"harmed={counts['model_harmed']} net={value['net_correct_change']}"
    )


if __name__ == "__main__":
    main()
