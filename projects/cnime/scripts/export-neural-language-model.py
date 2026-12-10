"""Export the character Transformer language model for prefix-tree scoring in the Host.

The Host scores the top primary-decision candidates of one request in a single forward pass: the
editor context is a chain of nodes, the candidates form a prefix tree under its last node, every
node attends to itself and its ancestors, and the model returns log P(token | path to parent) for
each tree edge. A candidate's score is the sum over its edges. This script checks the tree pass
against sequential scoring, exports FP32 and dynamic INT8 ONNX models, and checks ONNX Runtime.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import random

import numpy as np
import torch
import torch.nn.functional as F

spec = importlib.util.spec_from_file_location("neural_train", Path(__file__).with_name("train-neural-language-model.py"))
neural = importlib.util.module_from_spec(spec)
spec.loader.exec_module(neural)
spec = importlib.util.spec_from_file_location("neural_score", Path(__file__).with_name("score-neural-candidates.py"))
scorer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scorer)
SCHEMA = "cnime-character-neural-tree-v1"
MAX_CONTEXT_TOKENS = 64


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


class TreeScorer(torch.nn.Module):
    def __init__(self, model):
        super().__init__()
        self.model = model

    def forward(self, tokens, positions, allowed, edge_parent, edge_token):
        model = self.model
        x = model.embed(tokens) + model.position(positions)
        for block in model.blocks:
            batch, length, width = x.shape
            q, k, v = block.qkv(block.norm1(x)).view(batch, length, 3, block.heads, width // block.heads).permute(2, 0, 3, 1, 4)
            attended = F.scaled_dot_product_attention(q, k, v, attn_mask=allowed)
            x = x + block.out(attended.transpose(1, 2).reshape(batch, length, width))
            x = x + block.down(F.gelu(block.up(block.norm2(x))))
        hidden = model.norm(x[0].index_select(0, edge_parent))
        log_probabilities = torch.log_softmax(hidden @ model.head.weight.t(), dim=-1)
        return log_probabilities.gather(1, edge_token.unsqueeze(1)).squeeze(1)


def build_tree(context: list[int], candidates: list[list[int]]):
    """Reference construction mirrored by the Host: context chain, then a prefix tree."""
    tokens, positions, parent = list(context), list(range(len(context))), [index - 1 for index in range(len(context))]
    children, paths = {}, []
    for candidate in candidates:
        node, path = len(context) - 1, []
        for token in candidate:
            key = (node, token)
            if key not in children:
                children[key] = len(tokens)
                tokens.append(token)
                positions.append(positions[node] + 1)
                parent.append(node)
            node = children[key]
            path.append(node)
        paths.append(path)
    size = len(tokens)
    allowed = np.zeros((size, size), dtype=bool)
    for node in range(size):
        ancestor = node
        while ancestor >= 0:
            allowed[node, ancestor] = True
            ancestor = parent[ancestor]
    edges = list(range(len(context), size))
    edge_index = {node: index for index, node in enumerate(edges)}
    return {"tokens": np.array([tokens], dtype=np.int64), "positions": np.array([positions], dtype=np.int64),
            "allowed": allowed[None, None], "edge_parent": np.array([parent[n] for n in edges], dtype=np.int64),
            "edge_token": np.array([tokens[n] for n in edges], dtype=np.int64),
            "paths": [[edge_index[n] for n in path] for path in paths]}


def sample_requests(runs, index, count, top_k, seed):
    requests = []
    for run in runs:
        for trace in scorer.read_traces(run):
            cands = sorted(trace["candidates"], key=lambda c: -(c["lexical"] + c["language"] + c["association"]))[:top_k]
            texts = [[index.get(ch, neural.UNK) for ch in c["text"]] for c in cands]
            if not texts or max(map(len, texts)) > 127 - MAX_CONTEXT_TOKENS - 1:
                continue
            requests.append((scorer.context_tokens(trace["context"], index, "full", MAX_CONTEXT_TOKENS), texts))
    random.Random(seed).shuffle(requests)
    return requests[:count]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True, help="model.pt from train-neural-language-model.py")
    parser.add_argument("--run", type=Path, action="append", required=True, help="traced validation replay for parity samples")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--samples", type=int, default=300)
    parser.add_argument("--top-k", type=int, default=8)
    args = parser.parse_args()
    import onnxruntime as ort
    from onnxruntime.quantization import QuantType, quantize_dynamic
    checkpoint = torch.load(args.model, map_location="cpu")
    config = checkpoint["config"]
    model = neural.CharacterLanguageModel(config["vocabulary"], config["width"], config["layers"], config["heads"],
                                          config["hidden"], config["context"], 0.0)
    model.load_state_dict(checkpoint["state"])
    model.eval()
    vocabulary = checkpoint["vocabulary"]
    index = {token: position for position, token in enumerate(vocabulary)}
    tree = TreeScorer(model).eval()
    requests = sample_requests(args.run, index, args.samples, args.top_k, 20261002)
    # 1. Tree pass equals sequential scoring of every candidate.
    worst_tree = 0.0
    with torch.no_grad():
        for context, texts in requests:
            built = build_tree(context, texts)
            edges = tree(*(torch.from_numpy(built[name]) for name in ("tokens", "positions", "allowed", "edge_parent", "edge_token")))
            tree_scores = [float(edges[path].sum()) for path in built["paths"]]
            sequential = scorer.score_batch(model, [context + text for text in texts], [len(context)] * len(texts), torch.device("cpu"))
            worst_tree = max(worst_tree, max(abs(a - b) for a, b in zip(tree_scores, sequential)))
    args.out.mkdir(parents=True, exist_ok=False)
    fp32, int8 = args.out / "primary-neural.fp32.onnx", args.out / "primary-neural.onnx"
    example = build_tree(requests[0][0], requests[0][1])
    names = ["tokens", "positions", "allowed", "edge_parent", "edge_token"]
    torch.onnx.export(tree, tuple(torch.from_numpy(example[name]) for name in names), str(fp32), input_names=names,
                      output_names=["edge_log_prob"], opset_version=17, dynamo=False,
                      dynamic_axes={"tokens": {1: "nodes"}, "positions": {1: "nodes"}, "allowed": {2: "nodes", 3: "nodes"},
                                    "edge_parent": {0: "edges"}, "edge_token": {0: "edges"}, "edge_log_prob": {0: "edges"}})
    # Per-channel weight scales: per-tensor INT8 drifted up to 1.45 nats from FP32 and moved validation
    # top-1/top-3 by +13/-11; per-channel stays within +2/-4 of FP32 (docs/97).
    quantize_dynamic(str(fp32), str(int8), weight_type=QuantType.QInt8, per_channel=True)
    # 2. ONNX Runtime FP32 / INT8 against the PyTorch tree pass.
    sessions = {name: ort.InferenceSession(str(path), providers=["CPUExecutionProvider"]) for name, path in (("fp32", fp32), ("int8", int8))}
    worst = {"fp32": 0.0, "int8": 0.0}
    with torch.no_grad():
        for context, texts in requests:
            built = build_tree(context, texts)
            reference = tree(*(torch.from_numpy(built[name]) for name in names)).numpy()
            for name, session in sessions.items():
                values = session.run(None, {n: built[n] for n in names})[0]
                worst[name] = max(worst[name], float(np.abs(values - reference).max()))
    (args.out / "primary-neural-vocab.json").write_text(json.dumps(vocabulary, ensure_ascii=False), encoding="utf-8")
    report = {"schema": SCHEMA, "source_model": str(args.model.resolve()), "source_sha256": digest(args.model),
              "config": config, "max_context_tokens": MAX_CONTEXT_TOKENS, "special_tokens": neural.SPECIALS,
              "inputs": names, "output": "edge_log_prob", "quantization": "dynamic INT8, per-channel weights",
              "parity_samples": len(requests),
              "tree_vs_sequential_max_abs": worst_tree, "onnx_fp32_vs_torch_max_abs": worst["fp32"],
              "onnx_int8_vs_torch_max_abs": worst["int8"], "fp32_bytes": fp32.stat().st_size, "int8_bytes": int8.stat().st_size,
              "model_sha256": digest(int8), "vocab_sha256": digest(args.out / "primary-neural-vocab.json")}
    (args.out / "primary-neural.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({k: report[k] for k in ("parity_samples", "tree_vs_sequential_max_abs", "onnx_fp32_vs_torch_max_abs",
                                            "onnx_int8_vs_torch_max_abs", "fp32_bytes", "int8_bytes")}))


if __name__ == "__main__":
    main()
