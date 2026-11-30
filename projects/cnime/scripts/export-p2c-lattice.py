"""Export the non-autoregressive pinyin-to-character model as the candidate lattice of B2 (docs/112).

One forward pass over the editor context and the syllables of the decoder first's segmentation gives,
for every syllable position, the log probability of each character of its homophone set (the table is
embedded in the graph). The Host keeps the best characters of every position and joins them with the
character 4-gram into whole sentences, which join the decision pool as candidates of their own.

Inputs `context` (int64 [1, n]; a lone padding token when there is no context) and `syllables` (int64
[1, span]); outputs `slot_log_prob` (float [span, slots]) and `slot_char` (int64 [span, slots], padding
for unused slots). The script checks ONNX Runtime (FP32 and dynamic INT8) against PyTorch.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import random
import sys

import numpy as np
import torch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.p2c import MAX_SPAN, PAD, Scorer  # noqa: E402

spec = importlib.util.spec_from_file_location("export_tree", Path(__file__).with_name("export-p2c-model.py"))
export_tree = importlib.util.module_from_spec(spec)
spec.loader.exec_module(export_tree)
SCHEMA = "cnime-p2c-lattice-v1"
NAMES = ["context", "syllables"]


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


class LatticeScorer(torch.nn.Module):
    def __init__(self, model, table: np.ndarray):
        super().__init__()
        self.model = model
        self.register_buffer("table", torch.from_numpy(table))

    def forward(self, context, syllables):
        valid = torch.ones_like(syllables, dtype=torch.bool)
        log_probs = self.model(context, syllables, valid)[0]  # [span, characters]
        slots = self.table.index_select(0, syllables[0])  # [span, width]
        values = log_probs.gather(1, slots)
        values = values.masked_fill(slots == PAD, -1e4)
        return values, slots


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True, help="model.pt of train-p2c-model.py (non-autoregressive)")
    parser.add_argument("--run", type=Path, action="append", required=True, help="traced replay for parity samples")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--samples", type=int, default=300)
    args = parser.parse_args()
    import onnxruntime as ort
    from onnxruntime.quantization import QuantType, quantize_dynamic
    scorer = Scorer(args.model)
    if scorer.autoregressive:
        raise SystemExit("the lattice is exported from the non-autoregressive model")
    lattice = LatticeScorer(scorer.model, export_tree.homophone_table(scorer.mask)).eval()
    requests = export_tree.sample_requests(scorer, args.run, args.samples, 20261009)

    def inputs(context, split):
        ids = scorer.context_ids(context) or [PAD]
        return {"context": np.array([ids], dtype=np.int64),
                "syllables": np.array([[scorer.syllables[s] for s in split]], dtype=np.int64)}

    worst_reference = 0.0
    with torch.no_grad():
        for context, split, _ in requests:
            built = inputs(context, split)
            values, slots = lattice(*(torch.from_numpy(built[n]) for n in NAMES))
            full = scorer.model(torch.tensor([scorer.context_ids(context)], dtype=torch.long).reshape(1, -1),
                                torch.from_numpy(built["syllables"]), torch.ones(1, len(split), dtype=torch.bool))[0]
            reference = full.gather(1, slots).masked_fill(slots == PAD, -1e4)
            worst_reference = max(worst_reference, float((values - reference).abs().max()))
    args.out.mkdir(parents=True, exist_ok=False)
    fp32, int8 = args.out / "primary-p2c-lattice.fp32.onnx", args.out / "primary-p2c-lattice.onnx"
    example = inputs(*requests[0][:2])
    torch.onnx.export(lattice, tuple(torch.from_numpy(example[n]) for n in NAMES), str(fp32), input_names=NAMES,
                      output_names=["slot_log_prob", "slot_char"], opset_version=17, dynamo=False,
                      dynamic_axes={"context": {1: "context"}, "syllables": {1: "span"},
                                    "slot_log_prob": {0: "span"}, "slot_char": {0: "span"}})
    quantize_dynamic(str(fp32), str(int8), weight_type=QuantType.QInt8, per_channel=True)
    sessions = {name: ort.InferenceSession(str(path), providers=["CPUExecutionProvider"]) for name, path in (("fp32", fp32), ("int8", int8))}
    worst = {"fp32": 0.0, "int8": 0.0}
    top8_changes, positions = 0, 0
    with torch.no_grad():
        for context, split, _ in requests:
            built = inputs(context, split)
            reference = lattice(*(torch.from_numpy(built[n]) for n in NAMES))[0].numpy()
            for name, session in sessions.items():
                values = session.run(None, built)[0]
                worst[name] = max(worst[name], float(np.abs(values - reference).max()))
                if name == "int8":
                    for row_q, row_r in zip(values, reference):
                        positions += 1
                        top8_changes += set(np.argsort(-row_q)[:8]) != set(np.argsort(-row_r)[:8])
    report = {"schema": SCHEMA, "source_model": str(args.model.resolve()), "source_sha256": digest(args.model),
              "inputs": NAMES, "outputs": ["slot_log_prob", "slot_char"], "max_span": MAX_SPAN,
              "quantization": "dynamic INT8, per-channel weights", "parity_samples": len(requests),
              "lattice_vs_model_max_abs": worst_reference, "onnx_fp32_vs_torch_max_abs": worst["fp32"],
              "onnx_int8_vs_torch_max_abs": worst["int8"],
              "int8_top8_set_changed_positions": f"{top8_changes}/{positions}",
              "fp32_bytes": fp32.stat().st_size, "int8_bytes": int8.stat().st_size,
              "model_sha256": digest(int8)}
    (args.out / "primary-p2c-lattice.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({k: report[k] for k in ("parity_samples", "lattice_vs_model_max_abs", "onnx_fp32_vs_torch_max_abs",
                                            "onnx_int8_vs_torch_max_abs", "int8_top8_set_changed_positions",
                                            "fp32_bytes", "int8_bytes")}))


if __name__ == "__main__":
    main()
