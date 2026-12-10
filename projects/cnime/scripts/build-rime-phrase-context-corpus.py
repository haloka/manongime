#!/usr/bin/env python3
"""Build character-boundary training text from a Rime phrase dictionary.

The output contains only the final three Han characters of each accepted phrase,
space separated. cnime-dataset then learns the final one or two character choices
from real dictionary phrases without copying test cases into source code.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
from pathlib import Path


HAN = re.compile(r"^[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff]+$")


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--minimum-weight", type=float, default=100.0)
    parser.add_argument("--maximum-phrase-chars", type=int, default=8)
    parser.add_argument("--skip-phrases", type=int, default=0)
    parser.add_argument("--limit-phrases", type=int, default=0)
    return parser.parse_args()


def main() -> None:
    args = arguments()
    source = args.source.resolve()
    output = args.out.resolve()
    if not source.is_file():
        raise FileNotFoundError(source)
    if (
        args.minimum_weight < 0
        or not 2 <= args.maximum_phrase_chars <= 16
        or args.skip_phrases < 0
        or args.limit_phrases < 0
    ):
        raise ValueError("invalid phrase-context corpus bounds")

    accepted: dict[str, float] = {}
    scanned = 0
    with source.open("r", encoding="utf-8-sig") as rows:
        for raw in rows:
            line = raw.strip()
            if not line or line.startswith("#") or line.startswith("---"):
                continue
            fields = line.split("\t")
            if len(fields) < 3:
                continue
            scanned += 1
            term = fields[0].strip()
            syllables = fields[1].split()
            try:
                weight = float(fields[2])
            except ValueError:
                continue
            characters = list(term)
            if (
                weight < args.minimum_weight
                or not 2 <= len(characters) <= args.maximum_phrase_chars
                or len(syllables) != len(characters)
                or not HAN.fullmatch(term)
            ):
                continue
            accepted[term] = max(weight, accepted.get(term, 0.0))

    # Frequency-first ordering gives a bounded training run the strongest phrase
    # evidence; the term tie-break keeps output deterministic across machines.
    ordered = sorted(accepted.items(), key=lambda item: (-item[1], item[0]))
    selected = ordered[args.skip_phrases :]
    if args.limit_phrases:
        selected = selected[: args.limit_phrases]
    output.parent.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256()
    with output.open("w", encoding="utf-8", newline="\n") as target:
        for term, _weight in selected:
            line = " ".join(list(term)[-3:]) + "\n"
            target.write(line)
            digest.update(line.encode("utf-8"))

    receipt = {
        "schema": "cnime-rime-phrase-context-corpus-v1",
        "source": str(source),
        "source_sha256": hashlib.sha256(source.read_bytes()).hexdigest().upper(),
        "output": str(output),
        "output_sha256": digest.hexdigest().upper(),
        "scanned_rows": scanned,
        "accepted_phrases": len(ordered),
        "emitted_phrases": len(selected),
        "skip_phrases": args.skip_phrases,
        "limit_phrases": args.limit_phrases,
        "minimum_weight": args.minimum_weight,
        "maximum_phrase_chars": args.maximum_phrase_chars,
        "payload": "final-three-character training boundaries only",
    }
    output.with_suffix(".receipt.json").write_text(
        json.dumps(receipt, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(json.dumps(receipt, ensure_ascii=False))


if __name__ == "__main__":
    main()
