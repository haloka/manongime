#!/usr/bin/env python3
"""Run the local n-gram package on small next-word protocol cases."""

from __future__ import annotations

import argparse
import csv
import re
import struct
from pathlib import Path


TOKEN_RE = re.compile(r"[A-Za-z0-9]+|[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff]+").fullmatch
NUMBER_RE = re.compile(r"[0-9]+(?:[.][0-9]+)?").fullmatch
ORDER_MAGIC = b"CNIMEOG1"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Score protocol cases with a CNIME n-gram model.")
    parser.add_argument("--model", required=True, type=Path)
    parser.add_argument("--cases", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--max-order", default=5, type=int)
    return parser.parse_args()


def load_vocabulary(path: Path) -> tuple[list[str], dict[str, int]]:
    tokens: list[str] = []
    with path.open("r", encoding="utf-8", newline="") as handle:
        reader = csv.DictReader(handle, delimiter="\t")
        for row in reader:
            identifier = int(row["id"])
            if identifier != len(tokens):
                raise ValueError("vocabulary IDs are not contiguous")
            tokens.append(row["token"])
    return tokens, {token: identifier for identifier, token in enumerate(tokens)}


def read_u32(handle) -> int:
    data = handle.read(4)
    if len(data) != 4:
        raise ValueError("truncated order section")
    return struct.unpack("<I", data)[0]


def read_u64(handle) -> int:
    data = handle.read(8)
    if len(data) != 8:
        raise ValueError("truncated order section")
    return struct.unpack("<Q", data)[0]


def load_section(path: Path) -> dict[tuple[int, ...], list[int]]:
    records: dict[tuple[int, ...], list[int]] = {}
    with path.open("rb") as handle:
        if handle.read(8) != ORDER_MAGIC:
            raise ValueError(f"bad order magic: {path}")
        version = read_u32(handle)
        order = read_u32(handle)
        _top_k = read_u32(handle)
        _reserved = read_u32(handle)
        contexts = read_u64(handle)
        _successors = read_u64(handle)
        if version != 1 or not 1 <= order <= 5:
            raise ValueError(f"unsupported order section: {path}")
        for _ in range(contexts):
            context = tuple(read_u32(handle) for _ in range(order - 1))
            successor_count = read_u32(handle)
            successors = []
            for _ in range(successor_count):
                successors.append(read_u32(handle))
                _count = read_u32(handle)
            records[context] = successors
        if handle.read(1):
            raise ValueError(f"trailing bytes in order section: {path}")
    return records


def tokenize(text: str, jieba) -> list[str]:
    result: list[str] = []
    for token in jieba.cut(text, HMM=False):
        token = token.strip()
        if NUMBER_RE(token):
            result.append("<num>")
        elif TOKEN_RE(token):
            result.append(token.lower() if token.isascii() else token)
    return result


def predict(context: list[int], sections: list[dict[tuple[int, ...], list[int]]]) -> list[int]:
    result: list[int] = []
    for order in range(len(sections), 0, -1):
        context_length = order - 1
        if context_length > len(context):
            continue
        key = tuple(context[-context_length:]) if context_length else ()
        for token in sections[order - 1].get(key, []):
            if token > 2 and token not in result:
                result.append(token)
                if len(result) == 3:
                    return result
    return result


def main() -> int:
    args = parse_args()
    if not 1 <= args.max_order <= 5:
        raise ValueError("max-order must be 1..=5")
    try:
        import jieba
    except ImportError as error:
        raise RuntimeError("jieba==0.42.1 is required") from error
    jieba.initialize()

    model = args.model.resolve(strict=True)
    vocabulary, ids = load_vocabulary(model / "vocab.tsv")
    sections = [load_section(model / f"order-{order}.bin") for order in range(1, args.max_order + 1)]
    args.out.mkdir(parents=True, exist_ok=True)
    predictions_path = args.out / "predictions.tsv"

    with args.cases.open("r", encoding="utf-8-sig", newline="") as input_handle, predictions_path.open(
        "w", encoding="utf-8", newline=""
    ) as output_handle:
        reader = csv.DictReader(input_handle, delimiter="\t")
        writer = csv.DictWriter(
            output_handle,
            fieldnames=("case_id", "domain", "expected", "candidate", "score"),
            delimiter="\t",
            lineterminator="\n",
        )
        writer.writeheader()
        for row in reader:
            context_tokens = tokenize(row["context"], jieba)
            context_ids = [ids.get(token, 0) for token in context_tokens]
            candidates = predict(context_ids, sections)
            for rank, candidate_id in enumerate(candidates, start=1):
                writer.writerow(
                    {
                        "case_id": row["case_id"],
                        "domain": row["domain"],
                        "expected": row["expected"],
                        "candidate": vocabulary[candidate_id],
                        "score": 4 - rank,
                    }
                )
    print(predictions_path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
