"""Learned correction of the primary decision layer's first (docs/111): features and the model section.

The decision layer keeps choosing its first with the rules and margins of language_decision.rs; the
ranker then scores every judged candidate and replaces that first by its best eligible candidate only
when it leads the first by the model's margin (its word-list margin for homophone word lists).
Features describe each candidate on its own, relative to the decoder first (`candidates[0]`),
relative to the request's best value, and the request itself; a model may also read the conditional
pinyin-to-character scores (P2C_FEATURES, docs/112), the lattice scores (LATTICE_FEATURES, B2) and the
right-to-left pinyin-to-character scores (R2L_FEATURES), in that column order. The runtime
(`ime-host-windows/src/decision_ranker.rs`) computes the same features from the same `Scored` values;
`scripts/check-decision-ranker-parity.py` compares both through the decision trace.

Section (CNIMECL2 version 4, after the pronoun section), little endian:
    u32 version (2 or 3), u32 model count
    per model: u32 mode (0 base, 1 enhanced), u32 kind (0 logit, 1 trees),
               u32 layout, f64 margin, f64 word-list margin
      layout: version 2 the feature count (FEATURES, + P2C_FEATURES, + LATTICE_FEATURES); version 3 the
              feature blocks after FEATURES (BLOCKS: 1 P2C, 2 lattice, 4 right-to-left). A section is
              written as version 2 whenever every model fits it, so older Hosts keep reading it.
      logit: f64 bias, f64 weight per feature
      trees: u32 tree count; per tree u32 node count, then nodes of
             u16 feature (0xFFFF for a leaf), u16 0, u32 left, u32 right, f64 threshold, f64 value
    A split sends x <= threshold left (LightGBM numerical splits without missing values).
"""
from __future__ import annotations

import struct

import numpy as np

SOURCES = ("primary", "recall", "guided", "substitution", "pronoun")
MODE_WEIGHTS = {"base": {"language_weight": 1.25, "association_weight": 1.0, "neural_weight": 0.0, "pronoun_weight": 4.0},
                "enh": {"language_weight": 1.0, "association_weight": 1.0, "neural_weight": 0.75, "pronoun_weight": 4.0}}
FEATURES = [
    "lexical", "language", "association", "neural", "pronoun", "current",
    "d_lexical", "d_language", "d_association", "d_neural", "d_pronoun", "d_current",
    "m_lexical", "m_language", "m_neural", "m_current",
    "r_lexical", "r_language", "r_neural", "r_current",
    "covered", "covered_ratio", "terms", "unknown", "neural_floor",
    *[f"source_{s}" for s in SOURCES],
    "rank_0", "rank_1", "rank_2", "rank_3_5", "rank_6p", "rank_none",
    "has_context", "context_chars", "exact", "syllables", "candidates", "neural_applied",
    "ctx_language", "ctx_neural", "ctx_association", "exact_language", "exact_lexical",
    "shipped_first", "shipped_promoted",
]
P2C_FEATURES = ["p2c", "d_p2c", "m_p2c", "r_p2c", "p2c_floored", "p2c_missing", "ctx_p2c"]
# B2 (docs/112): the lattice score of every candidate of the decoder first's segmentation.
LATTICE_FEATURES = ["lattice", "d_lattice", "m_lattice", "r_lattice"]
# The right-to-left P2C score of the candidates the left-to-right model scored (docs/113).
R2L_FEATURES = ["r2l", "d_r2l", "m_r2l", "r_r2l"]
BLOCKS = (("p2c", 1, P2C_FEATURES), ("lattice", 2, LATTICE_FEATURES), ("r2l", 4, R2L_FEATURES))
# Version-2 feature counts and their blocks.
V2_LAYOUTS = {len(FEATURES): 0, len(FEATURES) + len(P2C_FEATURES): 1,
              len(FEATURES) + len(P2C_FEATURES) + len(LATTICE_FEATURES): 3}


def feature_names(blocks: int) -> list[str]:
    return FEATURES + [name for _, bit, names in BLOCKS if blocks & bit for name in names]


def feature_blocks(names: list[str]) -> int:
    """The blocks of a feature list; it must be FEATURES then whole blocks in column order."""
    blocks = sum(bit for _, bit, block in BLOCKS if block[0] in names)
    if names != feature_names(blocks):
        raise ValueError("features are not FEATURES followed by whole blocks in column order")
    return blocks
LEAF = 0xFFFF


def han(ch: str) -> bool:
    return "㐀" <= ch <= "䶿" or "一" <= ch <= "鿿"


def current_score(c: dict, weights: dict) -> float:
    return (c["lexical"] + weights["language_weight"] * c["language"] + weights["association_weight"] * c["association"]
            + weights["neural_weight"] * c.get("neural", 0.0) + weights["pronoun_weight"] * c.get("pronoun", 0.0))


def p2c_columns(trace: dict, scores=None) -> np.ndarray:
    """P2C_FEATURES of one request: the score (unscored candidates get the lowest score minus 5, or
    0), its difference to the decoder first and to the best, its rank, the floored characters, whether
    it is unscored, and the score after a Han context. Scores come from the trace (`p2c`,
    `p2c_floored`) or from `scores` {text: [log_prob, floored] or None}."""
    cands = trace["candidates"]
    if scores is None:
        values = [None if c.get("p2c") is None else (c["p2c"], c.get("p2c_floored", 0)) for c in cands]
    else:
        values = [scores.get(c["text"]) for c in cands]
    known = [v[0] for v in values if v is not None]
    fill = (min(known) - 5.0) if known else 0.0
    p2c = np.array([float(v[0]) if v is not None else fill for v in values])
    floored = np.array([float(v[1]) if v is not None else 0.0 for v in values])
    missing = np.array([float(v is None) for v in values])
    order = np.argsort(-p2c, kind="stable")
    rank = np.empty(len(p2c))
    rank[order] = np.arange(len(p2c))
    ctx = trace["context"]
    has_context = float(bool(ctx) and han(ctx[-1]))
    return np.stack([p2c, p2c - p2c[0], p2c - p2c.max(), rank, floored, missing, has_context * p2c], axis=1)


def score_columns(values: list) -> np.ndarray:
    """Four columns of an optional score: the score (unscored candidates get the lowest score minus 5,
    or 0), its difference to the decoder first and to the best, and its rank."""
    known = [v for v in values if v is not None]
    fill = (min(known) - 5.0) if known else 0.0
    score = np.array([float(v) if v is not None else fill for v in values])
    order = np.argsort(-score, kind="stable")
    rank = np.empty(len(score))
    rank[order] = np.arange(len(score))
    return np.stack([score, score - score[0], score - score.max(), rank], axis=1)


def lattice_columns(trace: dict) -> np.ndarray:
    """LATTICE_FEATURES of one request (the traced `lattice`)."""
    return score_columns([c.get("lattice") for c in trace["candidates"]])


def r2l_columns(trace: dict) -> np.ndarray:
    """R2L_FEATURES of one request (the traced `p2c_r2l`)."""
    return score_columns([c.get("p2c_r2l") for c in trace["candidates"]])


def request_matrix(trace: dict, weights: dict, shipped_index, p2c: bool = False, lattice: bool = False,
                   r2l: bool = False):
    """Feature rows (candidates x FEATURES, then the P2C, lattice and right-to-left blocks asked for) of
    one traced request."""
    cands = trace["candidates"]
    n = len(cands)
    widest = max((c["covered"] for c in cands), default=0)
    ctx = trace["context"]
    has_context = float(bool(ctx) and han(ctx[-1]))
    neural = np.array([float(c.get("neural", 0.0)) for c in cands])
    cols = {}
    for name in ("lexical", "language", "association", "neural", "pronoun"):
        cols[name] = np.array([float(c.get(name, 0.0)) for c in cands])
    cols["current"] = np.array([current_score(c, weights) for c in cands])
    for name in ("lexical", "language", "association", "neural", "pronoun", "current"):
        cols["d_" + name] = cols[name] - cols[name][0]
    for name in ("lexical", "language", "neural", "current"):
        cols["m_" + name] = cols[name] - cols[name].max()
        order = np.argsort(-cols[name], kind="stable")
        rank = np.empty(n)
        rank[order] = np.arange(n)
        cols["r_" + name] = rank
    cols["covered"] = np.array([float(c["covered"]) for c in cands])
    cols["covered_ratio"] = cols["covered"] / max(1.0, widest)
    cols["terms"] = np.array([float(c.get("terms", 0)) for c in cands])
    cols["unknown"] = np.array([float(c["unknown"]) for c in cands])
    cols["neural_floor"] = (neural == neural.min()).astype(float) if trace.get("neural_applied") else np.zeros(n)
    for s in SOURCES:
        cols["source_" + s] = np.array([float(c["source"] == s) for c in cands])
    ranks = [c.get("primary_rank") for c in cands]
    cols["rank_0"] = np.array([float(r == 0) for r in ranks])
    cols["rank_1"] = np.array([float(r == 1) for r in ranks])
    cols["rank_2"] = np.array([float(r == 2) for r in ranks])
    cols["rank_3_5"] = np.array([float(r is not None and 3 <= r <= 5) for r in ranks])
    cols["rank_6p"] = np.array([float(r is not None and r >= 6) for r in ranks])
    cols["rank_none"] = np.array([float(r is None) for r in ranks])
    request = {"has_context": has_context, "context_chars": float(min(len(ctx), 64)), "exact": float(trace["exact"]),
               "syllables": float(len(trace["raw"])), "candidates": float(n),
               "neural_applied": float(bool(trace.get("neural_applied")))}
    for k, v in request.items():
        cols[k] = np.full(n, v)
    cols["ctx_language"] = has_context * cols["language"]
    cols["ctx_neural"] = has_context * cols["neural"]
    cols["ctx_association"] = has_context * cols["association"]
    cols["exact_language"] = request["exact"] * cols["language"]
    cols["exact_lexical"] = request["exact"] * cols["lexical"]
    cols["shipped_first"] = np.zeros(n)
    if shipped_index is not None:
        cols["shipped_first"][shipped_index] = 1.0
    cols["shipped_promoted"] = np.full(n, float(shipped_index not in (None, 0)))
    rows = np.stack([cols[f] for f in FEATURES], axis=1)
    if p2c:
        rows = np.concatenate([rows, p2c_columns(trace)], axis=1)
    if lattice:
        rows = np.concatenate([rows, lattice_columns(trace)], axis=1)
    if r2l:
        rows = np.concatenate([rows, r2l_columns(trace)], axis=1)
    return rows


def blocks_matrix(trace: dict, weights: dict, shipped_index, blocks: int):
    """request_matrix with the columns of a model reading `blocks`."""
    return request_matrix(trace, weights, shipped_index, p2c=bool(blocks & 1), lattice=bool(blocks & 2),
                          r2l=bool(blocks & 4))


def eligible(trace: dict, p2c: bool = False, rule_first: int = 0) -> np.ndarray:
    """Candidates the ranker may make first: known characters. A homophone word list keeps its own
    rows (source primary); without a Han context only its complete dictionary words (every syllable
    covered by one multi-syllable word, as `exact_challenger`). The decoder first is always
    eligible. Traces before docs/111 carry no syllable count; the widest coverage stands in for it.
    With `p2c` (a model reading the P2C features) and any P2C score in the request, only candidates
    of the rules' first's kind (scored, i.e. the decoder first's segmentation, or not) are eligible:
    the scores do not compare across segmentations."""
    cands = trace["candidates"]
    ok = np.array([not c["unknown"] for c in cands])
    if trace["exact"]:
        ctx = trace["context"]
        after_context = bool(ctx) and han(ctx[-1])
        widest = max(c["covered"] for c in cands)
        total = [c.get("syllables", widest) for c in cands]
        ok &= np.array([c["source"] == "primary" and (after_context or (c["covered"] == n and n >= 2))
                        for c, n in zip(cands, total)])
    ok[0] = True
    if p2c and any(c.get("p2c") is not None for c in cands):
        kind = cands[rule_first].get("p2c") is not None
        ok &= np.array([(c.get("p2c") is not None) == kind for c in cands])
    return ok


def choose(scores: np.ndarray, allowed: np.ndarray, rule_first: int, margin: float) -> int:
    """The rules' first unless the best allowed candidate leads it by the margin."""
    masked = np.where(allowed, scores, -np.inf)
    top = int(np.argmax(masked))
    return top if top != rule_first and scores[top] - scores[rule_first] >= margin else rule_first


def flatten_tree(structure: dict) -> list[tuple]:
    """LightGBM `tree_structure` -> preorder nodes (feature, left, right, threshold, value)."""
    nodes: list[list] = []

    def visit(node) -> int:
        index = len(nodes)
        if "leaf_value" in node:
            nodes.append([LEAF, 0, 0, 0.0, float(node["leaf_value"])])
            return index
        if node.get("decision_type") != "<=" or node.get("missing_type") not in (None, "None"):
            raise ValueError("unsupported LightGBM split")
        nodes.append([int(node["split_feature"]), 0, 0, float(node["threshold"]), 0.0])
        left = visit(node["left_child"])
        right = visit(node["right_child"])
        nodes[index][1], nodes[index][2] = left, right
        return index

    visit(structure)
    return [tuple(n) for n in nodes]


def encode_section(models: list[dict]) -> bytes:
    """models: [{"mode": "base"|"enh", "margin": m, "word_margin": w (default m), "kind": "logit",
                 "weights": [...], "bias": b} or {..., "kind": "lgbm", "trees": LightGBM tree_info}]"""
    blocks = [feature_blocks(model["features"]) for model in models]
    version = 2 if all(b in V2_LAYOUTS.values() for b in blocks) else 3
    parts = [struct.pack("<II", version, len(models))]
    for model, block in zip(models, blocks):
        width = len(model["features"])
        layout = width if version == 2 else block
        mode = {"base": 0, "enh": 1}[model["mode"]]
        margins = (float(model["margin"]), float(model.get("word_margin", model["margin"])))
        if model["kind"] == "logit":
            parts.append(struct.pack("<IIIdd", mode, 0, layout, *margins))
            parts.append(struct.pack("<d", float(model["bias"])))
            parts.append(struct.pack(f"<{width}d", *map(float, model["weights"])))
        else:
            trees = [flatten_tree(t["tree_structure"]) for t in model["trees"]]
            parts.append(struct.pack("<IIIddI", mode, 1, layout, *margins, len(trees)))
            for nodes in trees:
                parts.append(struct.pack("<I", len(nodes)))
                for feature, left, right, threshold, value in nodes:
                    parts.append(struct.pack("<HHIIdd", feature, 0, left, right, threshold, value))
    return b"".join(parts)


class RankerSection:
    """Reader and reference evaluator of an encoded section."""

    def __init__(self, data: bytes, offset: int = 0):
        version, count = struct.unpack_from("<II", data, offset)
        offset += 8
        if version not in (2, 3) or not 1 <= count <= 2:
            raise ValueError("unsupported ranker section")
        self.models = {}
        for _ in range(count):
            mode, kind, layout, margin, word_margin = struct.unpack_from("<IIIdd", data, offset)
            offset += 28
            if version == 2:
                if layout not in V2_LAYOUTS:
                    raise ValueError("unsupported ranker feature count")
                blocks = V2_LAYOUTS[layout]
            elif layout & ~7:
                raise ValueError("unsupported ranker feature blocks")
            else:
                blocks = layout
            features = len(feature_names(blocks))
            if kind == 0:
                (bias,) = struct.unpack_from("<d", data, offset)
                offset += 8
                weights = np.array(struct.unpack_from(f"<{features}d", data, offset))
                offset += 8 * features
                model = {"kind": "logit", "features": features, "blocks": blocks, "margin": margin,
                         "word_margin": word_margin, "bias": bias, "weights": weights}
            elif kind == 1:
                (tree_count,) = struct.unpack_from("<I", data, offset)
                offset += 4
                trees = []
                for _ in range(tree_count):
                    (nodes,) = struct.unpack_from("<I", data, offset)
                    offset += 4
                    tree = [struct.unpack_from("<HHIIdd", data, offset + 28 * i) for i in range(nodes)]
                    offset += 28 * nodes
                    trees.append(tree)
                model = {"kind": "trees", "features": features, "blocks": blocks, "margin": margin,
                         "word_margin": word_margin, "trees": trees}
            else:
                raise ValueError("unknown ranker kind")
            self.models[{0: "base", 1: "enh"}[mode]] = model
        self.end = offset

    @staticmethod
    def score(model: dict, rows: np.ndarray) -> np.ndarray:
        if model["kind"] == "logit":
            return rows @ model["weights"] + model["bias"]
        total = np.zeros(len(rows))
        for r, row in enumerate(rows):
            value = 0.0
            for tree in model["trees"]:
                node = tree[0]
                while node[0] != LEAF:
                    node = tree[node[2]] if row[node[0]] <= node[4] else tree[node[3]]
                value += node[5]
            total[r] = value
        return total
