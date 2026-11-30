"""Conditional pinyin-to-character model (B, docs/112): the network, the context encoding and scoring.

`scripts/train-p2c-model.py` trains `PinyinToCharacter`; this module also scores complete candidates
offline the way the Host will: the current sentence of the editor context becomes character ids (a
run of non-Han characters is one separator, the last 64 tokens are kept), a candidate's syllables come from its reading (offline,
from the raw pinyin split by the readings of its characters), and its score is the sum of its
characters' log probabilities. A character outside the vocabulary or outside its syllable's homophone
set gets the floor and is counted.
"""
from __future__ import annotations

from functools import lru_cache
from pathlib import Path

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

MAX_CONTEXT = 64
MAX_SPAN = 16
PAD, UNK, SEP, CLS = range(4)
FLOOR = -20.0
SENTENCE_MARKS = "。！？!?；;\n\r"


def han(ch: str) -> bool:
    return "㐀" <= ch <= "䶿" or "一" <= ch <= "鿿"


class Block(nn.Module):
    def __init__(self, width: int, heads: int, hidden: int, dropout: float):
        super().__init__()
        self.heads, self.dropout = heads, dropout
        self.norm1, self.norm2 = nn.LayerNorm(width), nn.LayerNorm(width)
        self.qkv, self.out = nn.Linear(width, 3 * width), nn.Linear(width, width)
        self.up, self.down = nn.Linear(width, hidden), nn.Linear(hidden, width)
        self.drop = nn.Dropout(dropout)

    def forward(self, x: torch.Tensor, allowed: torch.Tensor) -> torch.Tensor:
        batch, length, width = x.shape
        q, k, v = self.qkv(self.norm1(x)).view(batch, length, 3, self.heads, width // self.heads).permute(2, 0, 3, 1, 4)
        attended = F.scaled_dot_product_attention(q, k, v, attn_mask=allowed,
                                                  dropout_p=self.dropout if self.training else 0.0)
        x = x + self.drop(self.out(attended.transpose(1, 2).reshape(batch, length, width)))
        return x + self.drop(self.down(F.gelu(self.up(self.norm2(x)))))


class PinyinToCharacter(nn.Module):
    """context [B, C] (left-padded with PAD), syllables [B, L], span_valid [B, L] -> log probs [B, L, V]."""

    def __init__(self, characters: int, syllables: int, mask: np.ndarray, width: int, layers: int, heads: int,
                 hidden: int, dropout: float):
        super().__init__()
        self.char = nn.Embedding(characters, width)
        self.syllable = nn.Embedding(syllables, width)
        self.distance = nn.Embedding(MAX_CONTEXT + 1, width)  # context: distance to the span; 0 for CLS
        self.offset = nn.Embedding(MAX_SPAN, width)
        self.kind = nn.Embedding(2, width)
        self.blocks = nn.ModuleList(Block(width, heads, hidden, dropout) for _ in range(layers))
        self.norm = nn.LayerNorm(width)
        self.bias = nn.Parameter(torch.zeros(characters))
        self.register_buffer("allowed_characters", torch.from_numpy(mask), persistent=True)
        self.apply(self._init)

    @staticmethod
    def _init(module):
        if isinstance(module, (nn.Linear, nn.Embedding)):
            nn.init.normal_(module.weight, std=0.02)
        if isinstance(module, nn.Linear) and module.bias is not None:
            nn.init.zeros_(module.bias)

    def forward(self, context: torch.Tensor, syllables: torch.Tensor, span_valid: torch.Tensor) -> torch.Tensor:
        batch, context_length = context.shape
        span_length = syllables.size(1)
        device = context.device
        cls = torch.full((batch, 1), CLS, dtype=context.dtype, device=device)
        distance = torch.arange(context_length, 0, -1, device=device)
        x_context = self.char(torch.cat([cls, context], dim=1)) + self.distance(
            torch.cat([torch.zeros(1, dtype=torch.long, device=device), distance]))[None] + self.kind.weight[0]
        x_span = self.syllable(syllables) + self.offset(torch.arange(span_length, device=device))[None] + self.kind.weight[1]
        x = torch.cat([x_context, x_span], dim=1)
        keys = torch.cat([torch.ones(batch, 1, dtype=torch.bool, device=device), context != PAD, span_valid], dim=1)
        allowed = keys[:, None, None, :]
        for block in self.blocks:
            x = block(x, allowed)
        hidden = self.norm(x[:, context_length + 1:])
        logits = hidden @ self.char.weight.T + self.bias
        allowed_characters = self.allowed_characters[syllables]
        logits = logits.masked_fill(~allowed_characters, -1e4)
        return torch.log_softmax(logits, dim=-1)


class PinyinToCharacterAR(nn.Module):
    """Autoregressive variant (a prefix language model): the context and the whole syllable sequence
    attend to each other in both directions; character j sees them, the characters before it and its
    own syllable, and predicts itself. forward(context, syllables, span_valid, previous) -> log probs
    [B, L, V], where previous[:, j] is the character before position j (CLS for j = 0)."""

    def __init__(self, characters: int, syllables: int, mask: np.ndarray, width: int, layers: int, heads: int,
                 hidden: int, dropout: float):
        super().__init__()
        self.char = nn.Embedding(characters, width)
        self.syllable = nn.Embedding(syllables, width)
        self.distance = nn.Embedding(MAX_CONTEXT + 1, width)
        self.offset = nn.Embedding(MAX_SPAN, width)
        self.kind = nn.Embedding(3, width)
        self.blocks = nn.ModuleList(Block(width, heads, hidden, dropout) for _ in range(layers))
        self.norm = nn.LayerNorm(width)
        self.bias = nn.Parameter(torch.zeros(characters))
        self.register_buffer("allowed_characters", torch.from_numpy(mask), persistent=True)
        self.apply(PinyinToCharacter._init)

    def forward(self, context: torch.Tensor, syllables: torch.Tensor, span_valid: torch.Tensor,
                previous: torch.Tensor) -> torch.Tensor:
        batch, context_length = context.shape
        span_length = syllables.size(1)
        device = context.device
        cls = torch.full((batch, 1), CLS, dtype=context.dtype, device=device)
        distance = torch.arange(context_length, 0, -1, device=device)
        offsets = self.offset(torch.arange(span_length, device=device))[None]
        x_context = self.char(torch.cat([cls, context], dim=1)) + self.distance(
            torch.cat([torch.zeros(1, dtype=torch.long, device=device), distance]))[None] + self.kind.weight[0]
        x_syllables = self.syllable(syllables) + offsets + self.kind.weight[1]
        x_characters = self.char(previous) + self.syllable(syllables) + offsets + self.kind.weight[2]
        x = torch.cat([x_context, x_syllables, x_characters], dim=1)
        prefix = 1 + context_length + span_length
        total = prefix + span_length
        prefix_keys = torch.cat([torch.ones(batch, 1, dtype=torch.bool, device=device), context != PAD, span_valid], dim=1)
        allowed = torch.zeros(batch, total, total, dtype=torch.bool, device=device)
        allowed[:, :, :prefix] = prefix_keys[:, None, :]
        causal = torch.tril(torch.ones(span_length, span_length, dtype=torch.bool, device=device))
        allowed[:, prefix:, prefix:] = causal[None] & span_valid[:, None, :]
        for block in self.blocks:
            x = block(x, allowed[:, None])
        hidden = self.norm(x[:, prefix:])
        logits = hidden @ self.char.weight.T + self.bias
        logits = logits.masked_fill(~self.allowed_characters[syllables], -1e4)
        return torch.log_softmax(logits, dim=-1)


class PinyinToCharacterVerifier(nn.Module):
    """Whole-candidate verifier (docs/113): the context, the syllables and the candidate's characters (each position
    its character plus its syllable) attend to each other in both directions; every position gives the
    logit that its character replaced the typed one. forward(context, syllables, characters, span_valid)
    -> logits [B, L]. A candidate's score is the sum of log P(not replaced) over its characters."""

    def __init__(self, characters: int, syllables: int, mask: np.ndarray, width: int, layers: int, heads: int,
                 hidden: int, dropout: float):
        super().__init__()
        self.char = nn.Embedding(characters, width)
        self.syllable = nn.Embedding(syllables, width)
        self.distance = nn.Embedding(MAX_CONTEXT + 1, width)
        self.offset = nn.Embedding(MAX_SPAN, width)
        self.kind = nn.Embedding(2, width)
        self.blocks = nn.ModuleList(Block(width, heads, hidden, dropout) for _ in range(layers))
        self.norm = nn.LayerNorm(width)
        self.head = nn.Linear(width, 1)
        self.register_buffer("allowed_characters", torch.from_numpy(mask), persistent=True)
        self.apply(PinyinToCharacter._init)

    def forward(self, context: torch.Tensor, syllables: torch.Tensor, characters: torch.Tensor,
                span_valid: torch.Tensor) -> torch.Tensor:
        batch, context_length = context.shape
        span_length = syllables.size(1)
        device = context.device
        cls = torch.full((batch, 1), CLS, dtype=context.dtype, device=device)
        distance = torch.arange(context_length, 0, -1, device=device)
        x_context = self.char(torch.cat([cls, context], dim=1)) + self.distance(
            torch.cat([torch.zeros(1, dtype=torch.long, device=device), distance]))[None] + self.kind.weight[0]
        x_span = (self.syllable(syllables) + self.char(characters)
                  + self.offset(torch.arange(span_length, device=device))[None] + self.kind.weight[1])
        x = torch.cat([x_context, x_span], dim=1)
        keys = torch.cat([torch.ones(batch, 1, dtype=torch.bool, device=device), context != PAD, span_valid], dim=1)
        allowed = keys[:, None, None, :]
        for block in self.blocks:
            x = block(x, allowed)
        return self.head(self.norm(x[:, context_length + 1:]))[..., 0]


def build(config: dict, mask: np.ndarray, dropout: float | None = None) -> nn.Module:
    kind = {"ar": PinyinToCharacterAR, "verifier": PinyinToCharacterVerifier}.get(config.get("architecture"),
                                                                                  PinyinToCharacter)
    return kind(config["characters"], config["syllables"], mask, config["width"], config["layers"], config["heads"],
                config["hidden"], config["dropout"] if dropout is None else dropout)


class Scorer:
    """Offline candidate scoring with a trained model.pt."""

    def __init__(self, path: Path, device: str = "cpu"):
        saved = torch.load(path, map_location="cpu", weights_only=False)
        config = saved["config"]
        mask = saved["state"]["allowed_characters"].numpy()
        self.model = build(config, mask, 0.0)
        self.autoregressive = config.get("architecture") == "ar"
        self.verifier = config.get("architecture") == "verifier"
        # A right-to-left model reads each candidate and its syllables from the end (the context is unchanged).
        self.reverse = config.get("direction") == "r2l"
        self.model.load_state_dict(saved["state"])
        self.model.eval().to(device)
        self.device = device
        self.characters = {c: i for i, c in enumerate(saved["vocabulary"])}
        self.syllables = {s: i for i, s in enumerate(saved["syllables"])}
        self.mask = mask
        # Readings of every vocabulary character, for splitting raw pinyin.
        self.readings = {c: {saved["syllables"][s] for s in np.nonzero(mask[:, i])[0]}
                         for c, i in self.characters.items() if i > CLS}
        self.inventory = [s for s in saved["syllables"][1:]]
        self.lengths = sorted({len(s) for s in self.inventory}, reverse=True)

    def context_ids(self, context: str) -> list[int]:
        """The current sentence of the editor context (training spans never saw an earlier sentence):
        Han characters, one separator per other non-Han run, the last 64 tokens."""
        for mark in SENTENCE_MARKS:
            context = context.rsplit(mark, 1)[-1]
        ids = []
        for ch in context:
            if han(ch):
                ids.append(self.characters.get(ch, UNK))
            elif ids and ids[-1] != SEP:
                ids.append(SEP)
        return ids[-MAX_CONTEXT:]

    def segment(self, raw: str, text: str) -> tuple[str, ...] | None:
        """Split raw pinyin into one syllable per character, each a reading of its character (any
        syllable for a character without readings)."""
        raw = raw.replace("'", "")

        @lru_cache(maxsize=None)
        def walk(i: int, j: int):
            if i == len(text):
                return () if j == len(raw) else None
            allowed = self.readings.get(text[i])
            for size in self.lengths:
                piece = raw[j:j + size]
                if len(piece) == size and piece in self.syllables and (not allowed or piece in allowed):
                    rest = walk(i + 1, j + size)
                    if rest is not None:
                        return (piece,) + rest
            return None

        return walk(0, 0)

    @torch.no_grad()
    def score(self, requests: list[tuple[str, list[tuple[tuple[str, ...], list[str]]]]], batch: int = 256):
        """requests: (context, [(syllables, texts)]) -> per request, per group, per text (log prob, floored).
        The independent model needs one row per group; the autoregressive one a row per text."""
        rows = []
        for r, (context, groups) in enumerate(requests):
            ctx = self.context_ids(context)
            for g, (syllables, texts) in enumerate(groups):
                if self.reverse:
                    syllables, texts = syllables[::-1], [text[::-1] for text in texts]
                ids = [self.syllables[s] for s in syllables]
                if self.autoregressive or self.verifier:
                    rows.extend((r, g, t, ctx, ids, [text]) for t, text in enumerate(texts))
                else:
                    rows.append((r, g, 0, ctx, ids, texts))
        results = [[[None] * len(texts) for _, texts in groups] for _, groups in requests]
        for start in range(0, len(rows), batch):
            chunk = rows[start:start + batch]
            width = max(len(row[3]) for row in chunk)
            span = max(len(row[4]) for row in chunk)
            context = torch.zeros((len(chunk), width), dtype=torch.long)
            syllables = torch.zeros((len(chunk), span), dtype=torch.long)
            valid = torch.zeros((len(chunk), span), dtype=torch.bool)
            previous = torch.full((len(chunk), span), CLS, dtype=torch.long)
            typed = torch.zeros((len(chunk), span), dtype=torch.long)
            for k, (_, _, _, ctx, syl, texts) in enumerate(chunk):
                if ctx:
                    context[k, width - len(ctx):] = torch.tensor(ctx)
                syllables[k, :len(syl)] = torch.tensor(syl)
                valid[k, :len(syl)] = True
                if self.autoregressive:
                    chars = [self.characters.get(ch, UNK) for ch in texts[0]]
                    previous[k, 1:len(chars)] = torch.tensor(chars[:-1], dtype=torch.long)
                if self.verifier:
                    typed[k, :len(texts[0])] = torch.tensor([self.characters.get(ch, UNK) for ch in texts[0]])
            if self.verifier:
                logits = self.model(context.to(self.device), syllables.to(self.device), typed.to(self.device),
                                    valid.to(self.device))
                kept = F.logsigmoid(-logits).cpu().numpy()
                for k, (r, g, t, _, syl, texts) in enumerate(chunk):
                    text = texts[0]
                    floored = sum(1 for position, ch in enumerate(text)
                                  if self.characters.get(ch, UNK) <= CLS or not self.mask[syl[position], self.characters[ch]])
                    results[r][g][t] = (float(kept[k, :len(text)].sum()), floored)
                continue
            inputs = [context.to(self.device), syllables.to(self.device), valid.to(self.device)]
            if self.autoregressive:
                inputs.append(previous.to(self.device))
            log_probs = self.model(*inputs).cpu().numpy()
            for k, (r, g, t, _, syl, texts) in enumerate(chunk):
                for offset, text in enumerate(texts):
                    total, floored = 0.0, 0
                    for position, ch in enumerate(text):
                        c = self.characters.get(ch, UNK)
                        if c <= CLS or not self.mask[syl[position], c]:
                            total += FLOOR
                            floored += 1
                        else:
                            total += float(log_probs[k, position, c])
                    results[r][g][t + offset] = (total, floored)
        return results
