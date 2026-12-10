#!/usr/bin/env python3
"""Build the ASCII-token adjacency table used to rank pinyin next to explicit ASCII (docs/114).

For every Latin-letter token in the simplified general training text, count the Han character
immediately before and after it. Arabic digits and Chinese numerals form one class `#`, so
`16GB` teaches that `几十GB` is likely. Each kept character carries its pointwise mutual
information with the token, ln P(c | next to token) - ln P(c), with additive smoothing. Only
aggregate counts leave the corpus.
"""

from __future__ import annotations

import argparse
import collections
import hashlib
import json
import math
import re
from pathlib import Path


NUMERALS = frozenset("0123456789〇零一二三四五六七八九十百千万亿两几")
NUMERAL_CLASS = "#"
LATIN_RUN = re.compile(r"[A-Za-z]+")
SMOOTHING = 10.0
MIN_TOKEN_OCCURRENCES = 30
MIN_CHARACTER_OCCURRENCES = 2
MAX_CHARACTERS_PER_SIDE = 48
MAX_TOKEN_BYTES = 16


def is_han(character: str) -> bool:
    return "㐀" <= character <= "䶿" or "一" <= character <= "鿿"


def unit(character: str) -> str | None:
    if character in NUMERALS:
        return NUMERAL_CLASS
    return character if is_han(character) else None


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest().upper()


def count(corpus: Path):
    background = collections.Counter()
    sides = {"L": collections.defaultdict(collections.Counter), "R": collections.defaultdict(collections.Counter)}
    with corpus.open("r", encoding="utf-8", errors="replace") as source:
        for line in source:
            text = line.rstrip("\n").replace(" ", "")
            for character in text:
                value = unit(character)
                if value is not None:
                    background[value] += 1
            for match in LATIN_RUN.finditer(text):
                key = match.group(0).lower()
                if len(key) > MAX_TOKEN_BYTES:
                    continue
                if match.start() > 0 and (value := unit(text[match.start() - 1])) is not None:
                    sides["L"][key][value] += 1
                if match.end() < len(text) and (value := unit(text[match.end()])) is not None:
                    sides["R"][key][value] += 1
    return background, sides


def table_rows(background, sides):
    total = sum(background.values())
    rows = []
    for side in ("L", "R"):
        for key in sorted(sides[side]):
            counts = sides[side][key]
            occurrences = sum(counts.values())
            if occurrences < MIN_TOKEN_OCCURRENCES:
                continue
            kept = []
            for character, observed in counts.most_common(MAX_CHARACTERS_PER_SIDE):
                if observed < MIN_CHARACTER_OCCURRENCES:
                    break
                prior = background[character] / total
                pmi = math.log((observed + SMOOTHING * prior) / (occurrences + SMOOTHING)) - math.log(prior)
                kept.append(f"{character}:{round(pmi * 100)}")
            if kept:
                rows.append(f"{key}\t{side}\t{occurrences}\t{','.join(kept)}")
    return rows


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True, help="general-train-tokenized-t2s train.tokens.txt")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    background, sides = count(args.corpus)
    rows = table_rows(background, sides)
    header = [
        "# cnime-ascii-adjacency-v1",
        f"# corpus-sha256 {sha256(args.corpus)}; aggregate counts only; built by scripts/build-ascii-adjacency.py",
        f"# smoothing {SMOOTHING:g}; numeral class {NUMERAL_CLASS}; pmi in hundredths of a nat",
        "# key<TAB>side(L=before token,R=after token)<TAB>occurrences<TAB>character:pmi,...",
    ]
    args.out.write_text("\n".join(header + rows) + "\n", encoding="utf-8", newline="\n")
    if args.report:
        report = {
            "corpus": str(args.corpus),
            "rows": len(rows),
            "tokens_left": sum(1 for row in rows if row.split("\t")[1] == "L"),
            "tokens_right": sum(1 for row in rows if row.split("\t")[1] == "R"),
            "background_units": sum(background.values()),
            "output_bytes": args.out.stat().st_size,
            "output_sha256": sha256(args.out),
        }
        args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
