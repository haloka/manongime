#!/usr/bin/env python3
"""Audit Rime rows whose code is derived from the active single-character table."""

from __future__ import annotations

import argparse
import collections
import hashlib
import json
import math
from pathlib import Path


def active_files(main: Path) -> list[Path]:
    values = [main.resolve()]
    in_imports = False
    for raw in main.read_text(encoding="utf-8").split("\n"):
        raw = raw.removesuffix("\r")
        stripped = raw.strip()
        if stripped == "...":
            break
        if stripped == "import_tables:":
            in_imports = True
            continue
        if in_imports and not raw.startswith((" ", "\t")):
            in_imports = False
        if not in_imports or not stripped.startswith("- "):
            continue
        relative = stripped[2:].split("#", 1)[0].strip()
        if not relative:
            continue
        path = main.parent / relative
        if not path.suffix:
            path = path.with_suffix(".dict.yaml")
        values.append(path.resolve(strict=True))
    return sorted(set(values))


def body_rows(path: Path):
    in_body = False
    for line_number, raw in enumerate(
        path.read_text(encoding="utf-8").split("\n"), start=1
    ):
        raw = raw.removesuffix("\r")
        if not in_body:
            in_body = raw.strip() == "..."
            continue
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        yield line_number, raw.split("\t")


def numeric(value: str) -> bool:
    try:
        parsed = float(value.strip().removesuffix("%"))
        return math.isfinite(parsed) and parsed >= 0.0
    except ValueError:
        return False


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest().upper()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    files = active_files(source)

    readings: dict[str, list[tuple[float, str]]] = collections.defaultdict(list)
    for path in files:
        for _, fields in body_rows(path):
            if len(fields) < 2 or not fields[1].strip() or numeric(fields[1]):
                continue
            term = fields[0].strip()
            syllables = fields[1].strip().split()
            if len(term) == 1 and len(syllables) == 1:
                weight = 100.0
                if len(fields) >= 3 and fields[2].strip() and numeric(fields[2]):
                    weight = float(fields[2].strip().removesuffix("%"))
                readings[term].append((weight, syllables[0]))

    primary: dict[str, str] = {}
    ambiguous = set()
    for char, values in readings.items():
        values.sort(key=lambda row: (-row[0], row[1]))
        primary[char] = values[0][1]
        if len({pinyin for _, pinyin in values}) > 1:
            ambiguous.add(char)

    missing_by_file: dict[str, int] = collections.Counter()
    length_counts: dict[int, int] = collections.Counter()
    unknown_chars: dict[str, int] = collections.Counter()
    totals = collections.Counter()
    examples: list[dict[str, object]] = []
    for path in files:
        relative = path.relative_to(source.parent).as_posix()
        for line_number, fields in body_rows(path):
            totals["rows"] += 1
            if len(fields) >= 2 and fields[1].strip() and not numeric(fields[1]):
                totals["explicit"] += 1
                continue
            term = fields[0].strip()
            totals["missing"] += 1
            missing_by_file[relative] += 1
            length_counts[len(term)] += 1
            unknown = sorted({char for char in term if char not in primary})
            polyphonic = sorted({char for char in term if char in ambiguous})
            if unknown:
                totals["unrecoverable_unknown_character"] += 1
                unknown_chars.update(unknown)
            else:
                totals["recoverable_primary_reading"] += 1
                if polyphonic:
                    totals["contains_ambiguous_character"] += 1
                else:
                    totals["strictly_monophonic"] += 1
            if len(examples) < 24 and (unknown or polyphonic):
                examples.append(
                    {
                        "file": relative,
                        "line": line_number,
                        "term": term,
                        "unknown": unknown,
                        "ambiguous": polyphonic,
                    }
                )

    report = {
        "schema": "cnime-rime-missing-pinyin-audit-v1",
        "source": str(source),
        "files": [
            {
                "path": path.relative_to(source.parent).as_posix(),
                "bytes": path.stat().st_size,
                "sha256": sha256(path),
            }
            for path in files
        ],
        "single_character_readings": {
            "characters": len(primary),
            "ambiguous_characters": len(ambiguous),
        },
        "totals": dict(sorted(totals.items())),
        "missing_by_file": dict(sorted(missing_by_file.items())),
        "missing_term_characters": {
            str(length): count for length, count in sorted(length_counts.items())
        },
        "top_unknown_characters": unknown_chars.most_common(64),
        "review_examples": examples,
        "policy": (
            "Use the highest-weight active single-character reading only for source families "
            "whose upstream contract forbids unresolved polyphonic terms; reject unknown chars."
        ),
    }
    text = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(text, encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
