from __future__ import annotations

import argparse
import json
import math
import time
from pathlib import Path

import numpy as np
import onnx
import onnxruntime as ort
import torch
from onnxruntime.quantization import QuantType, quantize_dynamic

from .structured_v2 import (
    TENSOR_INPUT_NAMES,
    StructuredCollator,
    StructuredModelConfig,
    build_structured_ranker,
    StructuredVocab,
    load_structured_cases,
    tensor_inputs,
)
from .structured_calibration import SelectiveRecord, evaluate_selective_gate, fit_selective_gate


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Export and verify the structured v2 ranker")
    parser.add_argument("--model-dir", type=Path, required=True)
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--opset", type=int, default=18)
    parser.add_argument("--evaluation-batch-size", type=int, default=32)
    return parser.parse_args()


def percentile(values: list[float], fraction: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, math.ceil(fraction * len(ordered)) - 1))
    return ordered[index]


def run_ort(
    session: ort.InferenceSession,
    collator: StructuredCollator,
    cases: list[object],
) -> np.ndarray:
    batch = collator(cases)
    inputs = tensor_inputs(batch)
    return session.run(
        ["scores"],
        {
            name: tensor.numpy()
            for name, tensor in zip(TENSOR_INPUT_NAMES, inputs)
        },
    )[0]


def evaluate_quantized(
    session: ort.InferenceSession,
    collator: StructuredCollator,
    cases: list[object],
    batch_size: int,
    selective_threshold: float | None = None,
    fit_gate: bool = False,
) -> dict[str, object]:
    top1 = 0
    top3 = 0
    reciprocal_rank = 0.0
    baseline_top1 = 0
    baseline_reciprocal_rank = 0.0
    generation_baseline_top1 = 0
    generation_baseline_reciprocal_rank = 0.0
    records: list[SelectiveRecord] = []
    for offset in range(0, len(cases), batch_size):
        current = cases[offset : offset + batch_size]
        scores = run_ort(session, collator, current)
        for row, case in enumerate(current):
            target_index = next(
                index
                for index, candidate in enumerate(case.candidates)
                if candidate.stable_id == case.target_stable_id
            )
            rank = int(np.where(np.argsort(-scores[row]) == target_index)[0][0]) + 1
            top1 += int(rank == 1)
            top3 += int(rank <= 3)
            reciprocal_rank += 1.0 / rank
            baseline_rank = case.baseline_target_rank
            if baseline_rank is None:
                baseline_rank = target_index + 1
            baseline_index = case.baseline_index
            baseline_top1 += int(baseline_rank == 1)
            baseline_reciprocal_rank += 1.0 / baseline_rank if baseline_rank > 0 else 0.0
            generation_baseline_top1 += int(target_index == 0)
            generation_baseline_reciprocal_rank += 1.0 / (target_index + 1)
            model_top_index = int(np.argmax(scores[row, : len(case.candidates)]))
            records.append(
                SelectiveRecord(
                    baseline_target_rank=baseline_rank,
                    model_target_rank=rank,
                    model_top_index=model_top_index,
                    model_advantage_over_baseline=float(
                        scores[row, model_top_index] - scores[row, max(0, baseline_index)]
                    ),
                    baseline_index=baseline_index,
                    eligible=baseline_index >= 0,
                )
            )
    count = len(cases)
    gate = fit_selective_gate(records) if fit_gate else evaluate_selective_gate(
        records, selective_threshold
    )
    return {
        "cases": float(count),
        "top1": top1 / count,
        "recall_at_3": top3 / count,
        "mrr": reciprocal_rank / count,
        "generation_baseline_top1": generation_baseline_top1 / count,
        "generation_baseline_mrr": generation_baseline_reciprocal_rank / count,
        "baseline_top1": baseline_top1 / count,
        "baseline_mrr": baseline_reciprocal_rank / count,
        "selective_gate": gate,
    }


def main() -> None:
    args = parse_args()
    config = StructuredModelConfig.from_dict(
        json.loads((args.model_dir / "config.json").read_text(encoding="utf-8"))
    )
    vocab_value = json.loads((args.model_dir / "vocab.json").read_text(encoding="utf-8"))
    if vocab_value.get("schema_version") != 1:
        raise ValueError("unsupported vocabulary schema")
    vocab = StructuredVocab(
        chars={str(key): int(value) for key, value in vocab_value["chars"].items()},
        pinyin={str(key): int(value) for key, value in vocab_value["pinyin"].items()},
    )
    model = build_structured_ranker(config)
    model.load_state_dict(
        torch.load(args.model_dir / "model.pt", map_location="cpu", weights_only=True)
    )
    model.eval()
    cases = load_structured_cases(args.data)
    collator = StructuredCollator(vocab, config)
    sample = collator(cases[: min(2, len(cases))])
    inputs = tensor_inputs(sample)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    fp32_out = args.out.with_name(f"{args.out.stem}.fp32{args.out.suffix}")
    dynamic_axes = {
        "context_ids": {0: "batch", 1: "context"},
        "context_lengths": {0: "batch"},
        "raw_pinyin_ids": {0: "batch", 1: "raw_pinyin"},
        "raw_pinyin_lengths": {0: "batch"},
        "candidate_ids": {0: "batch", 1: "candidates", 2: "candidate_chars"},
        "candidate_lengths": {0: "batch", 1: "candidates"},
        "candidate_pinyin_ids": {0: "batch", 1: "candidates", 2: "candidate_syllables"},
        "candidate_pinyin_lengths": {0: "batch", 1: "candidates"},
        "word_boundary_after": {0: "batch", 1: "candidates", 2: "candidate_syllables"},
        "correction_ids": {0: "batch", 1: "candidates"},
        "path_features": {0: "batch", 1: "candidates"},
        "candidate_mask": {0: "batch", 1: "candidates"},
        "scores": {0: "batch", 1: "candidates"},
    }
    with torch.no_grad():
        fastpath_enabled = torch.backends.mha.get_fastpath_enabled()
        torch.backends.mha.set_fastpath_enabled(False)
        try:
            torch.onnx.export(
                model,
                inputs,
                fp32_out,
                export_params=True,
                opset_version=args.opset,
                input_names=list(TENSOR_INPUT_NAMES),
                output_names=["scores"],
                dynamic_axes=dynamic_axes,
                do_constant_folding=True,
                dynamo=True,
            )
        finally:
            torch.backends.mha.set_fastpath_enabled(fastpath_enabled)
    quantize_dynamic(
        model_input=str(fp32_out),
        model_output=str(args.out),
        per_channel=False,
        reduce_range=False,
        weight_type=QuantType.QInt8,
        extra_options={"MatMulConstBOnly": True},
    )
    fp32_external_data = fp32_out.with_name(fp32_out.name + ".data")
    fp32_total_bytes = fp32_out.stat().st_size + (
        fp32_external_data.stat().st_size if fp32_external_data.is_file() else 0
    )
    graph = onnx.load(args.out)
    onnx.checker.check_model(graph)
    options = ort.SessionOptions()
    options.intra_op_num_threads = 2
    options.inter_op_num_threads = 1
    options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    session = ort.InferenceSession(str(args.out), sess_options=options, providers=["CPUExecutionProvider"])
    verification_batches = [cases[: min(2, len(cases))]] + [
        [case] for case in cases[: min(32, len(cases))]
    ]
    maximum_error = 0.0
    rank_equal = True
    top1_equal = True
    top1_matches = 0
    top1_comparisons = 0
    with torch.no_grad():
        for verification_cases in verification_batches:
            verification = StructuredCollator(vocab, config)(verification_cases)
            verification_inputs = tensor_inputs(verification)
            expected = model(*verification_inputs).numpy()
            actual = session.run(
                ["scores"],
                {
                    name: tensor.numpy()
                    for name, tensor in zip(TENSOR_INPUT_NAMES, verification_inputs)
                },
            )[0]
            maximum_error = max(
                maximum_error, float(np.max(np.abs(expected - actual)))
            )
            rank_equal = rank_equal and bool(
                np.array_equal(expected.argsort(axis=1), actual.argsort(axis=1))
            )
            top1_equal = top1_equal and bool(
                np.array_equal(expected.argmax(axis=1), actual.argmax(axis=1))
            )
            top1_matches += int(
                np.sum(expected.argmax(axis=1) == actual.argmax(axis=1))
            )
            top1_comparisons += expected.shape[0]
    top1_agreement = top1_matches / top1_comparisons
    if maximum_error > 0.25 or top1_agreement < 0.95:
        raise RuntimeError(
            "structured INT8 ONNX parity failed: "
            f"max_abs_error={maximum_error}, top1_agreement={top1_agreement}"
        )
    validation_evaluation = evaluate_quantized(
        session,
        collator,
        [case for case in cases if case.split == "validation"],
        args.evaluation_batch_size,
        selective_threshold=(config.selective_gate_threshold or None),
        fit_gate=config.selective_gate_threshold == 0.0,
    )
    threshold = (
        config.selective_gate_threshold
        if config.selective_gate_threshold > 0.0
        else validation_evaluation["selective_gate"]["threshold"]
    )
    test_evaluation = evaluate_quantized(
        session,
        collator,
        [case for case in cases if case.split == "test"],
        args.evaluation_batch_size,
        selective_threshold=threshold,
    )
    evaluation = {"validation": validation_evaluation, "test": test_evaluation}
    latency_cases = [case for case in cases if case.split == "test"][:512]
    latency_us: list[float] = []
    for index, case in enumerate(latency_cases):
        started = time.perf_counter_ns()
        run_ort(session, collator, [case])
        elapsed_us = (time.perf_counter_ns() - started) / 1_000.0
        if index >= 16:
            latency_us.append(elapsed_us)
    latency = {
        "cases": len(latency_us),
        "p50_us": percentile(latency_us, 0.50),
        "p95_us": percentile(latency_us, 0.95),
        "p99_us": percentile(latency_us, 0.99),
        "maximum_us": max(latency_us, default=0.0),
    }
    report = {
        "schema": "cnime-structured-listwise-export-v2",
        "opset": args.opset,
        "quantization": "dynamic-int8-per-tensor",
        "runtime_selective_gate_threshold": config.selective_gate_threshold,
        "fp32_file": fp32_out.name,
        "fp32_file_bytes": fp32_total_bytes,
        "file_bytes": args.out.stat().st_size,
        "size_ratio": args.out.stat().st_size / fp32_total_bytes,
        "max_abs_error": maximum_error,
        "top1_equal": top1_equal,
        "top1_agreement": top1_agreement,
        "top1_comparisons": top1_comparisons,
        "rank_equal": rank_equal,
        "inputs": list(TENSOR_INPUT_NAMES),
        "quantized_evaluation": evaluation,
        "single_case_latency": latency,
    }
    args.out.with_suffix(".export.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(
        "exported_int8 "
        f"bytes={report['file_bytes']} size_ratio={report['size_ratio']:.4f} "
        f"max_abs_error={maximum_error:.8g} top1_agreement={top1_agreement:.6f} "
        f"validation_top1={evaluation['validation']['top1']:.6f} "
        f"test_top1={evaluation['test']['top1']:.6f} "
        f"p95_us={latency['p95_us']:.0f}"
    )


if __name__ == "__main__":
    main()
