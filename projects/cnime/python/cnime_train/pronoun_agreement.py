"""Third-person pronoun agreement (他/她/它): features, evidence and the CNIMECL2 pronoun section.

The ta syllable has three pronouns. A left-to-right character model decides between them before it
has seen the words that usually settle the choice (怀上, 老公, 尾巴), and its sentence-start prior
favors 他. This model reads both sides of one pronoun position and returns, for each pronoun, the
change of its log probability caused by the evidence (relative to the model's own prior):

- left: the nearest earlier pronoun (context and candidate prefix), and character pairs at least
  four characters back (the n-gram already reads the last three);
- right: the characters after the pronoun up to the next pronoun, non-Han character or eight
  characters: the first one and two characters, and every one, two and three characters.

The runtime (``ime-host-windows/src/pronoun_agreement.rs``) extracts identical feature strings and
hashes them with 64-bit FNV-1a; ``scripts/check-pronoun-agreement-parity.py`` compares both.
"""
from __future__ import annotations

import math
import struct

import numpy as np

PRONOUNS = "他她它"
# 其他/其它 and 吉他 are words, not pronouns.
BLOCKERS = "其吉"
PRONOUN_WINDOW = 32
NEAR_PRONOUN = 8
LEFT_CUE_WINDOW = 24
LEFT_SKIP = 3
RIGHT_WINDOW = 8
FEATURE_VERSION = 1
WEIGHT_SCALE = 1024.0
MAX_FEATURES = 8_000_000
SECTION_HEADER = struct.Struct("<IIII3f")

FNV_OFFSET = 0xCBF29CE484222325
FNV_PRIME = 0x100000001B3
MASK = (1 << 64) - 1


def han(character: str) -> bool:
    return "㐀" <= character <= "䶿" or "一" <= character <= "鿿"


def feature_hash(feature: str) -> int:
    value = FNV_OFFSET
    for byte in feature.encode("utf-8"):
        value = ((value ^ byte) * FNV_PRIME) & MASK
    return value


def is_pronoun(text: str, index: int) -> bool:
    """A 他/她/它 character that is not part of 其他/其它/吉他."""
    return text[index] in PRONOUNS and not (index > 0 and text[index - 1] in BLOCKERS)


def features(left: str, right: str) -> list[str]:
    """Feature strings of one pronoun position; `left` ends right before it, `right` starts after."""
    result = []
    window = left[-PRONOUN_WINDOW:]
    offset = len(left) - len(window)
    for index in range(len(window) - 1, -1, -1):
        if window[index] in PRONOUNS and not (
                (index > 0 and window[index - 1] in BLOCKERS)
                or (index == 0 and offset > 0 and left[offset - 1] in BLOCKERS)):
            distance = len(window) - index
            result.append(("pn:" if distance <= NEAR_PRONOUN else "pf:") + window[index])
            break
    cues = left[-LEFT_CUE_WINDOW:]
    cues = cues[:max(0, len(cues) - LEFT_SKIP)]
    for index in range(len(cues) - 1):
        if han(cues[index]) and han(cues[index + 1]):
            result.append("l:" + cues[index:index + 2])
    span = []
    for character in right[:RIGHT_WINDOW]:
        if not han(character) or character in PRONOUNS:
            break
        span.append(character)
    span = "".join(span)
    if span:
        result.append("a1:" + span[0])
    if len(span) >= 2:
        result.append("a2:" + span[:2])
    for index in range(1, len(span)):
        result.append("r1:" + span[index])
    for index in range(len(span) - 1):
        result.append("r2:" + span[index:index + 2])
    for index in range(len(span) - 2):
        result.append("r3:" + span[index:index + 3])
    return sorted(set(result))


def encode_section(bias, table: dict[int, tuple[int, int, int]]) -> bytes:
    """bias: three floats; table: feature hash -> three quantized weights (int16)."""
    if len(table) > MAX_FEATURES:
        raise ValueError("too many pronoun features")
    keys = sorted(table)
    body = [SECTION_HEADER.pack(FEATURE_VERSION, len(keys), len(PRONOUNS), 0, *map(float, bias))]
    body.append(np.asarray(keys, dtype="<u8").tobytes())
    weights = np.asarray([table[key] for key in keys], dtype="<i2").reshape(len(keys), len(PRONOUNS))
    body.append(weights.tobytes())
    return b"".join(body)


class PronounModel:
    """Reader of an encoded section (Python reference for evaluation and Rust parity)."""

    def __init__(self, data: bytes, offset: int = 0):
        version, count, classes, reserved, *bias = SECTION_HEADER.unpack_from(data, offset)
        if version != FEATURE_VERSION or classes != len(PRONOUNS) or reserved != 0 or count > MAX_FEATURES:
            raise ValueError("unsupported pronoun section")
        offset += SECTION_HEADER.size
        self.keys = np.frombuffer(data, dtype="<u8", count=count, offset=offset)
        offset += count * 8
        self.weights = np.frombuffer(data, dtype="<i2", count=count * len(PRONOUNS), offset=offset)\
            .reshape(count, len(PRONOUNS)).astype(np.float64) / WEIGHT_SCALE
        offset += count * len(PRONOUNS) * 2
        if count and np.any(self.keys[1:] <= self.keys[:-1]):
            raise ValueError("pronoun feature keys are not strictly increasing")
        self.bias = np.asarray(bias, dtype=np.float64)
        self.end = offset

    def logits(self, left: str, right: str) -> np.ndarray:
        total = self.bias.copy()
        for feature in features(left, right):
            key = np.uint64(feature_hash(feature))
            position = int(np.searchsorted(self.keys, key))
            if position < len(self.keys) and self.keys[position] == key:
                total += self.weights[position]
        return total

    def evidence(self, left: str, right: str) -> np.ndarray:
        """Per pronoun: log P(p | features) - log P(p | no features)."""
        def log_softmax(values):
            top = values.max()
            return values - top - math.log(np.exp(values - top).sum())
        return log_softmax(self.logits(left, right)) - log_softmax(self.bias)
