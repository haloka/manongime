"""Export the autoregressive pinyin-to-character model for prefix-tree scoring in the Host (docs/112).

One request has one syllable sequence (the decoder first's split) and up to 16 candidates of that
split. The context, the syllables and the candidates' character prefixes form one sequence: the context
and syllables see each other; a prefix node (the empty prefix, then every distinct candidate prefix
shorter than the span) sees them, its ancestors and itself, and predicts the next character over its
syllable's homophone set (a table embedded in the graph, so only those characters are scored). A
candidate's score is the sum of its edges. Characters outside the vocabulary or the homophone set get
the floor and `edge_member` false.

The script checks the tree pass against sequential scoring (cnime_train.p2c.Scorer), exports FP32 and
dynamic INT8 (per-channel) ONNX models and checks ONNX Runtime against PyTorch. A right-to-left model
(`train-p2c-model.py --direction r2l`) is exported the same way as primary-p2c-r2l.onnx: its tree is
built from the reversed syllables and candidates, as the Host passes them.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import random
import sys

import numpy as np
import torch
import torch.nn.functional as F

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.p2c import CLS, FLOOR, MAX_SPAN, PAD, UNK, Scorer  # noqa: E402

SCHEMA = "cnime-p2c-tree-v1"
NAMES = ["context", "syllables", "node_previous", "node_syllable", "node_offset", "allowed", "edge_node", "edge_char"]


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def homophone_table(mask: np.ndarray) -> np.ndarray:
    """Syllable x slot: the character ids of each syllable's homophone set, padded with PAD."""
    width = int(mask.sum(axis=1).max())
    table = np.zeros((mask.shape[0], width), dtype=np.int64)
    for syllable in range(mask.shape[0]):
        ids = np.nonzero(mask[syllable])[0]
        table[syllable, :ids.size] = ids
    return table


class TreeScorer(torch.nn.Module):
    def __init__(self, model, table: np.ndarray):
        super().__init__()
        self.model = model
        self.register_buffer("table", torch.from_numpy(table))

    def forward(self, context, syllables, node_previous, node_syllable, node_offset, allowed, edge_node, edge_char):
        model = self.model
        context_length, span_length = context.size(1), syllables.size(1)
        cls = torch.full((1, 1), CLS, dtype=torch.long)
        distance = torch.arange(context_length, 0, -1)
        x_context = model.char(torch.cat([cls, context], dim=1)) + model.distance(
            torch.cat([torch.zeros(1, dtype=torch.long), distance]))[None] + model.kind.weight[0]
        x_syllables = model.syllable(syllables) + model.offset(torch.arange(span_length))[None] + model.kind.weight[1]
        x_nodes = (model.char(node_previous) + model.syllable(node_syllable) + model.offset(node_offset)
                   + model.kind.weight[2])[None]
        x = torch.cat([x_context, x_syllables, x_nodes], dim=1)
        for block in model.blocks:
            batch, length, width = x.shape
            q, k, v = block.qkv(block.norm1(x)).view(batch, length, 3, block.heads, width // block.heads).permute(2, 0, 3, 1, 4)
            attended = F.scaled_dot_product_attention(q, k, v, attn_mask=allowed)
            x = x + block.out(attended.transpose(1, 2).reshape(batch, length, width))
            x = x + block.down(F.gelu(block.up(block.norm2(x))))
        prefix = 1 + context_length + span_length
        hidden = model.norm(x[0, prefix:]).index_select(0, edge_node)
        slots = self.table.index_select(0, node_syllable.index_select(0, edge_node))
        weights = model.char(slots)
        logits = torch.matmul(weights, hidden.unsqueeze(-1)).squeeze(-1) + model.bias[slots]
        logits = logits.masked_fill(slots == PAD, -1e4)
        log_probs = torch.log_softmax(logits, dim=-1)
        member = (slots == edge_char.unsqueeze(1)) & (slots != PAD)
        picked = (log_probs * member.to(log_probs.dtype)).sum(dim=1)
        known = member.any(dim=1)
        return torch.where(known, picked, torch.full_like(picked, FLOOR)), known


def build_tree(context: list[int], syllables: list[int], candidates: list[list[int]]):
    """Reference construction mirrored by the Host."""
    nodes = [(CLS, 0, -1)]  # (previous character, depth, parent)
    children, edges, edge_index, paths = {}, [], {}, []
    for candidate in candidates:
        node, path = 0, []
        for depth, char in enumerate(candidate):
            key = (node, char)
            if key not in edge_index:
                edge_index[key] = len(edges)
                edges.append(key)
            path.append(edge_index[key])
            if depth + 1 < len(candidate):
                if key not in children:
                    children[key] = len(nodes)
                    nodes.append((char, depth + 1, node))
                node = children[key]
        paths.append(path)
    # The Host cannot pass an empty tensor: one padding token stands in, hidden from every query.
    padded = not context
    context = context or [PAD]
    prefix = 1 + len(context) + len(syllables)
    total = prefix + len(nodes)
    allowed = np.zeros((total, total), dtype=bool)
    allowed[:, :prefix] = True
    if padded:
        allowed[:, 1] = False
    for index in range(len(nodes)):
        ancestor = index
        while ancestor >= 0:
            allowed[prefix + index, prefix + ancestor] = True
            ancestor = nodes[ancestor][2]
    return {"context": np.array([context], dtype=np.int64).reshape(1, len(context)),
            "syllables": np.array([syllables], dtype=np.int64),
            "node_previous": np.array([n[0] for n in nodes], dtype=np.int64),
            "node_syllable": np.array([syllables[n[1]] for n in nodes], dtype=np.int64),
            "node_offset": np.array([n[1] for n in nodes], dtype=np.int64),
            "allowed": allowed[None, None],
            "edge_node": np.array([e[0] for e in edges], dtype=np.int64),
            "edge_char": np.array([e[1] for e in edges], dtype=np.int64), "paths": paths}


def sample_requests(scorer: Scorer, runs: list[Path], count: int, seed: int):
    requests = []
    for run in runs:
        with (run / "host.stdout.log").open(encoding="utf-8") as stream:
            for line in stream:
                if not line.startswith("trace=language_decision"):
                    continue
                t = json.loads(line[line.index("{"):])
                cands = [c["text"] for c in t.get("candidates", [])]
                if not cands or len(cands[0]) > MAX_SPAN:
                    continue
                split = scorer.segment(t["raw"], cands[0])
                if split is None:
                    continue
                texts = [x for x in cands if len(x) == len(split) and all(
                    not scorer.readings.get(ch) or s in scorer.readings[ch] for ch, s in zip(x, split))][:16]
                requests.append((t["context"], split, texts))
    random.Random(seed).shuffle(requests)
    return requests[:count]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True, help="model.pt of train-p2c-model.py --architecture ar")
    parser.add_argument("--run", type=Path, action="append", required=True, help="traced replay for parity samples")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--samples", type=int, default=300)
    args = parser.parse_args()
    import onnxruntime as ort
    from onnxruntime.quantization import QuantType, quantize_dynamic
    scorer = Scorer(args.model)
    if not scorer.autoregressive:
        raise SystemExit("only the autoregressive model is exported for tree scoring")
    tree = TreeScorer(scorer.model, homophone_table(scorer.mask)).eval()
    requests = sample_requests(scorer, args.run, args.samples, 20261009)

    def inputs(context, split, texts):
        if scorer.reverse:
            split, texts = split[::-1], [text[::-1] for text in texts]
        ids = scorer.context_ids(context)
        built = build_tree(ids, [scorer.syllables[s] for s in split],
                           [[scorer.characters.get(ch, UNK) for ch in text] for text in texts])
        return built

    worst_tree = 0.0
    with torch.no_grad():
        for context, split, texts in requests:
            built = inputs(context, split, texts)
            edges, _ = tree(*(torch.from_numpy(built[name]) for name in NAMES))
            tree_scores = [float(edges[path].sum()) for path in built["paths"]]
            sequential = [value for value, _ in scorer.score([(context, [(split, texts)])])[0][0]]
            worst_tree = max(worst_tree, max(abs(a - b) for a, b in zip(tree_scores, sequential)))
    args.out.mkdir(parents=True, exist_ok=False)
    stem = "primary-p2c-r2l" if scorer.reverse else "primary-p2c"
    fp32, int8 = args.out / f"{stem}.fp32.onnx", args.out / f"{stem}.onnx"
    example = inputs(*requests[0])
    torch.onnx.export(tree, tuple(torch.from_numpy(example[name]) for name in NAMES), str(fp32), input_names=NAMES,
                      output_names=["edge_log_prob", "edge_member"], opset_version=17, dynamo=False,
                      dynamic_axes={"context": {1: "context"}, "syllables": {1: "span"}, "node_previous": {0: "nodes"},
                                    "node_syllable": {0: "nodes"}, "node_offset": {0: "nodes"},
                                    "allowed": {2: "tokens", 3: "tokens"}, "edge_node": {0: "edges"},
                                    "edge_char": {0: "edges"}, "edge_log_prob": {0: "edges"}, "edge_member": {0: "edges"}})
    quantize_dynamic(str(fp32), str(int8), weight_type=QuantType.QInt8, per_channel=True)
    sessions = {name: ort.InferenceSession(str(path), providers=["CPUExecutionProvider"]) for name, path in (("fp32", fp32), ("int8", int8))}
    worst = {"fp32": 0.0, "int8": 0.0}
    with torch.no_grad():
        for request in requests:
            built = inputs(*request)
            reference = tree(*(torch.from_numpy(built[name]) for name in NAMES))[0].numpy()
            for name, session in sessions.items():
                values = session.run(None, {n: built[n] for n in NAMES})[0]
                worst[name] = max(worst[name], float(np.abs(values - reference).max()))
    vocabulary = sorted(scorer.characters, key=scorer.characters.get)
    syllables = sorted(scorer.syllables, key=scorer.syllables.get)
    (args.out / "primary-p2c-vocab.json").write_text(json.dumps({"characters": vocabulary, "syllables": syllables},
                                                                ensure_ascii=False), encoding="utf-8")
    report = {"schema": SCHEMA, "direction": "r2l" if scorer.reverse else "l2r",
              "source_model": str(args.model.resolve()), "source_sha256": digest(args.model),
              "inputs": NAMES, "outputs": ["edge_log_prob", "edge_member"], "floor": FLOOR,
              "quantization": "dynamic INT8, per-channel weights", "parity_samples": len(requests),
              "tree_vs_sequential_max_abs": worst_tree, "onnx_fp32_vs_torch_max_abs": worst["fp32"],
              "onnx_int8_vs_torch_max_abs": worst["int8"], "fp32_bytes": fp32.stat().st_size,
              "int8_bytes": int8.stat().st_size, "model_sha256": digest(int8),
              "vocab_sha256": digest(args.out / "primary-p2c-vocab.json")}
    (args.out / f"{stem}.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({k: report[k] for k in ("parity_samples", "tree_vs_sequential_max_abs", "onnx_fp32_vs_torch_max_abs",
                                            "onnx_int8_vs_torch_max_abs", "fp32_bytes", "int8_bytes")}))


if __name__ == "__main__":
    main()
