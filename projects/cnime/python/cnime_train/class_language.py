"""POS-sequence evidence learned across words; tokenizer data carries no user-specific rules."""
from __future__ import annotations
import json
import hashlib
import math
from pathlib import Path
import numpy as np
from .character_language import HAN, BITS, BOS, exact_lookup


class ClassLanguageModel:
    def __init__(self, root):
        root = Path(root)
        self.tags = json.loads((root / "tags.json").read_text(encoding="utf-8"))
        self.unknown = self.tags.index("x")
        self.unigram = np.load(root / "unigram.npy")
        self.orders = [tuple(np.load(root / f"order-{order}-{field}.npy") for field in ("keys", "observed", "contexts", "backoff")) for order in range(2, 5)]
        self.words, self.prefixes = {}, set()
        report = json.loads((root / "training-report.json").read_text(encoding="utf-8"))
        self.training_identity = hashlib.sha256((root / "training-report.json").read_bytes()).hexdigest()
        total = math.log(report["tokenizer_total_frequency"])
        with (root / "tokenizer.tsv").open(encoding="utf-8") as source:
            for line in source:
                word, frequency, tag = line.strip().split("\t")
                self.words[word] = (math.log(int(frequency)) - total, int(tag))
                self.prefixes.update(word[:length] for length in range(1, len(word) + 1))
        self.default_score = -total
        self.cache = {}

    def segment(self, text):
        if text in self.cache:
            return self.cache[text]
        route = [(0.0, len(text), self.unknown)] * (len(text) + 1)
        for start in range(len(text) - 1, -1, -1):
            edges = []
            for end in range(start + 1, len(text) + 1):
                word = text[start:end]
                if word not in self.prefixes:
                    break
                if word in self.words:
                    frequency, tag = self.words[word]
                    edges.append((frequency + route[end][0], end, tag))
            route[start] = max(edges) if edges else (self.default_score + route[start + 1][0], start + 1, self.unknown)
        offset, words, tags = 0, [], []
        while offset < len(text):
            _, end, tag = route[offset]
            words.append(text[offset:end])
            tags.append(tag)
            offset = end
        if len(self.cache) >= 8192:
            self.cache.clear()
        self.cache[text] = (words, tags)
        return words, tags

    def tokenize(self, text):
        return self.segment(text)[1]

    def score_batch(self, texts, context=""):
        spans = HAN.findall(context)
        tail = spans[-1][-64:] if spans and context.endswith(spans[-1]) else ""
        previous = self.tokenize(tail)[-3:]
        initial = [BOS] * (3 - len(previous)) + previous
        keys, targets, owners, lengths = [], [], [], []
        for owner, text in enumerate(texts):
            tags = self.tokenize(text)
            lengths.append(len(tags))
            history = initial.copy()
            for tag in tags:
                history.append(tag)
                key = 0
                for value in history[-4:]:
                    key = (key << BITS) | value
                keys.append(key)
                targets.append(tag)
                owners.append(owner)
        keys = np.array(keys, dtype=np.uint64)
        probabilities = self.unigram[np.array(targets, dtype=int)].astype(np.float64)
        unigram_scores = np.log(np.maximum(probabilities, 1e-30))
        for order, (events, observed, contexts, backoff) in enumerate(self.orders, 2):
            query = keys & np.uint64((1 << (BITS * order)) - 1)
            probabilities = exact_lookup(events, observed, query, 0) + exact_lookup(contexts, backoff, query >> np.uint64(BITS), 1) * probabilities
        scores = np.bincount(owners, weights=np.log(np.maximum(probabilities, 1e-30)), minlength=len(texts))
        prior = np.bincount(owners, weights=unigram_scores, minlength=len(texts))
        return {"sum": scores, "mean": scores / np.maximum(1, lengths), "association": scores - prior}
