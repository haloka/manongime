from __future__ import annotations

import argparse
import json
from pathlib import Path

import numpy as np
import onnx
import onnxruntime as ort
import torch

from .data import Collator, load_cases, load_vocabularies, tensor_inputs
from .model import ModelConfig, Ranker


INPUT_NAMES = [
    "context_ids",
    "context_lengths",
    "pinyin_ids",
    "pinyin_lengths",
    "candidate_ids",
    "candidate_lengths",
    "base_features",
    "candidate_mask",
]


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Export and verify a CNIME ranker as ONNX")
    parser.add_argument("--model-dir", type=Path, required=True)
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--opset", type=int, default=18)
    return parser.parse_args()


def load_model(model_dir: Path) -> tuple[Ranker, ModelConfig, Collator]:
    config = ModelConfig.from_dict(
        json.loads((model_dir / "config.json").read_text(encoding="utf-8"))
    )
    vocabularies = load_vocabularies(model_dir / "vocab.json")
    model = Ranker(config)
    model.load_state_dict(
        torch.load(model_dir / "model.pt", map_location="cpu", weights_only=True)
    )
    model.eval()
    collator = Collator(
        vocabularies,
        config.max_context,
        config.max_pinyin,
        config.max_candidate_chars,
        config.max_candidates,
        config.base_feature_dim,
    )
    return model, config, collator


def make_sample(
    data: Path, collator: Collator, count: int = 2
) -> tuple[dict[str, object], tuple[torch.Tensor, ...]]:
    cases = load_cases(data)
    preferred = [case for case in cases if case.split == "test"] or cases
    batch = collator(preferred[: min(count, len(preferred))])
    return batch, tensor_inputs(batch)


def export_and_verify(
    model_dir: Path, data: Path, output: Path, opset: int
) -> dict[str, object]:
    model, config, collator = load_model(model_dir)
    export_count = 2 if config.architecture == "transformer" else 1
    _, inputs = make_sample(data, collator, count=export_count)
    output.parent.mkdir(parents=True, exist_ok=True)
    dynamic_axes = {
        "context_ids": {0: "batch", 1: "context"},
        "context_lengths": {0: "batch"},
        "pinyin_ids": {0: "batch", 1: "pinyin"},
        "pinyin_lengths": {0: "batch"},
        "candidate_ids": {0: "batch", 1: "candidates", 2: "candidate_chars"},
        "candidate_lengths": {0: "batch", 1: "candidates"},
        "base_features": {0: "batch", 1: "candidates"},
        "candidate_mask": {0: "batch", 1: "candidates"},
        "scores": {0: "batch", 1: "candidates"},
    }
    with torch.no_grad():
        torch_scores = model(*inputs).cpu().numpy()
    if config.architecture == "transformer":
        batch = torch.export.Dim("batch", min=1, max=64)
        context = torch.export.Dim("context", min=1, max=config.max_context)
        pinyin = torch.export.Dim("pinyin", min=1, max=config.max_pinyin)
        candidates = torch.export.Dim(
            "candidates", min=2, max=config.max_candidates
        )
        candidate_chars = torch.export.Dim(
            "candidate_chars", min=1, max=config.max_candidate_chars
        )
        dynamic_shapes = {
            "context_ids": {0: batch, 1: context},
            "context_lengths": {0: batch},
            "pinyin_ids": {0: batch, 1: pinyin},
            "pinyin_lengths": {0: batch},
            "candidate_ids": {0: batch, 1: candidates, 2: candidate_chars},
            "candidate_lengths": {0: batch, 1: candidates},
            "base_features": {0: batch, 1: candidates},
            "candidate_mask": {0: batch, 1: candidates},
        }
        torch.onnx.export(
            model,
            inputs,
            output,
            export_params=True,
            opset_version=opset,
            input_names=INPUT_NAMES,
            output_names=["scores"],
            dynamic_shapes=dynamic_shapes,
            dynamo=True,
            external_data=False,
            optimize=True,
        )
    else:
        torch.onnx.export(
            model,
            inputs,
            output,
            export_params=True,
            opset_version=opset,
            do_constant_folding=True,
            input_names=INPUT_NAMES,
            output_names=["scores"],
            dynamic_axes=dynamic_axes,
            dynamo=False,
        )
    graph = onnx.load(output)
    onnx.checker.check_model(graph)
    session = ort.InferenceSession(
        str(output), providers=["CPUExecutionProvider"], sess_options=session_options()
    )
    feeds = {name: tensor.cpu().numpy() for name, tensor in zip(INPUT_NAMES, inputs)}
    ort_scores = session.run(["scores"], feeds)[0]
    maximum_error = float(np.max(np.abs(torch_scores - ort_scores)))
    rank_equal = bool(np.array_equal(torch_scores.argsort(axis=1), ort_scores.argsort(axis=1)))
    # Re-run with batch=1 and a different dynamic shape. This catches the common
    # implicit-GRU-state export bug that a single batch=2 parity check misses.
    secondary_count = 1 if export_count > 1 else 2
    _, single_inputs = make_sample(data, collator, count=secondary_count)
    with torch.no_grad():
        single_torch = model(*single_inputs).cpu().numpy()
    single_feeds = {
        name: tensor.cpu().numpy() for name, tensor in zip(INPUT_NAMES, single_inputs)
    }
    single_ort = session.run(["scores"], single_feeds)[0]
    single_error = float(np.max(np.abs(single_torch - single_ort)))
    single_rank_equal = bool(
        np.array_equal(single_torch.argsort(axis=1), single_ort.argsort(axis=1))
    )
    maximum_error = max(maximum_error, single_error)
    rank_equal = rank_equal and single_rank_equal
    if maximum_error > 1e-4 or not rank_equal:
        raise RuntimeError(
            f"ONNX parity failed: max_abs_error={maximum_error}, rank_equal={rank_equal}"
        )
    operator_counts: dict[str, int] = {}
    for node in graph.graph.node:
        operator_counts[node.op_type] = operator_counts.get(node.op_type, 0) + 1
    report = {
        "schema_version": 1,
        "architecture": config.architecture,
        "opset": opset,
        "onnx_version": onnx.__version__,
        "onnxruntime_version": ort.__version__,
        "file_bytes": output.stat().st_size,
        "max_abs_error": maximum_error,
        "rank_equal": rank_equal,
        "validated_batch_sizes": sorted({inputs[0].shape[0], single_inputs[0].shape[0]}),
        "operator_counts": dict(sorted(operator_counts.items())),
        "providers": session.get_providers(),
    }
    output.with_suffix(".export.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    return report


def session_options() -> ort.SessionOptions:
    options = ort.SessionOptions()
    options.intra_op_num_threads = 2
    options.inter_op_num_threads = 1
    options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return options


def main() -> None:
    args = parse_args()
    report = export_and_verify(args.model_dir, args.data, args.out, args.opset)
    print(
        "exported",
        f"architecture={report['architecture']}",
        f"bytes={report['file_bytes']}",
        f"max_abs_error={report['max_abs_error']:.8g}",
        f"rank_equal={report['rank_equal']}",
    )


if __name__ == "__main__":
    main()
