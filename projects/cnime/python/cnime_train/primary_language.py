"""Primary-column character language model: training exclusions and the CNIMECL2 binary format.

The binary format stores one interpolated character n-gram. Every table is split into radix
buckets by the high key bits; only the remaining low key bits are stored per entry, together with
a 16-bit quantized negative log value. The runtime reads the same layout through a memory map.
Version 5 (``code_tables``, docs/128) keeps the sections of version 4 and lets each table choose
its own bucket bits and store 8-bit codes into a 256-level codebook of those 16-bit values.
"""
from __future__ import annotations

import json
import math
import re
import struct
from pathlib import Path

import numpy as np

HAN = re.compile(r"[㐀-䶿一-鿿]+")
UNK, BOS, EOS = 0, 1, 2
MAGIC = b"CNIMECL2"
VERSION = 1
VERSION_WITH_ASSOCIATION = 2
# Version 2 followed by the pronoun agreement section (pronoun_agreement.py).
VERSION_WITH_PRONOUN = 3
# Version 3 followed by the decision ranker section (decision_ranker.py).
VERSION_WITH_RANKER = 4
# Version 4 whose tables state their own bucket bits and value width (code_tables).
VERSION_WITH_CODED_TABLES = 5
CODEBOOK_LEVELS = 256
MAX_TABLE_RADIX_BITS = 24
QUANT_SCALE = 1024.0
MAX_QUANT = 65535
ASSOCIATION_SCALE = 256.0
CLAUSE_MARKS = "。！？；!?;\n\r"
ASSOCIATION_CLAUSE_CHARACTERS = 24


def association_clause(context: str) -> str:
    """Last clause of the editor context (sentence-final marks end it), at most 24 characters."""
    clause = context or ""
    for mark in CLAUSE_MARKS:
        clause = clause.rsplit(mark, 1)[-1]
    return clause[-ASSOCIATION_CLAUSE_CHARACTERS:]


def encode_association(entries: dict[str, list[tuple[str, float]]]) -> bytes:
    """Optional version-2 section: target words with quantized cue-word association scores."""
    strings, offsets = bytearray(), {}

    def intern(text: str) -> tuple[int, int]:
        if text not in offsets:
            raw = text.encode("utf-8")
            if not raw or len(raw) > 64 or not HAN.fullmatch(text):
                raise ValueError("invalid association word")
            offsets[text] = (len(strings), len(raw))
            strings.extend(raw)
        return offsets[text]

    # Cues whose quantized score is zero contribute nothing and are not stored.
    kept = {}
    for target, rows in entries.items():
        if len(rows) > 255:
            raise ValueError("invalid association feature count")
        quantized = []
        for cue, score in rows:
            if not (0.0 <= score < 255.0):
                raise ValueError("invalid association score")
            value = int(round(score * ASSOCIATION_SCALE))
            if value > 0:
                quantized.append((cue, value))
        if quantized:
            kept[target] = quantized
    cues = sorted({cue for features in kept.values() for cue, _ in features})
    cue_ids = {cue: index for index, cue in enumerate(cues)}
    cue_rows = [intern(cue) for cue in cues]
    targets = sorted(kept, key=lambda word: word.encode("utf-8"))
    target_rows, features = [], []
    for target in targets:
        offset, length = intern(target)
        rows = kept[target]
        target_rows.append((offset, length, len(features), len(rows)))
        features.extend((cue_ids[cue], value) for cue, value in rows)
    parts = [struct.pack("<IIII", len(targets), len(cues), len(features), len(strings)), bytes(strings)]
    parts += [struct.pack("<IH", offset, length) for offset, length in cue_rows]
    parts += [struct.pack("<IHIH", *row) for row in target_rows]
    parts += [struct.pack("<IH", cue, score) for cue, score in features]
    return b"".join(parts)


def attach_pronoun(model: bytes, section: bytes) -> bytes:
    """Append an encoded pronoun agreement section to a version-2 model (writes version 3)."""
    if model[:8] != MAGIC:
        raise ValueError("unsupported language model")
    version = struct.unpack_from("<I", model, 8)[0]
    if version != VERSION_WITH_ASSOCIATION:
        raise ValueError("the pronoun section can only be attached to a version-2 model")
    return model[:8] + struct.pack("<I", VERSION_WITH_PRONOUN) + model[12:] + section


def attach_ranker(model: bytes, section: bytes) -> bytes:
    """Append an encoded decision ranker section to a version-3 model (writes version 4)."""
    if model[:8] != MAGIC:
        raise ValueError("unsupported language model")
    version = struct.unpack_from("<I", model, 8)[0]
    if version != VERSION_WITH_PRONOUN:
        raise ValueError("the decision ranker section can only be attached to a version-3 model")
    return model[:8] + struct.pack("<I", VERSION_WITH_RANKER) + model[12:] + section


def attach_association(model: bytes, entries) -> bytes:
    if model[:8] != MAGIC:
        raise ValueError("unsupported language model")
    version = struct.unpack_from("<I", model, 8)[0]
    if version != VERSION:
        raise ValueError("association can only be attached to a version-1 model")
    return model[:8] + struct.pack("<I", VERSION_WITH_ASSOCIATION) + model[12:] + encode_association(entries)


def context_tail(context: str, maximum: int) -> str:
    """Trailing Han run of the editor context; punctuation starts a new clause."""
    spans = HAN.findall(context or "")
    if not spans or not context.endswith(spans[-1]):
        return ""
    return spans[-1][-maximum:] if maximum > 0 else ""


def exclusion_key(row: dict, short_target_characters: int, tail_characters: int) -> tuple[str, str] | None:
    """Training-sentence exclusion for one evaluation row, as (kind, text).

    ``("span", text)`` removes every sentence containing the text; ``("sentence", text)`` removes
    only sentences whose Han text equals it. Long targets are spans. A short target such as a
    word only excludes its own context tail plus target, or the identical one-clause sentence when
    there is no context, so ordinary vocabulary is not deleted from the language model.
    """
    target = "".join(HAN.findall(str(row.get("target") or "")))
    if len(target) < 2:
        return None
    if len(target) >= short_target_characters:
        return ("span", target)
    tail = context_tail(str(row.get("context") or ""), tail_characters)
    if tail:
        return ("span", tail + target)
    return ("sentence", target)


class SubstringFilter:
    """Membership test for many literal spans, indexed by their two leading characters."""

    def __init__(self, spans):
        self.by_prefix: dict[str, list[str]] = {}
        for span in sorted(set(spans)):
            if len(span) >= 2:
                self.by_prefix.setdefault(span[:2], []).append(span)

    def __len__(self):
        return sum(len(values) for values in self.by_prefix.values())

    def search(self, text: str) -> str | None:
        prefixes = self.by_prefix
        for index in range(len(text) - 1):
            candidates = prefixes.get(text[index:index + 2])
            if candidates:
                for span in candidates:
                    if text.startswith(span, index):
                        return span
        return None


def quantize(values) -> np.ndarray:
    values = np.asarray(values, dtype=np.float64)
    if values.size and (not np.all(np.isfinite(values)) or values.min() <= 0 or values.max() > 1.0 + 1e-9):
        raise ValueError("quantized values must be probabilities in (0, 1]")
    scaled = np.rint(-np.log(np.minimum(values, 1.0)) * QUANT_SCALE)
    return np.clip(scaled, 0, MAX_QUANT).astype("<u2")


def dequantize(values) -> np.ndarray:
    return np.exp(-np.asarray(values, dtype=np.float64) / QUANT_SCALE)


def _table_layout(key_bits: int, radix_bits: int):
    radix = min(radix_bits, key_bits)
    shift = key_bits - radix
    return radix, shift, (shift + 7) // 8


def _encode_table(keys, values, key_bits: int, radix_bits: int) -> bytes:
    keys = np.asarray(keys, dtype=np.uint64)
    if len(keys) > 1 and not np.all(keys[1:] > keys[:-1]):
        raise ValueError("table keys must be strictly increasing")
    if len(keys) and int(keys[-1]) >> key_bits:
        raise ValueError("table key exceeds its declared width")
    radix, shift, low_bytes = _table_layout(key_bits, radix_bits)
    buckets = (keys >> np.uint64(shift)).astype(np.int64)
    index = np.searchsorted(buckets, np.arange((1 << radix) + 1, dtype=np.int64), side="left").astype("<u4")
    low = keys & np.uint64((1 << shift) - 1) if shift else np.zeros(len(keys), dtype=np.uint64)
    low_bytes_array = low.astype("<u8").view(np.uint8).reshape(-1, 8)[:, :low_bytes] if len(keys) else np.zeros((0, low_bytes), np.uint8)
    quantized = quantize(values) if len(keys) else np.zeros(0, "<u2")
    return b"".join([
        struct.pack("<QII", len(keys), key_bits, low_bytes),
        index.tobytes(),
        np.ascontiguousarray(low_bytes_array).tobytes(),
        quantized.tobytes(),
    ])


def write_model(path: Path, vocabulary: list[str], unigram, orders: list[tuple], bits: int, radix_bits: int = 16):
    """Write CNIMECL2. ``orders`` holds (event_keys, observed, context_keys, backoff) for 2..N."""
    if len(vocabulary) > (1 << bits) or vocabulary[:3] != ["<unk>", "<bos>", "<eos>"]:
        raise ValueError("invalid vocabulary")
    unigram = np.asarray(unigram, dtype="<f4")
    if len(unigram) != len(vocabulary) or not np.all(np.isfinite(unigram)) or unigram.min() <= 0:
        raise ValueError("invalid unigram")
    order = len(orders) + 1
    parts = [MAGIC, struct.pack("<IIIIII", VERSION, bits, len(vocabulary), order, radix_bits, 0)]
    codes = [0, 1, 2] + [ord(character) for character in vocabulary[3:]]
    parts.append(np.asarray(codes, dtype="<u4").tobytes())
    parts.append(unigram.tobytes())
    for level, (event_keys, observed, context_keys, backoff) in enumerate(orders, 2):
        parts.append(_encode_table(event_keys, observed, level * bits, radix_bits))
        parts.append(_encode_table(context_keys, backoff, (level - 1) * bits, radix_bits))
    Path(path).write_bytes(b"".join(parts))


def _encode_coded_table(keys, quantized, key_bits: int, radix_bits: int, codebook=None) -> bytes:
    """A version-5 table: 16-bit values, or with ``codebook`` each value's nearest level as a u8 code."""
    keys = np.asarray(keys, dtype=np.uint64)
    if len(keys) > 1 and not np.all(keys[1:] > keys[:-1]):
        raise ValueError("table keys must be strictly increasing")
    if len(keys) and int(keys[-1]) >> key_bits:
        raise ValueError("table key exceeds its declared width")
    if not 8 <= radix_bits <= min(MAX_TABLE_RADIX_BITS, key_bits):
        raise ValueError("invalid table bucket bits")
    radix, shift, low_bytes = _table_layout(key_bits, radix_bits)
    buckets = (keys >> np.uint64(shift)).astype(np.int64)
    index = np.searchsorted(buckets, np.arange((1 << radix) + 1, dtype=np.int64), side="left").astype("<u4")
    low = keys & np.uint64((1 << shift) - 1) if shift else np.zeros(len(keys), dtype=np.uint64)
    low_bytes_array = low.astype("<u8").view(np.uint8).reshape(-1, 8)[:, :low_bytes]
    quantized = np.asarray(quantized, dtype="<u2")
    parts = [struct.pack("<QIIII", len(keys), key_bits, low_bytes, radix, 16 if codebook is None else 8)]
    if codebook is None:
        values = quantized.tobytes()
    else:
        codebook = np.asarray(codebook, dtype="<u2")
        if len(codebook) != CODEBOOK_LEVELS or not np.all(codebook[1:] > codebook[:-1]):
            raise ValueError("a codebook has 256 strictly increasing levels")
        parts.append(codebook.tobytes())
        values = nearest_levels(codebook, quantized).astype(np.uint8).tobytes()
    parts += [index.tobytes(), np.ascontiguousarray(low_bytes_array).tobytes(), values]
    return b"".join(parts)


def minimax_codebook(quantized) -> np.ndarray:
    """256 strictly increasing levels with the smallest maximum distance to any of the 16-bit values.

    The distinct values are covered by at most 256 runs of the smallest common span (bisection),
    each level is its run's midpoint, and spare levels split the widest gaps. It bounds the error of
    every value instead of the average over entries: the frequent, high-probability n-grams are
    few, so a count-weighted (Lloyd-Max) codebook leaves exactly them coarse (docs/128).
    """
    values = np.unique(np.asarray(quantized, dtype=np.int64))
    if not len(values):
        values = np.zeros(1, np.int64)

    def runs(span: int) -> list[tuple[int, int]]:
        result, start = [], 0
        while start < len(values):
            end = int(np.searchsorted(values, values[start] + span, side="right"))
            result.append((start, end))
            start = end
        return result

    low, high = 0, int(values[-1] - values[0])
    while low < high:
        middle = (low + high) // 2
        low, high = (middle + 1, high) if len(runs(middle)) > CODEBOOK_LEVELS else (low, middle)
    levels = [int(values[start] + values[end - 1]) // 2 for start, end in runs(low)]
    while len(levels) < CODEBOOK_LEVELS:
        gaps = np.diff(levels) if len(levels) > 1 else np.zeros(0, np.int64)
        widest = int(np.argmax(gaps)) if len(gaps) else -1
        if widest >= 0 and gaps[widest] > 1:
            levels.insert(widest + 1, levels[widest] + int(gaps[widest]) // 2)
        elif levels[-1] < MAX_QUANT:
            levels.append(levels[-1] + 1)
        else:
            levels.insert(0, levels[0] - 1)
    return np.asarray(levels, dtype="<u2")


def nearest_levels(codebook, quantized) -> np.ndarray:
    """Index of the nearest codebook level of every 16-bit value; a tie goes to the lower level."""
    codebook = np.asarray(codebook, dtype=np.int64)
    edges = (codebook[1:] + codebook[:-1]) / 2
    return np.searchsorted(edges, np.asarray(quantized, dtype=np.int64), side="left")


def code_tables(data: bytes, layout: dict) -> bytes:
    """Rewrite a version-4 model as version 5 (docs/128).

    ``layout`` maps (order, "events" | "contexts") to (bucket bits, codebook or None); tables it
    leaves out keep the version-4 bucket bits and their 16-bit values. Everything else (characters,
    unigrams and the association, pronoun and ranker sections) is copied unchanged. The result is
    read back before it is returned: every key, every 16-bit value or every code's nearest level,
    and the copied bytes must match.
    """
    if data[:8] != MAGIC:
        raise ValueError("unsupported language model")
    version, bits, vocabulary, order, radix_bits, reserved = struct.unpack_from("<IIIIII", data, 8)
    if version != VERSION_WITH_RANKER:
        raise ValueError("tables are coded after every section is attached: a version-4 model is required")
    head = 32 + vocabulary * 8
    tables, offset = [], head
    for level in range(2, order + 1):
        for kind, key_bits in (("events", level * bits), ("contexts", (level - 1) * bits)):
            table = _Table(data, offset, radix_bits)
            tables.append((level, kind, key_bits, table))
            offset = table.end
    unknown = set(layout) - {(level, kind) for level, kind, _, _ in tables}
    if unknown:
        raise ValueError(f"no such tables: {sorted(unknown)}")
    parts = [MAGIC, struct.pack("<IIIIII", VERSION_WITH_CODED_TABLES, bits, vocabulary, order, 0, reserved),
             data[32:head]]
    for level, kind, key_bits, table in tables:
        table_radix, codebook = layout.get((level, kind), (min(radix_bits, key_bits), None))
        parts.append(_encode_coded_table(table.keys, table.codes, key_bits, table_radix, codebook))
    coded = b"".join(parts + [data[offset:]])
    # Read back: same keys, same values or their nearest levels, same copied bytes.
    position = head
    for level, kind, key_bits, table in tables:
        coded_table = _Table(coded, position, 0, coded=True)
        position = coded_table.end
        _, codebook = layout.get((level, kind), (None, None))
        if not np.array_equal(coded_table.keys, table.keys):
            raise ValueError(f"order {level} {kind}: keys differ after coding")
        if codebook is None:
            expected = table.codes
        else:
            levels = np.asarray(codebook, dtype=np.int64)
            expected = levels[nearest_levels(levels, table.codes)]
            distance = np.abs(coded_table.codes.astype(np.int64) - table.codes)
            for neighbour in (coded_table.code_indices - 1, coded_table.code_indices + 1):
                inside = (neighbour >= 0) & (neighbour < CODEBOOK_LEVELS)
                closer = np.abs(levels[neighbour[inside]] - table.codes[inside]) < distance[inside]
                if np.any(closer):
                    raise ValueError(f"order {level} {kind}: a value is not coded to its nearest level")
        if not np.array_equal(coded_table.codes, expected):
            raise ValueError(f"order {level} {kind}: values differ after coding")
    if coded[32:head] != data[32:head] or coded[position:] != data[offset:]:
        raise ValueError("copied bytes differ after coding")
    PrimaryLanguageModel(coded)
    return coded


class _Table:
    def __init__(self, data: bytes, offset: int, radix_bits: int, coded: bool = False):
        count, key_bits, low_bytes = struct.unpack_from("<QII", data, offset)
        offset += 16
        value_bits = 16
        if coded:
            radix_bits, value_bits = struct.unpack_from("<II", data, offset)
            offset += 8
            if not 8 <= radix_bits <= min(MAX_TABLE_RADIX_BITS, key_bits) or value_bits not in (8, 16):
                raise ValueError("invalid coded table shape")
        radix, shift, expected_low = _table_layout(key_bits, radix_bits)
        if low_bytes != expected_low:
            raise ValueError("unexpected low key width")
        self.shift = shift
        self.radix = radix
        self.codebook = None
        if value_bits == 8:
            self.codebook = np.frombuffer(data, dtype="<u2", count=CODEBOOK_LEVELS, offset=offset)
            if not np.all(self.codebook[1:] > self.codebook[:-1]):
                raise ValueError("codebook levels are not strictly increasing")
            offset += CODEBOOK_LEVELS * 2
        self.index = np.frombuffer(data, dtype="<u4", count=(1 << radix) + 1, offset=offset).astype(np.int64)
        offset += ((1 << radix) + 1) * 4
        raw = np.frombuffer(data, dtype=np.uint8, count=count * low_bytes, offset=offset).reshape(count, low_bytes)
        offset += count * low_bytes
        padded = np.zeros((count, 8), dtype=np.uint8)
        padded[:, :low_bytes] = raw
        low = padded.view("<u8").reshape(count)
        bucket = np.repeat(np.arange(len(self.index) - 1, dtype=np.uint64), np.diff(self.index))
        self.keys = (bucket << np.uint64(shift)) | low if shift else bucket
        if self.codebook is None:
            # Values on the 16-bit -ln(p) x 1024 scale.
            self.codes = np.frombuffer(data, dtype="<u2", count=count, offset=offset).astype(np.int64)
            offset += count * 2
        else:
            self.code_indices = np.frombuffer(data, dtype=np.uint8, count=count, offset=offset).astype(np.int64)
            self.codes = self.codebook.astype(np.int64)[self.code_indices]
            offset += count
        self.values = dequantize(self.codes)
        self.end = offset

    def lookup(self, queries, default):
        result = np.full(len(queries), default, dtype=np.float64)
        if not len(self.keys):
            return result
        positions = np.searchsorted(self.keys, queries)
        valid = positions < len(self.keys)
        match = np.zeros(len(queries), dtype=bool)
        match[valid] = self.keys[positions[valid]] == queries[valid]
        result[match] = self.values[positions[match]]
        return result


class PrimaryLanguageModel:
    """Reference reader used for offline evaluation and Rust parity tests."""

    def __init__(self, path):
        """``path`` names the model file, or is the model's bytes."""
        data = bytes(path) if isinstance(path, (bytes, bytearray, memoryview)) else Path(path).read_bytes()
        if data[:8] != MAGIC:
            raise ValueError("unsupported language model")
        version, self.bits, vocabulary, self.order, radix_bits, _ = struct.unpack_from("<IIIIII", data, 8)
        if version not in (VERSION, VERSION_WITH_ASSOCIATION, VERSION_WITH_PRONOUN, VERSION_WITH_RANKER,
                           VERSION_WITH_CODED_TABLES):
            raise ValueError("unsupported language model version")
        coded = version == VERSION_WITH_CODED_TABLES
        if coded and radix_bits != 0:
            raise ValueError("a version-5 header has no file-wide bucket bits")
        self.association_table = {}
        offset = 32
        codes = np.frombuffer(data, dtype="<u4", count=vocabulary, offset=offset)
        offset += vocabulary * 4
        self.ids = {chr(int(code)): index for index, code in enumerate(codes) if index >= 3}
        self.unigram = np.frombuffer(data, dtype="<f4", count=vocabulary, offset=offset).astype(np.float64)
        offset += vocabulary * 4
        self.tables = []
        for _ in range(2, self.order + 1):
            events = _Table(data, offset, radix_bits, coded)
            contexts = _Table(data, events.end, radix_bits, coded)
            offset = contexts.end
            self.tables.append((events, contexts))
        self.pronoun = None
        self.ranker = None
        if version >= VERSION_WITH_ASSOCIATION:
            targets, cues, features, string_bytes = struct.unpack_from("<IIII", data, offset)
            offset += 16
            strings = data[offset:offset + string_bytes]
            offset += string_bytes
            text = lambda start, length: strings[start:start + length].decode("utf-8")
            cue_words = []
            for _ in range(cues):
                start, length = struct.unpack_from("<IH", data, offset)
                offset += 6
                cue_words.append(text(start, length))
            rows = []
            for _ in range(targets):
                rows.append(struct.unpack_from("<IHIH", data, offset))
                offset += 12
            feature_rows = []
            for _ in range(features):
                feature_rows.append(struct.unpack_from("<IH", data, offset))
                offset += 6
            for start, length, first, count in rows:
                self.association_table[text(start, length)] = [
                    (cue_words[cue], score / ASSOCIATION_SCALE) for cue, score in feature_rows[first:first + count]]
        if version >= VERSION_WITH_PRONOUN:
            from cnime_train.pronoun_agreement import PronounModel
            self.pronoun = PronounModel(data, offset)
            offset = self.pronoun.end
        if version >= VERSION_WITH_RANKER:
            from cnime_train.decision_ranker import RankerSection
            self.ranker = RankerSection(data, offset)
            offset = self.ranker.end
        if offset != len(data):
            raise ValueError("unexpected trailing bytes")

    def association(self, word: str, context: str) -> float:
        clause = association_clause(context)
        return sum(score for cue, score in self.association_table.get(word, []) if cue in clause)

    def history(self, context: str) -> list[int]:
        tail = context_tail(context, self.order - 1)
        ids = [self.ids.get(character, UNK) for character in tail]
        return [BOS] * (self.order - 1 - len(ids)) + ids

    def score(self, texts, context: str = ""):
        """Natural-log probability of each text after the context; unknown characters are flagged."""
        initial = self.history(context)
        owners, keys, tokens, depths, unknown = [], [], [], [], []
        for owner, text in enumerate(texts):
            values = [self.ids.get(character, UNK) for character in text]
            unknown.append(UNK in values or not text)
            history = list(initial)
            for token in values:
                key = 0
                for value in [*history[-(self.order - 1):], token]:
                    key = (key << self.bits) | value
                owners.append(owner)
                keys.append(key)
                tokens.append(token)
                depths.append(len(history))
                history.append(token)
        if not keys:
            return [(float("-inf"), True) for _ in texts]
        keys = np.asarray(keys, dtype=np.uint64)
        depths = np.asarray(depths)
        probabilities = self.unigram[np.asarray(tokens)]
        for level, (events, contexts) in enumerate(self.tables, 2):
            query = keys & np.uint64((1 << (self.bits * level)) - 1)
            updated = events.lookup(query, 0.0) + contexts.lookup(query >> np.uint64(self.bits), 1.0) * probabilities
            probabilities = np.where(depths >= level - 1, updated, probabilities)
        scores = np.bincount(owners, weights=np.log(np.maximum(probabilities, 1e-30)), minlength=len(texts))
        return [(float(value), bad) for value, bad in zip(scores, unknown)]


def read_json_rows(path: Path):
    return [json.loads(line) for line in Path(path).read_text(encoding="utf-8-sig").splitlines() if line.strip()]


def finite(value: float) -> bool:
    return isinstance(value, float) and math.isfinite(value)
