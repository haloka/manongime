#!/usr/bin/env python3
"""Tokenize prepared Chinese corpus files for deterministic n-gram training."""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import os
import re
import sys
from datetime import datetime, timezone
from pathlib import Path


TOKEN_RE = re.compile(r"[A-Za-z0-9]+|[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff]+").fullmatch
NUMBER_RE = re.compile(r"[0-9]+(?:[.][0-9]+)?").fullmatch


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Jieba-tokenize prepared corpus splits.")
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--hmm", action="store_true", help="Enable Jieba HMM discovery")
    parser.add_argument(
        "--user-dictionary",
        type=Path,
        help="Optional CNIME TSV (term, pinyin, weight) added before tokenization",
    )
    return parser.parse_args()


def tokenized_content_id(
    prepared_content_id: str,
    tokenizer_version: str,
    hmm: bool,
    reports: dict[str, dict[str, object]],
    user_dictionary_sha256: str | None = None,
) -> str:
    digest = hashlib.sha256(b"cnime-tokenized-corpus-v1\0")
    digest.update(prepared_content_id.encode("ascii"))
    digest.update(b"\0jieba\0")
    digest.update(tokenizer_version.encode("ascii"))
    digest.update(b"\0hmm=" + (b"true" if hmm else b"false"))
    digest.update(b"\0user-dictionary=")
    digest.update(
        user_dictionary_sha256.encode("ascii")
        if user_dictionary_sha256 is not None
        else b"none"
    )
    for split in ("train", "validation", "test"):
        digest.update(b"\0")
        digest.update(split.encode("ascii"))
        digest.update(bytes.fromhex(str(reports[split]["sha256"])))
    return digest.hexdigest().upper()


def read_user_dictionary(path: Path) -> list[tuple[str, int]]:
    with path.open(encoding="utf-8", newline="") as source:
        rows = list(csv.DictReader(source, delimiter="\t"))
    values: list[tuple[str, int]] = []
    seen: set[str] = set()
    for row in rows:
        term = (row.get("term") or "").strip()
        if not TOKEN_RE(term) or term.isascii():
            raise ValueError(f"invalid user dictionary term: {term!r}")
        if term in seen:
            raise ValueError(f"duplicate user dictionary term: {term}")
        seen.add(term)
        weight = int(row.get("weight") or "1")
        if weight <= 0:
            raise ValueError(f"invalid user dictionary weight for {term}: {weight}")
        values.append((term, weight))
    if not values:
        raise ValueError("user dictionary is empty")
    return values


def main() -> int:
    args = parse_args()
    try:
        import jieba
    except ImportError as error:
        raise RuntimeError("jieba==0.42.1 is required for tokenization") from error

    source = args.source.resolve(strict=True)
    prepared_report_path = source / "prepared-corpus.json"
    prepared = json.loads(prepared_report_path.read_text(encoding="utf-8"))
    output = args.out.resolve()
    output.mkdir(parents=True, exist_ok=True)
    reports: dict[str, dict[str, object]] = {}

    # Initializing once avoids counting dictionary loading in each split.
    jieba.initialize()
    user_dictionary = None
    if args.user_dictionary is not None:
        dictionary_path = args.user_dictionary.resolve(strict=True)
        dictionary_hash = hashlib.sha256(dictionary_path.read_bytes()).hexdigest().upper()
        dictionary_values = read_user_dictionary(dictionary_path)
        for term, weight in dictionary_values:
            jieba.add_word(term, freq=weight)
        user_dictionary = {
            "path": str(dictionary_path),
            "sha256": dictionary_hash,
            "entries": len(dictionary_values),
        }
    for split in ("train", "validation", "test"):
        input_path = source / f"{split}.txt"
        expected_hash = prepared["splits"][split]["sha256"]
        if hashlib.sha256(input_path.read_bytes()).hexdigest() != expected_hash:
            raise ValueError(f"prepared split hash mismatch: {split}")

        temp_path = output / f"{split}.tokens.txt.tmp"
        final_path = output / f"{split}.tokens.txt"
        output_hash = hashlib.sha256()
        sentences = 0
        tokens = 0
        unknown_pieces = 0
        bytes_written = 0
        with input_path.open("r", encoding="utf-8", newline="") as reader, temp_path.open(
            "w", encoding="utf-8", newline="\n"
        ) as writer:
            for line_number, line in enumerate(reader, start=1):
                result: list[str] = []
                for token in jieba.cut(line.strip(), HMM=args.hmm):
                    token = token.strip()
                    if not token:
                        continue
                    if NUMBER_RE(token):
                        result.append("<num>")
                    elif TOKEN_RE(token):
                        result.append(token.lower() if token.isascii() else token)
                    else:
                        unknown_pieces += 1
                if not result:
                    continue
                encoded = (" ".join(result) + "\n").encode("utf-8")
                writer.write(encoded.decode("utf-8"))
                output_hash.update(encoded)
                sentences += 1
                tokens += len(result)
                bytes_written += len(encoded)
                if line_number % 500_000 == 0:
                    print(f"{split}: {line_number} input lines", file=sys.stderr)
        os.replace(temp_path, final_path)
        reports[split] = {
            "input": str(input_path),
            "output": str(final_path),
            "sentences": sentences,
            "tokens": tokens,
            "discarded_non_token_pieces": unknown_pieces,
            "bytes": bytes_written,
            "sha256": output_hash.hexdigest(),
        }
        print(f"{split}: sentences={sentences} tokens={tokens}", file=sys.stderr)

    prepared_content_id = str(prepared.get("prepared_content_id") or "")
    if len(prepared_content_id) != 64:
        raise ValueError("prepared corpus is missing a valid prepared_content_id")
    tokenizer_version = getattr(jieba, "__version__", "unknown")
    report = {
        "schema_version": 1,
        "generated_at_utc": datetime.now(timezone.utc).isoformat(),
        "source_content_id": prepared["source_content_id"],
        "prepared_content_id": prepared_content_id,
        "prepared_corpus_sha256": hashlib.sha256(prepared_report_path.read_bytes()).hexdigest(),
        "tokenizer": "jieba",
        "tokenizer_version": tokenizer_version,
        "tokenizer_path": str(Path(jieba.__file__).resolve()),
        "hmm": args.hmm,
        "user_dictionary": user_dictionary,
        "number_normalization": "ASCII number token to <num>",
        "splits": reports,
    }
    report["tokenized_content_id"] = tokenized_content_id(
        prepared_content_id,
        tokenizer_version,
        args.hmm,
        reports,
        user_dictionary["sha256"] if user_dictionary is not None else None,
    )
    (output / "tokenized-corpus.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
