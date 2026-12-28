"""Export the character Transformer language model for prefix-tree scoring in the Host.

The Host scores the top primary-decision candidates of one request in a single forward pass: the
editor context is a chain of nodes, the candidates form a prefix tree under its last node, every
node attends to itself and its ancestors, and the model returns log P(token | path to parent) for
each tree edge (including zero-extra-node <eos>/<sep> closure edges when requested).
This script is completely self-contained: it checks prefix-tree and closure parity against
sequential PyTorch scoring, exports FP32 and per-channel dynamic INT8 ONNX models, verifies ONNX
Runtime FP32/INT8 parity + 11 score_with_closure probes, and deletes the temporary FP32 ONNX
unless --keep-fp32 is set.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import random

import numpy as np
import torch
import torch.nn.functional as F

spec = importlib.util.spec_from_file_location("neural_train", Path(__file__).with_name("train-neural-language-model.py"))
neural = importlib.util.module_from_spec(spec)
spec.loader.exec_module(neural)

SCHEMA = "cnime-character-neural-tree-v1"
MAX_CONTEXT_TOKENS = 64
MAX_CANDIDATE_CHARS = 62
SENTENCE_FINAL_CHARS = set("。！？!?；;\n\r")

CLOSURE_PROBES: list[tuple[str, str, list[str]]] = [
    ("zhedoubunengzuchengci", "", ["这都不能组成词", "这都不能组成此"]),
    ("bunengzuci", "", ["不能组词", "不能阻此"]),
    ("zuchengcizu", "", ["组成词组", "组成此组"]),
    ("anzhegefangangaiba", "", ["按这个方案改吧", "按这个方案该把"]),
    ("benjiminglinghangbanben", "", ["本机命令行版本", "本级命令行版本", "本纪命令行版本", "苯基命令行版本"]),
    ("feilehaoduoshijian", "", ["费了好多时间", "肥了好多时间", "飞了好多时间"]),
    ("ruguoxuyaoxinkaihuihua", "", ["如果需要新开会话", "如果需要新开绘画", "如果需要新开回话"]),
    ("shaoxieleyigezi", "", ["少写了一个字", "少写了一个自"]),
    ("womenxianxiehaodance", "", ["我们先写好单测", "我们先写好但测"]),
    ("lianhaoshujuku", "记得", ["连好数据库", "练好数据库"]),
    ("anzhegefanganbawentijiejue", "", ["按这个方案把问题解决", "按这个方案吧问题解决"]),
]


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def is_han(ch: str) -> bool:
    return ("\u3400" <= ch <= "\u4dbf") or ("\u4e00" <= ch <= "\u9fff")


def tokenize_context(context: str, index: dict[str, int], limit: int = MAX_CONTEXT_TOKENS) -> list[int]:
    """Exact mirror of ime-model-ort/src/neural_language.rs::tokenize_context."""
    tokens = [neural.BOS]
    for ch in context:
        if is_han(ch):
            tokens.append(index.get(ch, neural.UNK))
        elif ch in SENTENCE_FINAL_CHARS:
            if tokens[-1] != neural.BOS:
                tokens.extend([neural.EOS, neural.BOS])
        elif tokens[-1] not in (neural.SEP, neural.BOS):
            tokens.append(neural.SEP)
    if len(tokens) > limit + 1:
        tokens = tokens[-(limit + 1) :]
    return tokens


class TreeScorer(torch.nn.Module):
    def __init__(self, model):
        super().__init__()
        self.model = model

    def forward(self, tokens, positions, allowed, edge_parent, edge_token):
        model = self.model
        x = model.embed(tokens) + model.position(positions)
        for block in model.blocks:
            batch, length, width = x.shape
            q, k, v = (
                block.qkv(block.norm1(x))
                .view(batch, length, 3, block.heads, width // block.heads)
                .permute(2, 0, 3, 1, 4)
            )
            attended = F.scaled_dot_product_attention(q, k, v, attn_mask=allowed)
            x = x + block.out(attended.transpose(1, 2).reshape(batch, length, width))
            x = x + block.down(F.gelu(block.up(block.norm2(x))))
        hidden = model.norm(x[0].index_select(0, edge_parent))
        log_probabilities = torch.log_softmax(hidden @ model.head.weight.t(), dim=-1)
        return log_probabilities.gather(1, edge_token.unsqueeze(1)).squeeze(1)


def build_tree(context: list[int], candidates: list[list[int]], include_closure: bool = False):
    """Exact mirror of ime-model-ort/src/neural_language.rs::PrefixTree::build_inner."""
    tokens = list(context)
    positions = list(range(len(context)))
    parent = [idx - 1 for idx in range(len(context))]
    children: dict[tuple[int, int], int] = {}
    paths: list[list[int]] = []
    leaves: list[int] = []
    for candidate in candidates:
        node = len(context) - 1
        path: list[int] = []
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
        leaves.append(node)
    size = len(tokens)
    allowed = np.zeros((size, size), dtype=bool)
    for node in range(size):
        ancestor = node
        while ancestor >= 0:
            allowed[node, ancestor] = True
            ancestor = parent[ancestor]
    edges = list(range(len(context), size))
    edge_index = {node: idx for idx, node in enumerate(edges)}
    edge_parent = [parent[n] for n in edges]
    edge_token = [tokens[n] for n in edges]
    eos_edges: list[int] = []
    sep_edges: list[int] = []
    if include_closure:
        leaf_closure: dict[int, tuple[int, int]] = {}
        for leaf in leaves:
            if leaf not in leaf_closure:
                eos_idx = len(edge_parent)
                edge_parent.append(leaf)
                edge_token.append(neural.EOS)
                sep_idx = len(edge_parent)
                edge_parent.append(leaf)
                edge_token.append(neural.SEP)
                leaf_closure[leaf] = (eos_idx, sep_idx)
            e_idx, s_idx = leaf_closure[leaf]
            eos_edges.append(e_idx)
            sep_edges.append(s_idx)
    return {
        "tokens": np.array([tokens], dtype=np.int64),
        "positions": np.array([positions], dtype=np.int64),
        "allowed": allowed[None, None],
        "edge_parent": np.array(edge_parent, dtype=np.int64),
        "edge_token": np.array(edge_token, dtype=np.int64),
        "paths": [[edge_index[n] for n in path] for path in paths],
        "eos_edges": eos_edges,
        "sep_edges": sep_edges,
    }


@torch.no_grad()
def sequential_score_with_closure(model, context: list[int], candidate: list[int]) -> tuple[float, float, float]:
    seq = torch.tensor([context + candidate], dtype=torch.long)
    logits = model(seq)[0]
    log_probs = torch.log_softmax(logits, dim=-1)
    start = len(context)
    prefix = 0.0
    for offset, tok in enumerate(candidate):
        prefix += float(log_probs[start + offset - 1, tok])
    leaf_pos = start + len(candidate) - 1
    eos_lp = float(log_probs[leaf_pos, neural.EOS])
    sep_lp = float(log_probs[leaf_pos, neural.SEP])
    return prefix, eos_lp, sep_lp


def log_add_exp(a: float, b: float) -> float:
    hi, lo = (a, b) if a >= b else (b, a)
    return min(0.0, hi + math.log1p(math.exp(lo - hi)))


def sample_requests_from_runs(runs: list[Path], index: dict[str, int], count: int, top_k: int, seed: int):
    requests = []
    for run in runs:
        with run.open(encoding="utf-8") as f:
            for line in f:
                s = line.strip()
                if not s:
                    continue
                trace = json.loads(s)
                cands = sorted(
                    trace.get("candidates", []),
                    key=lambda c: -(c.get("lexical", 0.0) + c.get("language", 0.0) + c.get("association", 0.0)),
                )[:top_k]
                texts = [[index.get(ch, neural.UNK) for ch in c["text"]] for c in cands if c.get("text")]
                if not texts or max(map(len, texts)) > MAX_CANDIDATE_CHARS:
                    continue
                requests.append((tokenize_context(trace.get("context", ""), index, MAX_CONTEXT_TOKENS), texts))
    random.Random(seed).shuffle(requests)
    return requests[:count]


def sample_requests_from_validation(
    val_path: Path, index: dict[str, int], count: int, top_k: int, seed: int
) -> list[tuple[list[int], list[list[int]]]]:
    rng = random.Random(seed)
    lines: list[str] = []
    with val_path.open(encoding="utf-8") as f:
        for raw in f:
            s = raw.strip()
            if len(s) >= 8:
                lines.append(s)
    rng.shuffle(lines)
    han_pool = [t for t in index if len(t) == 1 and is_han(t)]
    requests: list[tuple[list[int], list[list[int]]]] = []
    for line in lines:
        if len(requests) >= count:
            break
        clauses = [c for c in line.split("|") if len(c) >= 4]
        if not clauses:
            continue
        chosen_idx = rng.randrange(len(clauses))
        ctx_str = "，".join(clauses[:chosen_idx])
        target_clause = clauses[chosen_idx]
        if len(target_clause) > 20:
            split = rng.randint(2, len(target_clause) - 4)
            ctx_str = (ctx_str + "，" if ctx_str else "") + target_clause[:split]
            cand_str = target_clause[split : split + rng.randint(2, min(10, len(target_clause) - split))]
        else:
            cand_str = target_clause[: rng.randint(2, min(10, len(target_clause)))]
        if not cand_str:
            continue
        ctx_tokens = tokenize_context(ctx_str, index, MAX_CONTEXT_TOKENS)
        cands = [[index.get(ch, neural.UNK) for ch in cand_str]]
        while len(cands) < top_k:
            mut = list(cands[0])
            pos = rng.randrange(len(mut))
            mut[pos] = index[rng.choice(han_pool)]
            cands.append(mut)
        requests.append((ctx_tokens, cands))
    return requests


def build_closure_probe_requests(index: dict[str, int]) -> list[tuple[str, str, list[str], list[int], list[list[int]]]]:
    out = []
    for pid, ctx, cands in CLOSURE_PROBES:
        ctx_toks = tokenize_context(ctx, index, MAX_CONTEXT_TOKENS)
        cand_toks = [[index.get(ch, neural.UNK) for ch in c] for c in cands]
        out.append((pid, ctx, cands, ctx_toks, cand_toks))
    return out


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True, help="model.pt from train-neural-language-model.py")
    parser.add_argument("--run", type=Path, action="append", default=[], help="Optional traced validation replay")
    parser.add_argument(
        "--validation-corpus",
        type=Path,
        default=None,
        help="Optional validation.sentences.txt for self-contained parity sampling when --run is omitted",
    )
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--samples", type=int, default=200)
    parser.add_argument("--top-k", type=int, default=8)
    parser.add_argument("--keep-fp32", action="store_true", help="Keep primary-neural.fp32.onnx after parity check")
    args = parser.parse_args()

    import onnxruntime as ort
    from onnxruntime.quantization import QuantType, quantize_dynamic

    checkpoint = torch.load(args.model, map_location="cpu", weights_only=False)
    config = checkpoint["config"]
    model = neural.CharacterLanguageModel(
        config["vocabulary"],
        config["width"],
        config["layers"],
        config["heads"],
        config["hidden"],
        config["context"],
        0.0,
    )
    model.load_state_dict(checkpoint["state"])
    model.eval()
    vocabulary = checkpoint["vocabulary"]
    index = {token: position for position, token in enumerate(vocabulary)}
    tree = TreeScorer(model).eval()

    requests: list[tuple[list[int], list[list[int]]]] = []
    if args.run:
        requests = sample_requests_from_runs(args.run, index, args.samples, args.top_k, 20261224)
    elif args.validation_corpus is not None:
        requests = sample_requests_from_validation(args.validation_corpus, index, args.samples, args.top_k, 20261224)

    probe_reqs = build_closure_probe_requests(index)
    for _, _, _, ctx_toks, cand_toks in probe_reqs:
        requests.append((ctx_toks, cand_toks))
    assert requests, "No parity requests available"

    # 1. Prefix-tree + closure pass equals sequential scoring of every candidate.
    worst_tree = 0.0
    worst_closure = 0.0
    names = ["tokens", "positions", "allowed", "edge_parent", "edge_token"]
    with torch.no_grad():
        for context, texts in requests:
            built = build_tree(context, texts, include_closure=True)
            edges = tree(*(torch.from_numpy(built[name]) for name in names))
            for idx_c, text in enumerate(texts):
                seq_pref, seq_eos, seq_sep = sequential_score_with_closure(model, context, text)
                tree_pref = float(edges[built["paths"][idx_c]].sum())
                tree_eos = float(edges[built["eos_edges"][idx_c]])
                tree_sep = float(edges[built["sep_edges"][idx_c]])
                worst_tree = max(worst_tree, abs(tree_pref - seq_pref))
                worst_closure = max(worst_closure, abs(tree_eos - seq_eos), abs(tree_sep - seq_sep))

    args.out.mkdir(parents=True, exist_ok=True)
    fp32, int8 = args.out / "primary-neural.fp32.onnx", args.out / "primary-neural.onnx"
    example = build_tree(requests[0][0], requests[0][1], include_closure=True)
    torch.onnx.export(
        tree,
        tuple(torch.from_numpy(example[name]) for name in names),
        str(fp32),
        input_names=names,
        output_names=["edge_log_prob"],
        opset_version=17,
        dynamo=False,
        dynamic_axes={
            "tokens": {1: "nodes"},
            "positions": {1: "nodes"},
            "allowed": {2: "nodes", 3: "nodes"},
            "edge_parent": {0: "edges"},
            "edge_token": {0: "edges"},
            "edge_log_prob": {0: "edges"},
        },
    )
    quantize_dynamic(str(fp32), str(int8), weight_type=QuantType.QInt8, per_channel=True)

    # 2. ONNX Runtime FP32 / INT8 against the PyTorch tree pass (including closure edges).
    sessions = {
        name: ort.InferenceSession(str(path), providers=["CPUExecutionProvider"])
        for name, path in (("fp32", fp32), ("int8", int8))
    }
    worst = {"fp32": 0.0, "int8": 0.0}
    with torch.no_grad():
        for context, texts in requests:
            built = build_tree(context, texts, include_closure=True)
            reference = tree(*(torch.from_numpy(built[name]) for name in names)).numpy()
            for name, session in sessions.items():
                values = session.run(None, {n: built[n] for n in names})[0]
                worst[name] = max(worst[name], float(np.abs(values - reference).max()))

    # 3. 11 explicit score_with_closure probes on exported INT8 ONNX model.
    int8_sess = sessions["int8"]
    closure_probe_results = []
    for pid, ctx, cands, ctx_toks, cand_toks in probe_reqs:
        built = build_tree(ctx_toks, cand_toks, include_closure=True)
        vals = int8_sess.run(None, {n: built[n] for n in names})[0]
        scored = []
        for idx_c, text in enumerate(cands):
            pref = float(vals[built["paths"][idx_c]].sum())
            eos = float(vals[built["eos_edges"][idx_c]])
            sep = float(vals[built["sep_edges"][idx_c]])
            eos_or_sep = log_add_exp(eos, sep)
            scored.append(
                {
                    "text": text,
                    "prefix": round(pref, 4),
                    "eos": round(eos, 4),
                    "sep": round(sep, 4),
                    "eos_or_sep": round(eos_or_sep, 4),
                    "total_closed": round(pref + eos_or_sep, 4),
                }
            )
        closure_probe_results.append(
            {
                "probe_id": pid,
                "context": ctx,
                "target_beats_rivals_prefix": all(scored[0]["prefix"] > s["prefix"] for s in scored[1:]),
                "target_beats_rivals_closed": all(scored[0]["total_closed"] > s["total_closed"] for s in scored[1:]),
                "candidates": scored,
            }
        )

    fp32_bytes = fp32.stat().st_size
    int8_bytes = int8.stat().st_size
    del sessions
    del int8_sess
    if not args.keep_fp32 and fp32.is_file():
        fp32.unlink()

    vocab_path = args.out / "primary-neural-vocab.json"
    vocab_path.write_text(json.dumps(vocabulary, ensure_ascii=False), encoding="utf-8")
    report = {
        "schema": SCHEMA,
        "source_model": str(args.model.resolve()),
        "source_sha256": digest(args.model),
        "config": config,
        "max_context_tokens": MAX_CONTEXT_TOKENS,
        "special_tokens": neural.SPECIALS,
        "inputs": names,
        "output": "edge_log_prob",
        "quantization": "dynamic INT8, per-channel weights",
        "parity_samples": len(requests),
        "tree_vs_sequential_max_abs": worst_tree,
        "closure_vs_sequential_max_abs": worst_closure,
        "onnx_fp32_vs_torch_max_abs": worst["fp32"],
        "onnx_int8_vs_torch_max_abs": worst["int8"],
        "fp32_bytes": fp32_bytes,
        "fp32_deleted": not args.keep_fp32,
        "int8_bytes": int8_bytes,
        "model_sha256": digest(int8),
        "vocab_sha256": digest(vocab_path),
        "closure_probes": closure_probe_results,
    }
    (args.out / "primary-neural.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(
        json.dumps(
            {
                k: report[k]
                for k in (
                    "parity_samples",
                    "tree_vs_sequential_max_abs",
                    "closure_vs_sequential_max_abs",
                    "onnx_fp32_vs_torch_max_abs",
                    "onnx_int8_vs_torch_max_abs",
                    "fp32_bytes",
                    "fp32_deleted",
                    "int8_bytes",
                )
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    print("\n11 score_with_closure probes (INT8 ONNX):")
    for pr in closure_probe_results:
        top = pr["candidates"][0]
        rivals = ", ".join(f"{c['text']}(pref={c['prefix']},cl={c['total_closed']})" for c in pr["candidates"][1:])
        print(
            f"  [{pr['probe_id']:28s}] pref_win={pr['target_beats_rivals_prefix']} "
            f"cl_win={pr['target_beats_rivals_closed']} | {top['text']}(pref={top['prefix']},eos={top['eos']},sep={top['sep']},cl={top['total_closed']}) vs {rivals}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
