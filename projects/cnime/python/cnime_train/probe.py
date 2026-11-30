from __future__ import annotations

import argparse
import json
import math
from pathlib import Path

import numpy as np
import onnxruntime as ort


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
CANDIDATES = [
    ("现金", 300.0),
    ("先进", 200.0),
    ("现今", 100.0),
    ("陷进", 50.0),
    ("献金", 25.0),
]


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="CNIME Python ORT parity probe")
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--model-dir", type=Path, required=True)
    parser.add_argument("--context", required=True)
    return parser.parse_args()


def load_json(path: Path) -> dict[str, object]:
    return json.loads(path.read_text(encoding="utf-8"))


def prepare(model_dir: Path, context: str) -> dict[str, np.ndarray]:
    config = load_json(model_dir / "config.json")
    vocab = load_json(model_dir / "vocab.json")
    chars = {str(key): int(value) for key, value in vocab["chars"].items()}
    pinyin = {str(key): int(value) for key, value in vocab["pinyin"].items()}
    unknown_char = chars["<unk>"]
    unknown_pinyin = pinyin["<unk>"]
    context_values = list(context)[-int(config["max_context"]):] or ["<bos>"]
    context_ids = np.asarray(
        [[chars.get(value, unknown_char) for value in context_values]], dtype=np.int64
    )
    pinyin_values = ["xian", "jin"]
    pinyin_ids = np.asarray(
        [[pinyin.get(value, unknown_pinyin) for value in pinyin_values]], dtype=np.int64
    )
    maximum_chars = max(len(term) for term, _ in CANDIDATES)
    candidate_ids = np.zeros((1, len(CANDIDATES), maximum_chars), dtype=np.int64)
    candidate_lengths = np.ones((1, len(CANDIDATES)), dtype=np.int64)
    base_feature_dim = int(config.get("base_feature_dim", 2))
    base_features = np.zeros(
        (1, len(CANDIDATES), base_feature_dim), dtype=np.float32
    )
    for index, (term, weight) in enumerate(CANDIDATES):
        values = list(term)
        candidate_lengths[0, index] = len(values)
        candidate_ids[0, index, : len(values)] = [
            chars.get(value, unknown_char) for value in values
        ]
        base_features[0, index, 0] = math.log1p(max(weight, 0.0))
        base_features[0, index, 1] = 1.0 / (index + 1)
    values = [
        context_ids,
        np.asarray([len(context_values)], dtype=np.int64),
        pinyin_ids,
        np.asarray([len(pinyin_values)], dtype=np.int64),
        candidate_ids,
        candidate_lengths,
        base_features,
        np.ones((1, len(CANDIDATES)), dtype=np.bool_),
    ]
    return dict(zip(INPUT_NAMES, values))


def main() -> None:
    args = parse_args()
    options = ort.SessionOptions()
    options.intra_op_num_threads = 2
    options.inter_op_num_threads = 1
    options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    session = ort.InferenceSession(
        str(args.model), sess_options=options, providers=["CPUExecutionProvider"]
    )
    scores = session.run(["scores"], prepare(args.model_dir, args.context))[0][0]
    if scores.shape != (len(CANDIDATES),) or not np.isfinite(scores).all():
        raise RuntimeError("invalid score output")
    selected = int(np.argmax(scores))
    print(
        json.dumps(
            {
                "schema_version": 1,
                "runtime_version": ort.__version__,
                "selected_text": CANDIDATES[selected][0],
                "scores": [
                    {"text": candidate[0], "score": float(score)}
                    for candidate, score in zip(CANDIDATES, scores)
                ],
            },
            ensure_ascii=False,
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
