from __future__ import annotations

import argparse
import json
from pathlib import Path

import numpy as np
import onnx
import onnxruntime as ort
from onnxruntime.quantization import QuantType, quantize_dynamic

from .export import INPUT_NAMES, load_model, make_sample, session_options


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Dynamically quantize and verify a CNIME ONNX ranker")
    parser.add_argument("--model-dir", type=Path, required=True)
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--input", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    return parser.parse_args()


def quantize_and_verify(
    model_dir: Path, data: Path, input_path: Path, output_path: Path
) -> dict[str, object]:
    _, config, collator = load_model(model_dir)
    _, tensors = make_sample(data, collator)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    quantize_dynamic(
        model_input=str(input_path),
        model_output=str(output_path),
        per_channel=True,
        reduce_range=False,
        weight_type=QuantType.QInt8,
        op_types_to_quantize=["MatMul", "Gemm"],
        extra_options={"MatMulConstBOnly": True},
    )
    feeds = {name: tensor.cpu().numpy() for name, tensor in zip(INPUT_NAMES, tensors)}
    float_session = ort.InferenceSession(
        str(input_path), providers=["CPUExecutionProvider"], sess_options=session_options()
    )
    int8_session = ort.InferenceSession(
        str(output_path), providers=["CPUExecutionProvider"], sess_options=session_options()
    )
    float_scores = float_session.run(["scores"], feeds)[0]
    int8_scores = int8_session.run(["scores"], feeds)[0]
    maximum_error = float(np.max(np.abs(float_scores - int8_scores)))
    top1_equal = bool(
        np.array_equal(float_scores.argmax(axis=1), int8_scores.argmax(axis=1))
    )
    graph = onnx.load(output_path)
    operator_counts: dict[str, int] = {}
    for node in graph.graph.node:
        operator_counts[node.op_type] = operator_counts.get(node.op_type, 0) + 1
    quantized_operators = sum(
        count
        for name, count in operator_counts.items()
        if name in {"DynamicQuantizeLinear", "MatMulInteger", "QLinearMatMul"}
    )
    if quantized_operators == 0:
        raise RuntimeError("quantization produced no quantized matrix operators")
    if not top1_equal:
        raise RuntimeError("INT8 quantization changed sample Top-1 ranking")
    report = {
        "schema_version": 1,
        "architecture": config.architecture,
        "float_bytes": input_path.stat().st_size,
        "int8_bytes": output_path.stat().st_size,
        "size_ratio": output_path.stat().st_size / input_path.stat().st_size,
        "max_abs_error": maximum_error,
        "sample_top1_equal": top1_equal,
        "quantized_operator_count": quantized_operators,
        "operator_counts": dict(sorted(operator_counts.items())),
        "note": "Dynamic INT8 covers eligible MatMul/Gemm nodes; operator coverage is reported explicitly.",
    }
    output_path.with_suffix(".quantize.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    return report


def main() -> None:
    args = parse_args()
    report = quantize_and_verify(args.model_dir, args.data, args.input, args.out)
    print(
        "quantized",
        f"architecture={report['architecture']}",
        f"float_bytes={report['float_bytes']}",
        f"int8_bytes={report['int8_bytes']}",
        f"ratio={report['size_ratio']:.4f}",
        f"max_abs_error={report['max_abs_error']:.8g}",
        f"top1_equal={report['sample_top1_equal']}",
        f"quantized_ops={report['quantized_operator_count']}",
    )


if __name__ == "__main__":
    main()
