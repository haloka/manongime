"""Train a small character Transformer language model for the offline rescoring experiment.

Input is the sentence stream from prepare-neural-language-corpus.py: one admitted training sentence
per line, clauses joined by "|". Each sentence is encoded as <bos> chars (<sep> between clauses)
<eos>. Only the validation stream chooses the checkpoint; no candidate list, label or test data is read.
With --init, training continues from a saved model with its vocabulary and shape (docs/107).
"""
from __future__ import annotations

import argparse
from array import array
from collections import Counter
import hashlib
import json
import math
from pathlib import Path
import random
import time

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

SPECIALS = ["<pad>", "<unk>", "<bos>", "<eos>", "<sep>"]
PAD, UNK, BOS, EOS, SEP = range(len(SPECIALS))


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def build_vocabulary(path: Path, size: int) -> list[str]:
    counts = Counter()
    with path.open(encoding="utf-8") as source:
        for line in source:
            counts.update(line.strip().replace("|", ""))
    ranked = sorted(counts.items(), key=lambda item: (-item[1], item[0]))
    return SPECIALS + [character for character, _ in ranked[: size - len(SPECIALS)]]


def encode(path: Path, index: dict[str, int]) -> np.ndarray:
    buffer = array("H")
    with path.open(encoding="utf-8") as source:
        for line in source:
            line = line.strip()
            if not line:
                continue
            buffer.append(BOS)
            buffer.extend(SEP if character == "|" else index.get(character, UNK) for character in line)
            buffer.append(EOS)
    return np.frombuffer(buffer, dtype=np.uint16).copy()


class Block(nn.Module):
    def __init__(self, width: int, heads: int, hidden: int, dropout: float):
        super().__init__()
        self.heads, self.dropout = heads, dropout
        self.norm1, self.norm2 = nn.LayerNorm(width), nn.LayerNorm(width)
        self.qkv, self.out = nn.Linear(width, 3 * width), nn.Linear(width, width)
        self.up, self.down = nn.Linear(width, hidden), nn.Linear(hidden, width)
        self.drop = nn.Dropout(dropout)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        batch, length, width = x.shape
        q, k, v = self.qkv(self.norm1(x)).view(batch, length, 3, self.heads, width // self.heads).permute(2, 0, 3, 1, 4)
        attended = F.scaled_dot_product_attention(q, k, v, is_causal=True,
                                                  dropout_p=self.dropout if self.training else 0.0)
        x = x + self.drop(self.out(attended.transpose(1, 2).reshape(batch, length, width)))
        return x + self.drop(self.down(F.gelu(self.up(self.norm2(x)))))


class CharacterLanguageModel(nn.Module):
    def __init__(self, vocabulary: int, width: int, layers: int, heads: int, hidden: int, context: int, dropout: float):
        super().__init__()
        self.context = context
        self.embed, self.position = nn.Embedding(vocabulary, width), nn.Embedding(context, width)
        self.blocks = nn.ModuleList(Block(width, heads, hidden, dropout) for _ in range(layers))
        self.norm = nn.LayerNorm(width)
        self.head = nn.Linear(width, vocabulary, bias=False)
        self.head.weight = self.embed.weight
        self.apply(self._init)

    @staticmethod
    def _init(module):
        if isinstance(module, (nn.Linear, nn.Embedding)):
            nn.init.normal_(module.weight, std=0.02)
        if isinstance(module, nn.Linear) and module.bias is not None:
            nn.init.zeros_(module.bias)

    def forward(self, tokens: torch.Tensor) -> torch.Tensor:
        positions = torch.arange(tokens.size(1), device=tokens.device)
        x = self.embed(tokens) + self.position(positions)
        for block in self.blocks:
            x = block(x)
        return self.head(self.norm(x))


def windows(stream: np.ndarray, starts: np.ndarray, length: int, device) -> tuple[torch.Tensor, torch.Tensor]:
    rows = np.stack([stream[start:start + length + 1] for start in starts]).astype(np.int64)
    tensor = torch.from_numpy(rows).to(device, non_blocking=True)
    return tensor[:, :-1], tensor[:, 1:]


@torch.no_grad()
def evaluate(model, stream, starts, length, device, batch, autocast) -> float:
    model.eval()
    total, count = 0.0, 0
    for offset in range(0, len(starts), batch):
        inputs, targets = windows(stream, starts[offset:offset + batch], length, device)
        with torch.autocast("cuda", dtype=torch.float16, enabled=autocast):
            logits = model(inputs)
        loss = F.cross_entropy(logits.float().reshape(-1, logits.size(-1)), targets.reshape(-1), reduction="sum")
        total, count = total + loss.item(), count + targets.numel()
    model.train()
    return total / count / math.log(2)  # bits per token


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True, help="directory with train/validation.sentences.txt")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--vocabulary", type=int, default=8192)
    parser.add_argument("--width", type=int, default=256)
    parser.add_argument("--layers", type=int, default=4)
    parser.add_argument("--heads", type=int, default=4)
    parser.add_argument("--hidden", type=int, default=1024)
    parser.add_argument("--context", type=int, default=128)
    parser.add_argument("--dropout", type=float, default=0.1)
    parser.add_argument("--batch", type=int, default=96)
    parser.add_argument("--steps", type=int, default=20000)
    parser.add_argument("--learning-rate", type=float, default=1e-3)
    parser.add_argument("--warmup", type=int, default=1000)
    parser.add_argument("--evaluate-every", type=int, default=1000)
    parser.add_argument("--validation-windows", type=int, default=2000)
    parser.add_argument("--seed", type=int, default=20261001)
    # GTX 16-series GPUs have no tensor cores; cuBLAS fp16 GEMM measured 8x slower than fp32 there.
    parser.add_argument("--precision", choices=["fp32", "fp16"], default="fp32")
    parser.add_argument("--init", type=Path, help="model.pt to continue from; its vocabulary and shape replace "
                                                  "--vocabulary/--width/--layers/--heads/--hidden/--context/--dropout")
    args = parser.parse_args()
    torch.manual_seed(args.seed)
    rng = np.random.default_rng(args.seed)
    device = torch.device("cuda")
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    train_path, validation_path = args.corpus / "train.sentences.txt", args.corpus / "validation.sentences.txt"
    initial = torch.load(args.init, map_location="cpu", weights_only=False) if args.init else None
    if initial:
        vocabulary = initial["vocabulary"]
        for key in ("width", "layers", "heads", "hidden", "context", "dropout"):
            setattr(args, key, initial["config"][key])
    else:
        vocabulary = build_vocabulary(train_path, args.vocabulary)
    index = {character: position for position, character in enumerate(vocabulary)}
    train, validation = encode(train_path, index), encode(validation_path, index)
    print(json.dumps({"train_tokens": int(train.size), "validation_tokens": int(validation.size),
                      "unknown_train": int((train == UNK).sum()), "seconds": round(time.monotonic() - started, 1)}), flush=True)
    model = CharacterLanguageModel(len(vocabulary), args.width, args.layers, args.heads, args.hidden,
                                   args.context, args.dropout).to(device)
    if initial:
        model.load_state_dict(initial["state"])
    parameters = sum(p.numel() for p in model.parameters())
    decay = [p for n, p in model.named_parameters() if p.dim() >= 2]
    plain = [p for n, p in model.named_parameters() if p.dim() < 2]
    optimizer = torch.optim.AdamW([{"params": decay, "weight_decay": 0.1}, {"params": plain, "weight_decay": 0.0}],
                                  lr=args.learning_rate, betas=(0.9, 0.95))
    autocast = args.precision == "fp16"
    scaler = torch.amp.GradScaler("cuda", enabled=autocast)
    validation_starts = np.random.default_rng(args.seed + 1).integers(0, validation.size - args.context - 1,
                                                                      args.validation_windows)
    best, history, last = float("inf"), [], time.monotonic()
    config = {"vocabulary": len(vocabulary), "width": args.width, "layers": args.layers, "heads": args.heads,
              "hidden": args.hidden, "context": args.context, "dropout": args.dropout, "specials": SPECIALS}
    for step in range(1, args.steps + 1):
        scale = min(1.0, step / args.warmup) * (0.1 + 0.9 * 0.5 * (1 + math.cos(math.pi * min(1.0, step / args.steps))))
        for group in optimizer.param_groups:
            group["lr"] = args.learning_rate * scale
        inputs, targets = windows(train, rng.integers(0, train.size - args.context - 1, args.batch), args.context, device)
        with torch.autocast("cuda", dtype=torch.float16, enabled=autocast):
            logits = model(inputs)
            loss = F.cross_entropy(logits.reshape(-1, logits.size(-1)).float(), targets.reshape(-1))
        optimizer.zero_grad(set_to_none=True)
        scaler.scale(loss).backward()
        scaler.unscale_(optimizer)
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        scaler.step(optimizer)
        scaler.update()
        if step % args.evaluate_every == 0 or step == args.steps:
            bits = evaluate(model, validation, validation_starts, args.context, device, 64, autocast)
            now = time.monotonic()
            row = {"step": step, "train_loss": round(loss.item(), 4), "validation_bits_per_token": round(bits, 4),
                   "tokens_per_second": round(args.evaluate_every * args.batch * args.context / (now - last)),
                   "epochs": round(step * args.batch * args.context / train.size, 3), "seconds": round(now - started)}
            last = now
            history.append(row)
            print(json.dumps(row), flush=True)
            if bits < best:
                best = bits
                torch.save({"config": config, "vocabulary": vocabulary, "state": model.state_dict(), "step": step,
                            "validation_bits_per_token": bits}, args.out / "model.pt")
    report = {"schema": "cnime-neural-language-training-v1", "config": config, "parameters": parameters,
              "training": {k: getattr(args, k) for k in ("batch", "steps", "learning_rate", "warmup", "seed", "precision")},
              "init": None if not args.init else {"path": str(args.init), "sha256": digest(args.init)},
              "corpus_report_sha256": digest(args.corpus / "corpus-report.json"),
              "train_sha256": digest(train_path), "validation_sha256": digest(validation_path),
              "best_validation_bits_per_token": best, "history": history,
              "test_used": False, "candidate_lists_used": False, "device": torch.cuda.get_device_name(0),
              "seconds": round(time.monotonic() - started)}
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"parameters": parameters, "best_validation_bits_per_token": best}), flush=True)


if __name__ == "__main__":
    main()
