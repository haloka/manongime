"""Compact smoothed character language probabilities, independent of pinyin edit costs."""
from __future__ import annotations

import json
from pathlib import Path
import re

import numpy as np

HAN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")
BITS = 12
MASK = (1 << BITS) - 1
UNK, BOS, EOS = 0, 1, 2


def exact_lookup(keys, values, queries, default):
    result = np.full(len(queries), default, dtype=np.float64)
    if not len(keys):
        return result
    positions = np.searchsorted(keys, queries)
    valid = positions < len(keys)
    match = np.zeros(len(queries), dtype=bool)
    match[valid] = keys[positions[valid]] == queries[valid]
    result[match] = values[positions[match]]
    return result


class CharacterLanguageModel:
    def __init__(self, root):
        root = Path(root)
        self.vocab = json.loads((root / "vocab.json").read_text(encoding="utf-8"))
        self.ids = {char: index for index, char in enumerate(self.vocab)}
        self.unigram = np.load(root / "unigram.npy", mmap_mode="r")
        self.orders = [tuple(np.load(root / f"order-{order}-{field}.npy", mmap_mode="r")
                             for field in ("keys", "observed", "contexts", "backoff"))
                       for order in range(2, 6)]

    def close(self):
        for values in [self.unigram, *(values for order in self.orders for values in order)]:
            mapping = getattr(values, "_mmap", None)
            if mapping is not None and not mapping.closed:
                mapping.close()
        self.orders = []

    def score_batch(self, texts, context="", boundary=True):
        # A composition may end mid-sentence. Its end is never trained/scored as an EOS assertion.
        # Preserve the nearest punctuation boundary in the external context.
        spans = HAN.findall(context)
        tail = spans[-1][-4:] if spans and context.endswith(spans[-1]) else ""
        initial = ([BOS] * (4 - len(tail)) if boundary else []) + [self.ids.get(char, UNK) for char in tail]
        owners, full_keys, targets, depths = [], [], [], []
        unknown = []
        for owner, text in enumerate(texts):
            values = [self.ids.get(char, UNK) for char in text]
            unknown.append(UNK in values or not text)
            history = initial.copy()
            for token in values:
                key = 0
                for value in [*history[-4:], token]:
                    key = (key << BITS) | value
                full_keys.append(key)
                depths.append(len(history))
                targets.append(token)
                owners.append(owner)
                history.append(token)
        if not full_keys:
            return [(float("-inf"), True) for _ in texts]
        full_keys = np.asarray(full_keys, dtype=np.uint64)
        depths = np.asarray(depths)
        probabilities = np.asarray(self.unigram[np.asarray(targets)], dtype=np.float64)
        for order, (keys, observed, contexts, backoff) in enumerate(self.orders, 2):
            query = full_keys & np.uint64((1 << (BITS * order)) - 1)
            prefix = query >> np.uint64(BITS)
            updated = exact_lookup(keys, observed, query, 0.0) + exact_lookup(contexts, backoff, prefix, 1.0) * probabilities
            probabilities = np.where(depths >= order - 1, updated, probabilities)
        scores = np.bincount(owners, weights=np.log(np.maximum(probabilities, 1e-30)), minlength=len(texts))
        return [(float(value), bad) for value, bad in zip(scores, unknown)]


def build_order(keys, counts, threshold, bits=BITS):
    """Prune observed events while transferring their mass to the lower-order distribution."""
    keys = np.asarray(keys, dtype=np.uint64)
    counts = np.asarray(counts, dtype=np.uint64)
    if not len(keys):
        return keys, np.zeros(0, np.float32), keys, np.zeros(0, np.float32)
    contexts, starts, types = np.unique(keys >> np.uint64(bits), return_index=True, return_counts=True)
    totals = np.add.reduceat(counts, starts)
    denominator = totals + types
    kept = counts >= threshold
    indices = np.cumsum(np.r_[True, (keys[1:] >> np.uint64(bits)) != (keys[:-1] >> np.uint64(bits))]) - 1
    observed = counts[kept] / denominator[indices[kept]]
    retained_mass = np.bincount(indices[kept], weights=observed, minlength=len(contexts))
    active = retained_mass > 0
    return keys[kept], observed.astype(np.float32), contexts[active], (1.0 - retained_mass[active]).astype(np.float32)
