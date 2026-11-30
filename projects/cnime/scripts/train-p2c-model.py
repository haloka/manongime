"""Train the conditional pinyin-to-character model (B, docs/112).

A bidirectional Transformer reads the editor context (up to 64 characters before the typed span, the
clause mark as a separator) and the whole syllable sequence of the span, and gives every syllable
position a distribution over the characters that may be read so (the homophone table of
prepare-p2c-corpus.py). Positions are predicted independently given all syllables and the context, so
one forward pass scores every candidate of one segmentation: a candidate's score is the sum of its
characters' log probabilities. Unlike the left-to-right language models, a character sees the
syllables after it (ta huai shang le -> 她). With --architecture ar the characters are predicted left
to right instead (each also sees the characters before it and its own syllable), which makes the
score a joint probability of the whole text (cnime_train.p2c.PinyinToCharacterAR).

Training spans are drawn from the train stream: a random clause position, a length of 1-16 syllables
inside the clause, the preceding text of the sentence as context (dropped for a quarter of the spans,
shortened for another quarter). Characters outside the vocabulary or outside their syllable's
homophone set are not scored. Only the validation stream chooses the checkpoint.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
from pathlib import Path
import time

import sys

import numpy as np
import torch
import torch.nn.functional as F

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.p2c import CLS, MAX_CONTEXT, MAX_SPAN, PAD, SEP, build  # noqa: E402

SPAN_WEIGHTS = np.array([5, 15, 12, 12, 10, 9, 8, 7, 5, 5, 4, 3, 2, 1.5, 1, 1], dtype=np.float64)


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def homophone_mask(vocabulary: dict) -> np.ndarray:
    """Syllable x character: may this character be read so."""
    characters, syllables = vocabulary["characters"], vocabulary["syllables"]
    index = {s: i for i, s in enumerate(syllables)}
    mask = np.zeros((len(syllables), len(characters)), dtype=bool)
    for position, character in enumerate(characters):
        for reading in vocabulary["readings"].get(character, []):
            mask[index[reading], position] = True
    return mask


class Stream:
    def __init__(self, root: Path, split: str, mask: np.ndarray, reverse: bool = False):
        self.reverse = reverse
        self.chars = np.fromfile(root / f"{split}.chars.u16", dtype=np.uint16)
        self.syllables = np.fromfile(root / f"{split}.syllables.u16", dtype=np.uint16)
        self.offsets = np.fromfile(root / f"{split}.offsets.u32", dtype=np.uint32).astype(np.int64)
        self.mask = mask

    def batch(self, rng: np.random.Generator, size: int):
        n = self.chars.size
        rows = []
        while len(rows) < size:
            starts = rng.integers(0, n, size * 2)
            sentence = np.searchsorted(self.offsets, starts, side="right") - 1
            begin, end = self.offsets[sentence], self.offsets[sentence + 1]
            window = starts[:, None] + np.arange(MAX_SPAN)[None]
            inside = (window < end[:, None]) & (self.chars[np.minimum(window, n - 1)] != SEP)
            run = np.cumprod(inside, axis=1).sum(axis=1)
            for start, b, r in zip(starts, begin, run):
                if r > 0:
                    rows.append((start, b, r))
                    if len(rows) == size:
                        break
        starts = np.array([r[0] for r in rows])
        begin = np.array([r[1] for r in rows])
        run = np.array([r[2] for r in rows])
        lengths = np.minimum(rng.choice(MAX_SPAN, size, p=SPAN_WEIGHTS / SPAN_WEIGHTS.sum()) + 1, run)
        available = np.minimum(starts - begin, MAX_CONTEXT)
        draw = rng.random(size)
        context_lengths = np.where(draw < 0.25, 0, np.where(draw < 0.5, (rng.random(size) * (available + 1)).astype(np.int64),
                                                             available))
        return self.assemble(starts, lengths, context_lengths)

    def assemble(self, starts, lengths, context_lengths):
        size = starts.size
        offsets = np.arange(MAX_SPAN)[None]
        span_valid = offsets < lengths[:, None]
        # Right to left: the span's characters and syllables run from its end; the context stays the text before it.
        steps = (lengths[:, None] - 1 - offsets) if self.reverse else offsets
        positions = np.where(span_valid, starts[:, None] + steps, 0)
        targets = self.chars[positions].astype(np.int64)
        syllables = np.where(span_valid, self.syllables[positions], 0).astype(np.int64)
        scored = span_valid & (targets > CLS) & (syllables > 0) & self.mask[syllables, targets]
        previous = np.full_like(targets, CLS)
        previous[:, 1:] = np.where(span_valid[:, 1:], self.chars[positions[:, :-1]], CLS)
        targets = np.where(scored, targets, -100)
        back = np.arange(MAX_CONTEXT, 0, -1)[None]
        context_valid = back <= context_lengths[:, None]
        context = np.where(context_valid, self.chars[np.maximum(starts[:, None] - back, 0)], PAD).astype(np.int64)
        return context, syllables, span_valid, targets, previous

    def fixed(self, count: int, seed: int):
        rng = np.random.default_rng(seed)
        return [self.batch(rng, 256) for _ in range(count // 256)]


def forward(model, context, syllables, span_valid, previous):
    if model.__class__.__name__ == "PinyinToCharacterAR":
        return model(context, syllables, span_valid, previous)
    return model(context, syllables, span_valid)


def tensors(batch, device):
    return [torch.from_numpy(np.ascontiguousarray(part)).to(device, non_blocking=True) for part in batch]


@torch.no_grad()
def evaluate(model, batches, device) -> dict:
    model.eval()
    loss, correct, scored, spans, exact = 0.0, 0, 0, 0, 0
    for batch in batches:
        context, syllables, span_valid, targets, previous = tensors(batch, device)
        log_probs = forward(model, context, syllables, span_valid, previous)
        valid = targets >= 0
        picked = log_probs.gather(-1, targets.clamp(min=0)[..., None])[..., 0]
        loss -= picked[valid].sum().item()
        hit = (log_probs.argmax(-1) == targets) | ~valid
        correct += (hit & valid).sum().item()
        scored += valid.sum().item()
        has = valid.any(dim=1)
        spans += has.sum().item()
        exact += (hit.all(dim=1) & has).sum().item()
    model.train()
    return {"bits_per_character": loss / scored / math.log(2), "character_accuracy": correct / scored,
            "span_accuracy": exact / spans}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True, help="output of prepare-p2c-corpus.py")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--architecture", choices=["nar", "ar"], default="nar")
    parser.add_argument("--width", type=int, default=256)
    parser.add_argument("--layers", type=int, default=4)
    parser.add_argument("--heads", type=int, default=4)
    parser.add_argument("--hidden", type=int, default=1024)
    parser.add_argument("--dropout", type=float, default=0.1)
    parser.add_argument("--batch", type=int, default=256)
    parser.add_argument("--steps", type=int, default=30000)
    parser.add_argument("--learning-rate", type=float, default=1e-3)
    parser.add_argument("--warmup", type=int, default=1000)
    parser.add_argument("--evaluate-every", type=int, default=2000)
    parser.add_argument("--validation-spans", type=int, default=20480)
    parser.add_argument("--seed", type=int, default=20261009)
    parser.add_argument("--sample-seed", type=int, help="seed of the training spans (default: --seed)")
    parser.add_argument("--direction", choices=["l2r", "r2l"], default="l2r",
                        help="order of the autoregressive characters (r2l: from the span's end; recorded in the config)")
    parser.add_argument("--init", type=Path, help="model.pt to continue from; its configuration replaces the shape "
                                                  "and architecture arguments")
    args = parser.parse_args()
    torch.manual_seed(args.seed)
    # Training spans follow --sample-seed (default --seed); --seed alone fixes the validation spans, so a
    # continued run can draw new spans and still be measured on the same validation set.
    rng = np.random.default_rng(args.seed if args.sample_seed is None else args.sample_seed)
    device = torch.device("cuda")
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    vocabulary = json.loads((args.corpus / "vocabulary.json").read_text(encoding="utf-8"))
    mask = homophone_mask(vocabulary)
    reverse = args.direction == "r2l"
    if reverse and args.architecture != "ar" and not args.init:
        raise SystemExit("--direction r2l needs the autoregressive architecture")
    train = Stream(args.corpus, "train", mask, reverse)
    validation = Stream(args.corpus, "validation", mask, reverse)
    validation_batches = validation.fixed(args.validation_spans, args.seed + 1)
    config = {"architecture": args.architecture, "characters": len(vocabulary["characters"]),
              "syllables": len(vocabulary["syllables"]), "width": args.width, "layers": args.layers,
              "heads": args.heads, "hidden": args.hidden, "dropout": args.dropout, "max_context": MAX_CONTEXT,
              "max_span": MAX_SPAN}
    initial = torch.load(args.init, map_location="cpu", weights_only=False) if args.init else None
    if initial:
        config = initial["config"]
        if initial["vocabulary"] != vocabulary["characters"] or initial["syllables"] != vocabulary["syllables"]:
            raise SystemExit("--init model has another vocabulary")
    config = {**config, "direction": args.direction}
    model = build(config, mask).to(device)
    if initial:
        model.load_state_dict(initial["state"])
    parameters = sum(p.numel() for p in model.parameters())
    decay = [p for n, p in model.named_parameters() if p.dim() >= 2]
    plain = [p for n, p in model.named_parameters() if p.dim() < 2]
    optimizer = torch.optim.AdamW([{"params": decay, "weight_decay": 0.1}, {"params": plain, "weight_decay": 0.0}],
                                  lr=args.learning_rate, betas=(0.9, 0.95))
    best, history, last = float("inf"), [], time.monotonic()
    for step in range(1, args.steps + 1):
        scale = min(1.0, step / args.warmup) * (0.1 + 0.9 * 0.5 * (1 + math.cos(math.pi * min(1.0, step / args.steps))))
        for group in optimizer.param_groups:
            group["lr"] = args.learning_rate * scale
        context, syllables, span_valid, targets, previous = tensors(train.batch(rng, args.batch), device)
        log_probs = forward(model, context, syllables, span_valid, previous)
        loss = F.nll_loss(log_probs.reshape(-1, log_probs.size(-1)), targets.reshape(-1), ignore_index=-100)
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
            if metrics["bits_per_character"] < best:
                best = metrics["bits_per_character"]
                torch.save({"config": config, "vocabulary": vocabulary["characters"],
                            "syllables": vocabulary["syllables"], "state": model.state_dict(), "step": step,
                            "validation": metrics}, args.out / "model.pt")
    report = {"schema": "cnime-p2c-training-v1", "config": config, "parameters": parameters,
              "training": {k: getattr(args, k) for k in ("batch", "steps", "learning_rate", "warmup", "seed")},
              "init": None if not args.init else {"path": str(args.init), "sha256": digest(args.init),
                                                  "step": initial["step"]},
              "corpus_vocabulary_sha256": digest(args.corpus / "vocabulary.json"),
              "best_validation_bits_per_character": best, "history": history, "test_used": False,
              "candidate_lists_used": False, "device": torch.cuda.get_device_name(0),
              "seconds": round(time.monotonic() - started)}
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"parameters": parameters, "best_validation_bits_per_character": best}), flush=True)


if __name__ == "__main__":
    main()
