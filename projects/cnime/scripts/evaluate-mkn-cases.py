#!/usr/bin/env python3
"""Run a CNIME MKN model on the frozen next-word protocol cases."""

from __future__ import annotations

import argparse
import csv
import re
import struct
from pathlib import Path


TOKEN_RE = re.compile(r"[A-Za-z0-9]+|[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff]+").fullmatch
NUMBER_RE = re.compile(r"[0-9]+(?:[.][0-9]+)?").fullmatch


def read_exact(handle, length: int) -> bytes:
    value = handle.read(length)
    if len(value) != length:
        raise ValueError("truncated MKN model")
    return value


def read_u32(handle) -> int:
    return struct.unpack("<I", read_exact(handle, 4))[0]


def read_u64(handle) -> int:
    return struct.unpack("<Q", read_exact(handle, 8))[0]


def read_f32(handle) -> float:
    return struct.unpack("<f", read_exact(handle, 4))[0]


def header(handle, magic: bytes) -> None:
    if read_exact(handle, 8) != magic or read_u32(handle) != 1:
        raise ValueError("invalid MKN header")


def load_vocabulary(path: Path) -> tuple[list[str], dict[str, int]]:
    tokens: list[str] = []
    with path.open(encoding="utf-8", newline="") as source:
        for row in csv.DictReader(source, delimiter="\t"):
            if int(row["id"]) != len(tokens):
                raise ValueError("vocabulary IDs are not contiguous")
            tokens.append(row["token"])
    return tokens, {token: index for index, token in enumerate(tokens)}


class Model:
    def __init__(self, path: Path) -> None:
        with (path / "mkn-unigrams.bin").open("rb") as source:
            header(source, b"CNIMKU1\0")
            vocabulary_size = read_u32(source)
            top_count = read_u32(source)
            self.unigrams = [read_f32(source) for _ in range(vocabulary_size)]
            self.unigram_top = [read_u32(source) for _ in range(top_count)]
            if source.read(1):
                raise ValueError("trailing unigram bytes")
        self.bigrams = self._load_records(path / "mkn-bigrams.bin", b"CNIMKB1\0", 1)
        self.trigrams = self._load_records(path / "mkn-trigrams.bin", b"CNIMKT1\0", 2)

    @staticmethod
    def _load_records(path: Path, magic: bytes, context_length: int):
        records = {}
        with path.open("rb") as source:
            header(source, magic)
            _top_k = read_u32(source)
            context_count = read_u64(source)
            _successor_count = read_u64(source)
            for _ in range(context_count):
                context = tuple(read_u32(source) for _ in range(context_length))
                backoff = read_f32(source)
                count = read_u32(source)
                successors = {
                    read_u32(source): read_f32(source) for _ in range(count)
                }
                records[context] = (backoff, successors)
            if source.read(1):
                raise ValueError(f"trailing bytes: {path}")
        return records

    def unigram(self, token: int) -> float:
        return self.unigrams[token] if 0 <= token < len(self.unigrams) else 0.0

    def bigram(self, context: int, token: int) -> float:
        record = self.bigrams.get((context,))
        if record is None:
            return self.unigram(token)
        backoff, successors = record
        return successors.get(token, backoff * self.unigram(token))

    def trigram(self, first: int, second: int, token: int) -> float:
        record = self.trigrams.get((first, second))
        if record is None:
            return self.bigram(second, token)
        backoff, successors = record
        return successors.get(token, backoff * self.bigram(second, token))

    def predict(self, context: list[int], limit: int = 3) -> list[int]:
        candidates: list[int] = []
        if len(context) >= 2:
            record = self.trigrams.get((context[-2], context[-1]))
            if record:
                candidates.extend(record[1])
        if context:
            record = self.bigrams.get((context[-1],))
            if record:
                candidates.extend(token for token in record[1] if token not in candidates)
        candidates.extend(token for token in self.unigram_top if token not in candidates)
        score = (
            (lambda token: self.trigram(context[-2], context[-1], token))
            if len(context) >= 2
            else (
                (lambda token: self.bigram(context[-1], token))
                if context
                else self.unigram
            )
        )
        candidates = [token for token in candidates if token > 2]
        candidates.sort(key=lambda token: (-score(token), token))
        return candidates[:limit]


def tokenize(text: str, jieba) -> list[str]:
    result = []
    for token in jieba.cut(text, HMM=False):
        token = token.strip()
        if NUMBER_RE(token):
            result.append("<num>")
        elif TOKEN_RE(token):
            result.append(token.lower() if token.isascii() else token)
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--model", required=True, type=Path)
    parser.add_argument("--cases", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    import jieba

    jieba.initialize()
    vocabulary, ids = load_vocabulary(args.model / "vocab.tsv")
    model = Model(args.model)
    args.out.mkdir(parents=True, exist_ok=True)
    output_path = args.out / "predictions.tsv"
    with args.cases.open(encoding="utf-8-sig", newline="") as source, output_path.open(
        "w", encoding="utf-8", newline=""
    ) as output:
        reader = csv.DictReader(source, delimiter="\t")
        writer = csv.DictWriter(
            output,
            fieldnames=("case_id", "domain", "expected", "candidate", "score"),
            delimiter="\t",
            lineterminator="\n",
        )
        writer.writeheader()
        for row in reader:
            context = [ids.get(token, 0) for token in tokenize(row["context"], jieba)]
            for rank, candidate in enumerate(model.predict(context), start=1):
                writer.writerow(
                    {
                        "case_id": row["case_id"],
                        "domain": row["domain"],
                        "expected": row["expected"],
                        "candidate": vocabulary[candidate],
                        "score": 4 - rank,
                    }
                )
    print(output_path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
