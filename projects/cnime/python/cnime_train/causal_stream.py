from __future__ import annotations

import array
import hashlib
import json
import random
import struct
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Iterator, Sequence


TOKEN_MAGIC = b"CNIMETK1"
TOKEN_VERSION = 1
DISTILLATION_MAGIC = b"CNIMEDS1"
BOS_ID = 1
EOS_ID = 2
UNK_ID = 0


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _read_ids(source, count: int, path: Path) -> list[int]:
    raw = source.read(count * 4)
    if len(raw) != count * 4:
        raise ValueError(f"{path}: truncated encoded sentence")
    values = array.array("I")
    values.frombytes(raw)
    if sys.byteorder != "little":
        values.byteswap()
    return values.tolist()


def _window_oov_count(tokens: Sequence[int], width: int) -> int:
    if len(tokens) < width:
        return 0
    unknown = sum(value == UNK_ID for value in tokens[:width])
    count = int(unknown > 0)
    for index in range(width, len(tokens)):
        unknown += int(tokens[index] == UNK_ID)
        unknown -= int(tokens[index - width] == UNK_ID)
        count += int(unknown > 0)
    return count


def _domain_ranges(
    stage_manifest: dict[str, object], split: str
) -> tuple[list[dict[str, object]], int]:
    splits = stage_manifest.get("splits")
    if not isinstance(splits, dict) or split not in splits:
        raise ValueError(f"stage manifest does not contain split {split}")
    split_value = splits[split]
    if not isinstance(split_value, dict):
        raise ValueError(f"stage manifest split {split} is invalid")
    sources = split_value.get("sources")
    if not isinstance(sources, list) or not sources:
        raise ValueError(f"stage manifest split {split} has no sources")
    ranges = []
    start = 0
    for source in sources:
        if not isinstance(source, dict):
            raise ValueError("stage manifest source is invalid")
        domain = str(source.get("domain", ""))
        lines = int(source.get("lines", 0))
        if not domain or lines <= 0:
            raise ValueError("stage manifest source has invalid domain or line count")
        ranges.append(
            {
                "domain": domain,
                "sentence_start": start,
                "sentence_end": start + lines,
            }
        )
        start += lines
    expected = int(split_value.get("sentences", start))
    if expected != start:
        raise ValueError(
            f"stage manifest sentence total {expected} does not match sources {start}"
        )
    return ranges, expected


def _empty_counts() -> dict[str, object]:
    return {
        "sentences": 0,
        "content_tokens": 0,
        "training_positions": 0,
        "eligible": {"one": 0, "two": 0, "three": 0},
        "oov_targets": {"one": 0, "two": 0, "three": 0},
        "unknown_content_tokens": 0,
        "minimum_content_tokens": None,
        "maximum_content_tokens": 0,
    }


def _add_sentence(counts: dict[str, object], tokens: Sequence[int]) -> None:
    length = len(tokens)
    counts["sentences"] = int(counts["sentences"]) + 1
    counts["content_tokens"] = int(counts["content_tokens"]) + length
    counts["training_positions"] = int(counts["training_positions"]) + length
    counts["unknown_content_tokens"] = int(
        counts["unknown_content_tokens"]
    ) + sum(value == UNK_ID for value in tokens)
    minimum = counts["minimum_content_tokens"]
    counts["minimum_content_tokens"] = (
        length if minimum is None else min(int(minimum), length)
    )
    counts["maximum_content_tokens"] = max(
        int(counts["maximum_content_tokens"]), length
    )
    eligible = counts["eligible"]
    oov = counts["oov_targets"]
    assert isinstance(eligible, dict) and isinstance(oov, dict)
    for name, width in (("one", 1), ("two", 2), ("three", 3)):
        eligible[name] = int(eligible[name]) + max(0, length - width + 1)
        oov[name] = int(oov[name]) + _window_oov_count(tokens, width)


def _merge_counts(target: dict[str, object], source: dict[str, object]) -> None:
    for name in (
        "sentences",
        "content_tokens",
        "training_positions",
        "unknown_content_tokens",
    ):
        target[name] = int(target[name]) + int(source[name])
    target["maximum_content_tokens"] = max(
        int(target["maximum_content_tokens"]),
        int(source["maximum_content_tokens"]),
    )
    source_minimum = source["minimum_content_tokens"]
    target_minimum = target["minimum_content_tokens"]
    if source_minimum is not None:
        target["minimum_content_tokens"] = (
            int(source_minimum)
            if target_minimum is None
            else min(int(target_minimum), int(source_minimum))
        )
    for group in ("eligible", "oov_targets"):
        target_values = target[group]
        source_values = source[group]
        assert isinstance(target_values, dict) and isinstance(source_values, dict)
        for name in ("one", "two", "three"):
            target_values[name] = int(target_values[name]) + int(
                source_values[name]
            )


def build_causal_index(
    encoded_path: Path,
    stage_manifest_path: Path,
    *,
    split: str = "train",
    block_sentences: int = 4096,
) -> dict[str, object]:
    if split != "train":
        raise ValueError("causal training index may only be built from train")
    if block_sentences <= 0:
        raise ValueError("block_sentences must be positive")
    stage_manifest = json.loads(stage_manifest_path.read_text(encoding="utf-8"))
    ranges, expected_sentences = _domain_ranges(stage_manifest, split)
    blocks: list[dict[str, object]] = []
    domains = {str(value["domain"]): _empty_counts() for value in ranges}
    total = _empty_counts()
    current: dict[str, object] | None = None
    range_index = 0
    sentence_index = 0

    with encoded_path.open("rb") as source:
        if source.read(8) != TOKEN_MAGIC:
            raise ValueError(f"{encoded_path}: invalid encoded token magic")
        version_raw = source.read(4)
        if len(version_raw) != 4:
            raise ValueError(f"{encoded_path}: missing encoded token version")
        version = struct.unpack("<I", version_raw)[0]
        if version != TOKEN_VERSION:
            raise ValueError(
                f"{encoded_path}: unsupported encoded token version {version}"
            )
        while True:
            sentence_offset = source.tell()
            length_raw = source.read(4)
            if not length_raw:
                break
            if len(length_raw) != 4:
                raise ValueError(f"{encoded_path}: truncated sentence length")
            encoded_length = struct.unpack("<I", length_raw)[0]
            if encoded_length < 2 or encoded_length > 1_000_000:
                raise ValueError(
                    f"{encoded_path}: invalid sentence length {encoded_length}"
                )
            sentence = _read_ids(source, encoded_length, encoded_path)
            if sentence[0] != BOS_ID or sentence[-1] != EOS_ID:
                raise ValueError(
                    f"{encoded_path}: sentence {sentence_index} has invalid boundaries"
                )
            tokens = sentence[1:-1]
            if any(value in {BOS_ID, EOS_ID} for value in tokens):
                raise ValueError(
                    f"{encoded_path}: sentence {sentence_index} contains reserved boundary IDs"
                )
            while (
                range_index < len(ranges)
                and sentence_index >= int(ranges[range_index]["sentence_end"])
            ):
                range_index += 1
            if range_index >= len(ranges):
                raise ValueError(
                    f"{encoded_path}: contains more sentences than the stage manifest"
                )
            domain = str(ranges[range_index]["domain"])
            if (
                current is None
                or str(current["domain"]) != domain
                or int(current["sentence_count"]) >= block_sentences
            ):
                current = {
                    "block_id": len(blocks),
                    "domain": domain,
                    "sentence_start": sentence_index,
                    "sentence_count": 0,
                    "file_offset": sentence_offset,
                    "counts": _empty_counts(),
                }
                blocks.append(current)
            current["sentence_count"] = int(current["sentence_count"]) + 1
            block_counts = current["counts"]
            assert isinstance(block_counts, dict)
            _add_sentence(block_counts, tokens)
            _add_sentence(domains[domain], tokens)
            _add_sentence(total, tokens)
            sentence_index += 1
        final_offset = source.tell()

    if sentence_index != expected_sentences:
        raise ValueError(
            f"{encoded_path}: sentences={sentence_index}, expected={expected_sentences}"
        )
    if encoded_path.stat().st_size != final_offset:
        raise ValueError(f"{encoded_path}: trailing or unread bytes")
    for block in blocks:
        counts = block["counts"]
        assert isinstance(counts, dict)
        if int(block["sentence_count"]) != int(counts["sentences"]):
            raise AssertionError("block sentence accounting mismatch")
    domain_total = _empty_counts()
    for counts in domains.values():
        _merge_counts(domain_total, counts)
    if domain_total != total:
        raise AssertionError("domain and corpus accounting differ")

    return {
        "schema": "cnime-nextword-causal-stream-v1",
        "schema_version": 1,
        "heldout_used_for_training": False,
        "split": split,
        "shuffle_unit": "block",
        "sequential_within_block": True,
        "block_sentences": block_sentences,
        "block_count": len(blocks),
        "domain_order": [str(value["domain"]) for value in ranges],
        "counts": total,
        "domains": domains,
        "blocks": blocks,
        "source": {
            "encoded_tokens": str(encoded_path.resolve()),
            "encoded_tokens_bytes": encoded_path.stat().st_size,
            "encoded_tokens_sha256": sha256_file(encoded_path),
            "stage_manifest": str(stage_manifest_path.resolve()),
            "stage_manifest_sha256": sha256_file(stage_manifest_path),
        },
    }


@dataclass(frozen=True)
class CausalExample:
    domain: str
    sentence_index: int
    position: int
    context: tuple[int, ...]
    targets: tuple[int, ...]


class CausalCorpus:
    def __init__(self, index_path: Path) -> None:
        self.index_path = index_path
        self.index = json.loads(index_path.read_text(encoding="utf-8"))
        if (
            self.index.get("schema") != "cnime-nextword-causal-stream-v1"
            or self.index.get("heldout_used_for_training") is not False
            or self.index.get("split") != "train"
        ):
            raise ValueError(f"{index_path}: unsafe or unsupported causal index")
        source = self.index.get("source")
        if not isinstance(source, dict):
            raise ValueError(f"{index_path}: causal index source is missing")
        self.encoded_path = Path(str(source["encoded_tokens"]))
        if self.encoded_path.stat().st_size != int(source["encoded_tokens_bytes"]):
            raise ValueError("encoded corpus size changed after causal index creation")

    def ordered_blocks(self, epoch: int, seed: int) -> list[dict[str, object]]:
        if epoch <= 0:
            raise ValueError("epoch must be positive")
        blocks = list(self.index["blocks"])
        random.Random(seed + epoch).shuffle(blocks)
        return blocks

    def iter_block_sentences(
        self, block: dict[str, object]
    ) -> Iterator[tuple[int, list[int]]]:
        sentence_index = int(block["sentence_start"])
        with self.encoded_path.open("rb") as source:
            source.seek(int(block["file_offset"]))
            for offset in range(int(block["sentence_count"])):
                length_raw = source.read(4)
                if len(length_raw) != 4:
                    raise ValueError("encoded corpus changed after index creation")
                length = struct.unpack("<I", length_raw)[0]
                sentence = _read_ids(source, length, self.encoded_path)
                if sentence[0] != BOS_ID or sentence[-1] != EOS_ID:
                    raise ValueError("encoded corpus boundaries changed after indexing")
                yield sentence_index + offset, sentence[1:-1]

    def iter_examples(
        self, *, epoch: int, seed: int, max_context: int = 16
    ) -> Iterator[CausalExample]:
        if max_context <= 0:
            raise ValueError("max_context must be positive")
        for block in self.ordered_blocks(epoch, seed):
            domain = str(block["domain"])
            for sentence_index, tokens in self.iter_block_sentences(block):
                for position in range(len(tokens)):
                    context = tokens[max(0, position - max_context) : position]
                    if not context:
                        context = [BOS_ID]
                    yield CausalExample(
                        domain=domain,
                        sentence_index=sentence_index,
                        position=position,
                        context=tuple(context),
                        targets=tuple(tokens[position : position + 3]),
                    )


@dataclass(frozen=True)
class DistillationSentence:
    sentence_index: int
    length: int
    top_k: int
    record_bytes: int
    raw: bytes

    def record(self, position: int) -> tuple[tuple[int, ...], tuple[float, ...]]:
        if not 0 <= position < self.length:
            raise IndexError(position)
        offset = position * self.record_bytes
        count, reserved = struct.unpack_from("<HH", self.raw, offset)
        if reserved != 0 or count > self.top_k:
            raise ValueError("invalid distillation record header")
        ids = []
        probabilities = []
        cursor = offset + 4
        for index in range(self.top_k):
            token, probability = struct.unpack_from("<IH", self.raw, cursor)
            cursor += 6
            if index < count:
                if token <= EOS_ID or probability == 0:
                    raise ValueError("invalid active distillation candidate")
                ids.append(token)
                probabilities.append(probability / 65535.0)
            elif token != 0 or probability != 0:
                raise ValueError("non-zero distillation padding slot")
        mass = sum(probabilities)
        if probabilities and abs(mass - 1.0) > 1e-5:
            raise ValueError(f"distillation probability mass is {mass}")
        return tuple(ids), tuple(probabilities)


class DistillationCorpus:
    def __init__(self, path: Path, causal: CausalCorpus) -> None:
        self.path = path
        self.causal = causal
        with path.open("rb") as source:
            if source.read(8) != DISTILLATION_MAGIC:
                raise ValueError(f"{path}: invalid distillation magic")
            header = source.read(32)
            if len(header) != 32:
                raise ValueError(f"{path}: truncated distillation header")
        (
            version,
            self.top_k,
            self.maximum_order,
            self.record_bytes,
            self.sentences,
            self.positions,
        ) = struct.unpack("<IIIIQQ", header)
        if version != TOKEN_VERSION:
            raise ValueError(f"{path}: unsupported distillation version {version}")
        if not 1 <= self.top_k <= 32:
            raise ValueError(f"{path}: invalid distillation top-k {self.top_k}")
        if self.record_bytes != 4 + self.top_k * 6:
            raise ValueError(f"{path}: invalid distillation record size")
        counts = causal.index["counts"]
        if not isinstance(counts, dict):
            raise ValueError("causal index counts are missing")
        if (
            self.sentences != int(counts["sentences"])
            or self.positions != int(counts["training_positions"])
        ):
            raise ValueError("distillation and causal corpus totals differ")
        self.block_offsets: dict[int, int] = {}
        offset = 40
        blocks = sorted(
            causal.index["blocks"], key=lambda value: int(value["block_id"])
        )
        for block in blocks:
            block_id = int(block["block_id"])
            self.block_offsets[block_id] = offset
            block_counts = block["counts"]
            if not isinstance(block_counts, dict):
                raise ValueError("causal block counts are missing")
            offset += int(block["sentence_count"]) * 4
            offset += (
                int(block_counts["training_positions"]) * self.record_bytes
            )
        if offset != path.stat().st_size:
            raise ValueError(
                f"distillation size={path.stat().st_size}, expected={offset}"
            )

    def iter_block_sentences(
        self, block: dict[str, object]
    ) -> Iterator[DistillationSentence]:
        block_id = int(block["block_id"])
        sentence_index = int(block["sentence_start"])
        with self.path.open("rb") as source:
            source.seek(self.block_offsets[block_id])
            for offset in range(int(block["sentence_count"])):
                length_raw = source.read(4)
                if len(length_raw) != 4:
                    raise ValueError("truncated distillation sentence length")
                length = struct.unpack("<I", length_raw)[0]
                raw = source.read(length * self.record_bytes)
                if len(raw) != length * self.record_bytes:
                    raise ValueError("truncated distillation sentence records")
                yield DistillationSentence(
                    sentence_index=sentence_index + offset,
                    length=length,
                    top_k=self.top_k,
                    record_bytes=self.record_bytes,
                    raw=raw,
                )
