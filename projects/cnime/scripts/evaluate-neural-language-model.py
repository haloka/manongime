"""Intrinsic comparison and CPU cost estimate for the offline neural character language model.

bits:    bits per character on validation clauses for the shipped n-gram and the neural model, both
         starting at <bos> and scoring only clauses whose characters are in both vocabularies.
latency: export to ONNX, dynamic INT8 quantization, and CPU time to score the candidate set of each
         traced validation request in one batch (an upper bound: no key/value or prefix sharing).
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import math
from pathlib import Path
import sys
import time

import numpy as np
import torch
import torch.nn.functional as F

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))
spec = importlib.util.spec_from_file_location("neural_train", Path(__file__).with_name("train-neural-language-model.py"))
neural = importlib.util.module_from_spec(spec)
spec.loader.exec_module(neural)
spec = importlib.util.spec_from_file_location("neural_score", Path(__file__).with_name("score-neural-candidates.py"))
scorer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scorer)


def load(path: Path, device):
    checkpoint = torch.load(path, map_location="cpu")
    config = checkpoint["config"]
    model = neural.CharacterLanguageModel(config["vocabulary"], config["width"], config["layers"], config["heads"],
                                          config["hidden"], config["context"], 0.0)
    model.load_state_dict(checkpoint["state"])
    return model.to(device).eval(), {c: i for i, c in enumerate(checkpoint["vocabulary"])}, config


def bits(args):
    from cnime_train.primary_language import PrimaryLanguageModel
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    model, index, config = load(args.model, device)
    ngram = PrimaryLanguageModel(args.ngram)
    ngram_chars = set(ngram.ids) if hasattr(ngram, "ids") else None
    clauses = []
    for line in args.validation.read_text(encoding="utf-8").splitlines():
        for clause in line.split("|"):
            if 2 <= len(clause) <= config["context"] - 2 and all(c in index for c in clause) and \
                    (ngram_chars is None or all(c in ngram_chars for c in clause)):
                clauses.append(clause)
        if len(clauses) >= args.clauses:
            break
    clauses = clauses[: args.clauses]
    ngram_total = 0.0
    unknown = 0
    for offset in range(0, len(clauses), 2000):
        for (value, flagged) in ngram.score(clauses[offset:offset + 2000], ""):
            ngram_total += value
            unknown += bool(flagged)
    neural_total = 0.0
    with torch.no_grad():
        for offset in range(0, len(clauses), 512):
            chunk = clauses[offset:offset + 512]
            sequences = [[neural.BOS] + [index[c] for c in clause] for clause in chunk]
            neural_total += sum(scorer.score_batch(model, sequences, [1] * len(sequences), device))
    characters = sum(len(c) for c in clauses)
    result = {"clauses": len(clauses), "characters": characters, "ngram_unknown_clauses": unknown,
              "ngram_bits_per_character": -ngram_total / characters / math.log(2),
              "neural_bits_per_character": -neural_total / characters / math.log(2)}
    print(json.dumps(result, ensure_ascii=False))
    if args.out:
        args.out.write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")


def latency(args):
    import onnxruntime as ort
    from onnxruntime.quantization import QuantType, quantize_dynamic
    model, index, config = load(args.model, torch.device("cpu"))
    fp32, int8 = args.out_dir / "model.fp32.onnx", args.out_dir / "model.int8.onnx"
    args.out_dir.mkdir(parents=True, exist_ok=True)
    example = torch.randint(5, config["vocabulary"], (4, 24))
    torch.onnx.export(model, (example,), str(fp32), input_names=["tokens"], output_names=["logits"],
                      dynamic_axes={"tokens": {0: "batch", 1: "length"}, "logits": {0: "batch", 1: "length"}},
                      opset_version=17, dynamo=False)
    quantize_dynamic(str(fp32), str(int8), weight_type=QuantType.QInt8)
    requests = []
    for run in args.run:
        for trace in scorer.read_traces(run):
            texts = [c["text"] for c in trace["candidates"]]
            prefix = scorer.context_tokens(trace["context"], index, "full", args.context_characters)
            requests.append([prefix + [index.get(ch, neural.UNK) for ch in text] for text in texts])
    result = {"requests": len(requests), "fp32_bytes": fp32.stat().st_size, "int8_bytes": int8.stat().st_size,
              "candidates_per_request_p50": int(np.median([len(r) for r in requests])),
              "candidates_per_request_p95": int(np.percentile([len(r) for r in requests], 95)),
              "length_p95": int(np.percentile([max(len(s) for s in r) for r in requests], 95))}
    for threads in args.threads:
        options = ort.SessionOptions()
        options.intra_op_num_threads = threads
        options.inter_op_num_threads = 1
        session = ort.InferenceSession(str(int8), options, providers=["CPUExecutionProvider"])
        timings = []
        for request in requests[: args.requests]:
            length = max(len(s) for s in request)
            tokens = np.zeros((len(request), length), dtype=np.int64)
            for row, sequence in enumerate(request):
                tokens[row, :len(sequence)] = sequence
            started = time.perf_counter()
            session.run(None, {"tokens": tokens})
            timings.append((time.perf_counter() - started) * 1000)
        timings.sort()
        pick = lambda q: round(timings[int((len(timings) - 1) * q)], 2)
        result[f"int8_threads_{threads}_ms"] = {"p50": pick(0.5), "p95": pick(0.95), "p99": pick(0.99), "max": round(timings[-1], 2)}
        print(json.dumps({"threads": threads, **result[f"int8_threads_{threads}_ms"]}), flush=True)
    (args.out_dir / "latency.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(result, ensure_ascii=False))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    b = sub.add_parser("bits")
    b.add_argument("--model", type=Path, required=True)
    b.add_argument("--ngram", type=Path, required=True)
    b.add_argument("--validation", type=Path, required=True)
    b.add_argument("--clauses", type=int, default=20000)
    b.add_argument("--out", type=Path)
    l = sub.add_parser("latency")
    l.add_argument("--model", type=Path, required=True)
    l.add_argument("--run", type=Path, action="append", required=True)
    l.add_argument("--out-dir", type=Path, required=True)
    l.add_argument("--threads", type=int, action="append", default=[])
    l.add_argument("--requests", type=int, default=1000)
    l.add_argument("--context-characters", type=int, default=64)
    args = parser.parse_args()
    if args.command == "bits":
        bits(args)
    else:
        args.threads = args.threads or [1, 4]
        latency(args)


if __name__ == "__main__":
    main()
