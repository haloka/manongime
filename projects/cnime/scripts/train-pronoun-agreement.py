"""Train the pronoun agreement model (他/她/它) and write its CNIMECL2 section.

Training text: the frozen general-corpus train bucket (Simplified copy, buckets from the source,
held-out duplicates after conversion removed), the prepared lyrics train songs (previous line as
context) and Wikipedia train articles (paragraphs.t2s.txt from u/pronoun-20261008/dump-wiki.py).
Evaluation targets are excluded like the primary 4-gram: --exclude rows (reported/frozen) remove
sentences containing targets of 4+ characters and the context tail plus shorter targets;
--exclude-sampled rows (held-out samples) only treat 7+ character targets as spans. A Wikipedia
sentence whose Han text equals a general held-out sentence is removed as well.

Every pronoun occurrence is one example (features from pronoun_agreement.features); features seen
fewer than --min-count times are dropped. The model is an L2-regularized multinomial logistic
regression; each --alpha is fitted with L-BFGS and scored on the held-out validation examples
(general validation bucket, lyrics validation songs, Wikipedia validation articles). The best
alpha by mean per-source log loss is exported: weights centered per feature, pruned, quantized.
"""
from __future__ import annotations

import argparse
from array import array
from collections import Counter
import hashlib
import json
import math
from pathlib import Path
import re
import sys
import time

import numpy as np
import scipy.optimize
import scipy.sparse

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))
from cnime_train.primary_language import HAN, SubstringFilter, exclusion_key, read_json_rows
from cnime_train.pronoun_agreement import (PRONOUNS, WEIGHT_SCALE, encode_section, feature_hash, features,
                                           is_pronoun, PronounModel)
from cnime_train.script_normalization import convert_texts, lockstep, text_identity

SOURCES = ("general", "lyrics", "wiki")
SENTENCE = re.compile(r"[^。！？；!?;]*[。！？；!?;]?")


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def bucket_split(text: str) -> str:
    value = hashlib.sha256(("cnime-language-20260915-v1|" + text).encode()).digest()
    bucket = int.from_bytes(value[:8], "big") % 100
    return "train" if bucket < 80 else "validation" if bucket < 90 else "test"


class Examples:
    """Compact example store: feature ids per example, labels and sources. Training examples grow
    the vocabulary; held-out examples keep their feature names until the vocabulary is complete."""

    def __init__(self, vocabulary: dict, grow: bool):
        self.vocabulary, self.grow = vocabulary, grow
        self.ids, self.offsets, self.labels, self.sources = array("i"), array("q", [0]), array("b"), array("b")
        self.names = []

    def add(self, label: int, source: int, names):
        if self.grow:
            for name in names:
                index = self.vocabulary.get(name)
                if index is None:
                    index = self.vocabulary[name] = len(self.vocabulary)
                self.ids.append(index)
            self.offsets.append(len(self.ids))
        else:
            self.names.append(names)
        self.labels.append(label)
        self.sources.append(source)

    def resolve(self):
        """Map held-out feature names once the training vocabulary is complete."""
        for names in self.names:
            self.ids.extend(index for index in map(self.vocabulary.get, names) if index is not None)
            self.offsets.append(len(self.ids))
        self.names = []

    def __len__(self):
        return len(self.labels)


def emit(store: Examples, source: int, text: str, prefix: str = ""):
    for index in range(len(text)):
        if is_pronoun(text, index) and not (index == 0 and prefix and prefix[-1] in "其吉"):
            store.add(PRONOUNS.index(text[index]), source, features(prefix + text[:index], text[index + 1:]))


def load_exclusions(args):
    spans, sentences, files = set(), set(), []
    for paths, short_target in ((args.exclude, 4), (args.exclude_sampled, 7)):
        for path in sorted(set(path.resolve() for path in paths)):
            rows = read_json_rows(path)
            keys = {exclusion_key(row, short_target, 4) for row in rows}
            keys.discard(None)
            spans.update(text for kind, text in keys if kind == "span")
            sentences.update(text for kind, text in keys if kind == "sentence")
            files.append({"path": str(path), "sha256": digest(path), "rows": len(rows), "keys": len(keys)})
    spans |= set(convert_texts(sorted(spans)))
    sentences |= set(convert_texts(sorted(sentences)))
    return SubstringFilter(spans), sentences, files


def collect(args, spans, excluded_sentences, train: Examples, heldout: Examples, audit: Counter):
    excluded = lambda text: spans.search(text) is not None or "".join(HAN.findall(text)) in excluded_sentences
    # General corpus: buckets from the source text, as every other trainer.
    heldout_identities, heldout_han = set(), set()
    for raw, converted in lockstep(args.general_corpus, args.general_converted):
        if bucket_split("".join(raw.decode("utf-8").split())) != "train":
            text = "".join(converted.split())
            heldout_identities.add(text_identity(text))
            heldout_han.add("".join(HAN.findall(text)))
    for raw, converted in lockstep(args.general_corpus, args.general_converted):
        split = bucket_split("".join(raw.decode("utf-8").split()))
        text = "".join(converted.split())
        if not any(character in PRONOUNS for character in text):
            continue
        if split == "validation":
            emit(heldout, 0, text)
            continue
        if split != "train":
            continue
        if text_identity(text) in heldout_identities:
            audit["general:heldout_duplicate_after_conversion"] += 1
            continue
        if excluded(text):
            audit["general:excluded_evaluation"] += 1
            continue
        audit["general:training_sentences"] += 1
        emit(train, 0, text)
    print(f"general train={len(train)} heldout={len(heldout)}", flush=True)
    for name, store in (("train", train), ("validation", heldout)):
        previous = ""
        with (args.lyrics_dir / f"{name}.lines.txt").open(encoding="utf-8") as stream:
            for line in stream:
                text = "，".join(line.split())
                prefix = previous + "，" if previous else ""
                previous = text
                if not any(character in PRONOUNS for character in text):
                    continue
                if name == "train":
                    if excluded("".join(line.split())):
                        audit["lyrics:excluded_evaluation"] += 1
                        continue
                    audit["lyrics:training_lines"] += 1
                emit(store, 1, text, prefix)
    print(f"lyrics train={len(train)} heldout={len(heldout)}", flush=True)
    with args.wiki.open(encoding="utf-8") as stream:
        for line in stream:
            label, _, paragraph = line.rstrip("\n").split("\t", 2)
            if label == "validation":
                emit(heldout, 2, paragraph)
                continue
            if label != "train":
                continue
            kept = []
            for sentence in SENTENCE.findall(paragraph):
                if not sentence:
                    continue
                if any(character in PRONOUNS for character in sentence):
                    if excluded(sentence):
                        audit["wiki:excluded_evaluation_sentence"] += 1
                        continue
                    if "".join(HAN.findall(sentence)) in heldout_han:
                        audit["wiki:general_heldout_sentence"] += 1
                        continue
                kept.append(sentence)
            audit["wiki:training_paragraphs"] += 1
            emit(train, 2, "".join(kept))
    print(f"wiki train={len(train)} heldout={len(heldout)}", flush=True)


def matrix(store: Examples, keep: np.ndarray, columns: int):
    ids = np.frombuffer(store.ids, dtype=np.int32)
    offsets = np.frombuffer(store.offsets, dtype=np.int64)
    mapped = keep[ids]
    valid = mapped >= 0
    rows = np.repeat(np.arange(len(store), dtype=np.int32), np.diff(offsets))[valid]
    mapped = mapped[valid]
    counts = np.bincount(rows, minlength=len(store))
    offsets = np.concatenate([[0], np.cumsum(counts)]).astype(np.int64)
    data = np.ones(len(mapped), dtype=np.float64)
    return scipy.sparse.csr_matrix((data, mapped, offsets), shape=(len(store), columns))


def fit(X, y, weights, alpha, maxiter):
    n, d = X.shape
    classes = len(PRONOUNS)
    Y = np.zeros((n, classes))
    Y[np.arange(n), y] = 1.0
    total = weights.sum()
    XT = X.T.tocsr()

    def objective(theta):
        W = theta[:d * classes].reshape(d, classes)
        b = theta[d * classes:]
        Z = X @ W + b
        Z -= Z.max(axis=1, keepdims=True)
        log_norm = np.log(np.exp(Z).sum(axis=1, keepdims=True))
        log_p = Z - log_norm
        loss = -(weights * (log_p * Y).sum(axis=1)).sum() / total + 0.5 * alpha * (W * W).sum()
        R = (np.exp(log_p) - Y) * (weights[:, None] / total)
        grad_W = XT @ R + alpha * W
        grad_b = R.sum(axis=0)
        return loss, np.concatenate([grad_W.ravel(), grad_b])

    theta = np.zeros(d * classes + classes)
    prior = np.bincount(y, weights=weights, minlength=classes) / total
    theta[d * classes:] = np.log(np.maximum(prior, 1e-9))
    result = scipy.optimize.minimize(objective, theta, jac=True, method="L-BFGS-B",
                                     options={"maxiter": maxiter, "maxcor": 20})
    W = result.x[:d * classes].reshape(d, classes)
    b = result.x[d * classes:]
    return W, b, {"iterations": int(result.nit), "loss": float(result.fun), "message": str(result.message)}


def evaluate(X, y, sources, W, b):
    Z = X @ W + b
    Z -= Z.max(axis=1, keepdims=True)
    log_p = Z - np.log(np.exp(Z).sum(axis=1, keepdims=True))
    prior = b - b.max()
    prior = prior - math.log(np.exp(prior).sum())
    report = {}
    for source, name in enumerate(SOURCES):
        mask = sources == source
        if not mask.any():
            continue
        rows = log_p[mask]
        labels = y[mask]
        predicted = rows.argmax(axis=1)
        report[name] = {
            "examples": int(mask.sum()),
            "log_loss": float(-rows[np.arange(len(labels)), labels].mean()),
            "prior_log_loss": float(-prior[labels].mean()),
            "accuracy": float((predicted == labels).mean()),
            "recall": {PRONOUNS[k]: float((predicted[labels == k] == k).mean()) if (labels == k).any() else None
                       for k in range(len(PRONOUNS))},
        }
    report["mean_log_loss"] = float(np.mean([value["log_loss"] for value in report.values()]))
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--general-corpus", type=Path, required=True)
    parser.add_argument("--general-converted", type=Path, required=True)
    parser.add_argument("--lyrics-dir", type=Path, required=True)
    parser.add_argument("--wiki", type=Path, required=True)
    parser.add_argument("--exclude", type=Path, action="append", default=[])
    parser.add_argument("--exclude-sampled", type=Path, action="append", default=[])
    parser.add_argument("--min-count", type=int, default=5)
    parser.add_argument("--alpha", type=float, action="append", required=True)
    parser.add_argument("--source-weight", type=float, nargs=3, default=[1.0, 1.0, 1.0],
                        metavar=("GENERAL", "LYRICS", "WIKI"))
    parser.add_argument("--maxiter", type=int, default=400)
    parser.add_argument("--prune", type=float, default=0.02, help="drop features whose centered weights stay below")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    spans, sentences, excluded_files = load_exclusions(args)
    print(f"exclusion spans={len(spans)} sentences={len(sentences)}", flush=True)
    vocabulary = {}
    train, heldout, audit = Examples(vocabulary, True), Examples(vocabulary, False), Counter()
    collect(args, spans, sentences, train, heldout, audit)
    heldout.resolve()
    counts = np.bincount(np.frombuffer(train.ids, dtype=np.int32), minlength=len(vocabulary))
    keep = np.full(len(vocabulary), -1, dtype=np.int32)
    kept = np.flatnonzero(counts >= args.min_count)
    keep[kept] = np.arange(len(kept))
    names = [None] * len(kept)
    for name, index in vocabulary.items():
        if keep[index] >= 0:
            names[keep[index]] = name
    vocabulary.clear()
    X = matrix(train, keep, len(kept))
    H = matrix(heldout, keep, len(kept))
    y = np.frombuffer(train.labels, dtype=np.int8).astype(np.int64)
    hy = np.frombuffer(heldout.labels, dtype=np.int8).astype(np.int64)
    sources = np.frombuffer(train.sources, dtype=np.int8)
    hsources = np.frombuffer(heldout.sources, dtype=np.int8)
    weights = np.asarray(args.source_weight)[sources]
    print(json.dumps({"train_examples": len(train), "heldout_examples": len(heldout), "features": len(kept),
                      "nonzeros": int(X.nnz), "seconds": round(time.monotonic() - started)}), flush=True)
    del train, heldout
    fits = []
    for alpha in args.alpha:
        W, b, info = fit(X, y, weights, alpha, args.maxiter)
        report = evaluate(H, hy, hsources, W, b)
        fits.append({"alpha": alpha, **info, "heldout": report})
        print(json.dumps({"alpha": alpha, **info, "mean_log_loss": report["mean_log_loss"],
                          "seconds": round(time.monotonic() - started)}), flush=True)
        if report["mean_log_loss"] <= min(f["heldout"]["mean_log_loss"] for f in fits):
            best = (alpha, W, b)
    alpha, W, b = best
    centered = W - W.mean(axis=1, keepdims=True)
    strong = np.abs(centered).max(axis=1) >= args.prune
    quantized = np.clip(np.round(centered * WEIGHT_SCALE), -32767, 32767).astype(np.int64)
    table = {}
    for index in np.flatnonzero(strong):
        key = feature_hash(names[index])
        if key in table:
            raise ValueError("pronoun feature hash collision")
        table[key] = tuple(int(v) for v in quantized[index])
    section = encode_section(b, table)
    (args.out / "pronoun-agreement.section").write_bytes(section)
    model = PronounModel(section)
    # The exported (pruned, quantized) table on the same held-out examples.
    exported = np.zeros_like(W)
    exported[strong] = quantized[strong] / WEIGHT_SCALE
    exported_report = evaluate(H, hy, hsources, exported, b)
    inspection = sorted(((names[i], *(round(float(v), 3) for v in centered[i]), int(counts[kept[i]]))
                         for i in np.flatnonzero(strong)), key=lambda row: -max(abs(row[1]), abs(row[2]), abs(row[3])))
    (args.out / "features.tsv").write_text("feature\t他\t她\t它\tcount\n" + "".join(
        "\t".join(map(str, row)) + "\n" for row in inspection), encoding="utf-8")
    report = {
        "schema": "cnime-pronoun-agreement-training-v1",
        "sources": {"general": {"path": str(args.general_corpus.resolve()), "sha256": digest(args.general_corpus),
                                "converted": str(args.general_converted.resolve()),
                                "converted_sha256": digest(args.general_converted), "split": "bucket < 80"},
                    "lyrics": {"path": str((args.lyrics_dir / "train.lines.txt").resolve()),
                               "sha256": digest(args.lyrics_dir / "train.lines.txt")},
                    "wiki": {"path": str(args.wiki.resolve()), "sha256": digest(args.wiki),
                             "split": "article sha256('cnime-pronoun-20261008|wiki|' + id) % 100 < 90"}},
        "excluded_files": excluded_files, "audit": dict(sorted(audit.items())),
        "min_count": args.min_count, "source_weight": args.source_weight, "features_trained": len(kept),
        "fits": fits, "selected_alpha": alpha, "prune": args.prune, "exported_features": len(table),
        "exported_heldout": exported_report, "bias": [float(v) for v in b],
        "section_bytes": len(section), "section_sha256": hashlib.sha256(section).hexdigest(),
        "model_end": model.end, "seconds": round(time.monotonic() - started),
    }
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"selected_alpha": alpha, "exported_features": len(table), "section_bytes": len(section),
                      "exported_mean_log_loss": exported_report["mean_log_loss"]}), flush=True)


if __name__ == "__main__":
    main()
