"""Train the whole-candidate pinyin-to-character verifier (cnime_train.p2c.PinyinToCharacterVerifier, docs/113).

Spans are drawn from a prepare-p2c-corpus.py stream exactly as train-p2c-model.py draws them (context of the
same sentence before the span). A share of the spans stays clean; in the others each character that has a
reading is replaced, with `--replace-rate`, by another character read the same way, drawn in proportion to
how often the training stream has that character with that syllable (at least twice) to the power
`--frequency-power`, so the frequent wrong choices an input method offers (和 for 核, 经历 for 经理) are
the common corruptions. The model sees the context, the
syllables and the (possibly corrupted) characters and is trained with binary cross-entropy on whether
each character was replaced. Validation uses the same validation spans with a fixed corruption; the
checkpoint with the lowest validation loss is kept.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import sys
import time

import numpy as np
import torch
import torch.nn.functional as F

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.p2c import CLS, build  # noqa: E402

spec = importlib.util.spec_from_file_location("p2c_training", Path(__file__).with_name("train-p2c-model.py"))
p2c_training = importlib.util.module_from_spec(spec)
spec.loader.exec_module(p2c_training)


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def reading_counts(stream, syllables: int, characters: int) -> np.ndarray:
    """[syllables, characters] counts of each character with each syllable in a stream."""
    counts = np.zeros(syllables * characters, dtype=np.int64)
    for start in range(0, stream.chars.size, 50_000_000):
        c = stream.chars[start:start + 50_000_000].astype(np.int64)
        s = stream.syllables[start:start + 50_000_000].astype(np.int64)
        counts += np.bincount(s * characters + c, minlength=counts.size)
    return counts.reshape(syllables, characters)


class Corruptor:
    """Replacement by characters read the same way, weighted by their count with that reading."""

    def __init__(self, mask: np.ndarray, counts: np.ndarray, power: float):
        self.tables = {}
        for syllable in range(mask.shape[0]):
            members = np.nonzero(mask[syllable] & (counts[syllable] >= 2))[0]
            members = members[members > CLS]
            if members.size < 2:
                continue
            weights = counts[syllable, members].astype(np.float64) ** power
            self.tables[syllable] = (members, np.cumsum(weights / weights.sum()))

    def replace(self, rng: np.random.Generator, syllable: int, original: int) -> int | None:
        table = self.tables.get(syllable)
        if table is None:
            return None
        members, cumulative = table
        for _ in range(8):
            choice = int(members[min(np.searchsorted(cumulative, rng.random()), members.size - 1)])
            if choice != original:
                return choice
        return None


class VerifierStream(p2c_training.Stream):
    """Spans as train-p2c-model.py draws them, plus each position's own character."""

    def assemble(self, starts, lengths, context_lengths):
        context, syllables, span_valid, targets, previous = super().assemble(starts, lengths, context_lengths)
        offsets = np.arange(p2c_training.MAX_SPAN)[None]
        positions = np.where(span_valid, starts[:, None] + offsets, 0)
        characters = np.where(span_valid, self.chars[positions], 0).astype(np.int64)
        return context, syllables, span_valid, targets, characters


def corrupt(batch, corruptor: Corruptor, rng: np.random.Generator, replace_rate: float, clean_rate: float):
    """(context, syllables, characters, span_valid, labels, weight): characters with readings replaced at
    `replace_rate` in the rows that are not kept clean; the loss weighs the positions with a reading."""
    context, syllables, span_valid, targets, original = batch
    characters = original.copy()
    replaceable = targets > CLS
    labels = np.zeros(targets.shape, dtype=np.float32)
    clean = rng.random(targets.shape[0]) < clean_rate
    draws = rng.random(targets.shape) < replace_rate
    for row, column in zip(*np.nonzero(replaceable & draws & ~clean[:, None])):
        choice = corruptor.replace(rng, int(syllables[row, column]), int(original[row, column]))
        if choice is not None:
            characters[row, column] = choice
            labels[row, column] = 1.0
    weight = (span_valid & (targets >= 0)).astype(np.float32)
    return context, syllables, characters, span_valid, labels, weight


def tensors(parts, device):
    return [torch.from_numpy(np.ascontiguousarray(part)).to(device, non_blocking=True) for part in parts]


@torch.no_grad()
def evaluate(model, batches, device) -> dict:
    model.eval()
    loss = positions = replaced = caught = flagged = correct_flags = 0.0
    for parts in batches:
        context, syllables, characters, span_valid, labels, weight = tensors(parts, device)
        logits = model(context, syllables, characters, span_valid)
        loss += (F.binary_cross_entropy_with_logits(logits, labels, reduction="none") * weight).sum().item()
        positions += weight.sum().item()
        flags = (logits > 0).float() * weight
        replaced += (labels * weight).sum().item()
        caught += (flags * labels).sum().item()
        flagged += flags.sum().item()
        correct_flags += ((flags == labels).float() * weight).sum().item()
    model.train()
    return {"loss": loss / positions, "accuracy": correct_flags / positions,
            "recall": caught / max(replaced, 1.0), "precision": caught / max(flagged, 1.0)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--width", type=int, default=384)
    parser.add_argument("--layers", type=int, default=6)
    parser.add_argument("--heads", type=int, default=6)
    parser.add_argument("--hidden", type=int, default=1536)
    parser.add_argument("--dropout", type=float, default=0.1)
    parser.add_argument("--batch", type=int, default=256)
    parser.add_argument("--steps", type=int, default=56000)
    parser.add_argument("--learning-rate", type=float, default=8e-4)
    parser.add_argument("--warmup", type=int, default=2000)
    parser.add_argument("--evaluate-every", type=int, default=2000)
    parser.add_argument("--validation-spans", type=int, default=20480)
    parser.add_argument("--replace-rate", type=float, default=0.12)
    parser.add_argument("--clean-rate", type=float, default=0.3)
    parser.add_argument("--frequency-power", type=float, default=1.0)
    parser.add_argument("--seed", type=int, default=20261009)
    parser.add_argument("--sample-seed", type=int, default=20261016)
    args = parser.parse_args()
    torch.manual_seed(args.seed)
    rng = np.random.default_rng(args.sample_seed)
    device = torch.device("cuda")
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    vocabulary = json.loads((args.corpus / "vocabulary.json").read_text(encoding="utf-8"))
    mask = p2c_training.homophone_mask(vocabulary)
    train = VerifierStream(args.corpus, "train", mask)
    validation = VerifierStream(args.corpus, "validation", mask)
    counts = reading_counts(train, len(vocabulary["syllables"]), len(vocabulary["characters"]))
    corruptor = Corruptor(mask, counts, args.frequency_power)
    fixed = np.random.default_rng(args.seed + 2)
    validation_batches = [corrupt(batch, corruptor, fixed, args.replace_rate, args.clean_rate)
                          for batch in validation.fixed(args.validation_spans, args.seed + 1)]
    config = {"architecture": "verifier", "characters": len(vocabulary["characters"]),
              "syllables": len(vocabulary["syllables"]), "width": args.width, "layers": args.layers,
              "heads": args.heads, "hidden": args.hidden, "dropout": args.dropout,
              "max_context": p2c_training.MAX_CONTEXT, "max_span": p2c_training.MAX_SPAN,
              "replace_rate": args.replace_rate, "clean_rate": args.clean_rate,
              "frequency_power": args.frequency_power}
    model = build(config, mask).to(device)
    parameters = sum(p.numel() for p in model.parameters())
    decay = [p for p in model.parameters() if p.dim() >= 2]
    plain = [p for p in model.parameters() if p.dim() < 2]
    optimizer = torch.optim.AdamW([{"params": decay, "weight_decay": 0.1}, {"params": plain, "weight_decay": 0.0}],
                                  lr=args.learning_rate, betas=(0.9, 0.95))
    best, history, last = float("inf"), [], time.monotonic()
    for step in range(1, args.steps + 1):
        scale = min(1.0, step / args.warmup) * (0.1 + 0.9 * 0.5 * (1 + math.cos(math.pi * min(1.0, step / args.steps))))
        for group in optimizer.param_groups:
            group["lr"] = args.learning_rate * scale
        parts = corrupt(train.batch(rng, args.batch), corruptor, rng, args.replace_rate, args.clean_rate)
        context, syllables, characters, span_valid, labels, weight = tensors(parts, device)
        logits = model(context, syllables, characters, span_valid)
        loss = (F.binary_cross_entropy_with_logits(logits, labels, reduction="none") * weight).sum() / weight.sum()
        optimizer.zero_grad(set_to_none=True)
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        optimizer.step()
        if step % args.evaluate_every == 0 or step == args.steps:
            metrics = evaluate(model, validation_batches, device)
            now = time.monotonic()
            row = {"step": step, "train_loss": round(loss.item(), 4), **{k: round(v, 4) for k, v in metrics.items()},
                   "spans_per_second": round(args.evaluate_every * args.batch / (now - last)),
                   "seconds": round(now - started)}
            last = now
            history.append(row)
            print(json.dumps(row), flush=True)
            if metrics["loss"] < best:
                best = metrics["loss"]
                torch.save({"config": config, "vocabulary": vocabulary["characters"],
                            "syllables": vocabulary["syllables"], "state": model.state_dict(), "step": step,
                            "validation": metrics}, args.out / "model.pt")
    report = {"schema": "cnime-p2c-verifier-training-v1", "config": config, "parameters": parameters,
              "training": {k: getattr(args, k) for k in ("batch", "steps", "learning_rate", "warmup", "seed",
                                                         "sample_seed")},
              "corpus_vocabulary_sha256": digest(args.corpus / "vocabulary.json"),
              "best_validation_loss": best, "history": history, "test_used": False,
              "device": torch.cuda.get_device_name(0), "seconds": round(time.monotonic() - started)}
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"parameters": parameters, "best_validation_loss": best}), flush=True)


if __name__ == "__main__":
    main()
