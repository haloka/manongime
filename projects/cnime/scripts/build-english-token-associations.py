#!/usr/bin/env python3
"""Build a compact English-token to Chinese-boundary association table from ECDICT."""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import re
from datetime import datetime, timezone
from pathlib import Path


CHINESE_RUN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff]{2,12}")


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest().upper()


def load_eligible_tokens(path: Path) -> set[str]:
    tokens: set[str] = set()
    with path.open("r", encoding="utf-8-sig", newline="") as source:
        for line in source:
            if not line.strip() or line.startswith("#"):
                continue
            fields = line.rstrip("\r\n").split("\t")
            if len(fields) != 5:
                raise ValueError(f"invalid token row: {line!r}")
            key, _surface, tier, priority, _source = fields
            if tier != "core" or int(priority) >= 60:
                tokens.add(key)
    return tokens


def build_associations(ecdict: Path, eligible: set[str]) -> list[tuple[str, str, int]]:
    output: dict[tuple[str, str], int] = {}
    with ecdict.open("r", encoding="utf-8-sig", newline="") as source:
        reader = csv.DictReader(source)
        required = {"word", "translation"}
        if reader.fieldnames is None or not required.issubset(reader.fieldnames):
            raise ValueError("ECDICT CSV does not contain word and translation columns")
        for row in reader:
            key = (row.get("word") or "").strip().lower()
            if key not in eligible:
                continue
            translation = row.get("translation") or ""
            rank = 0
            for phrase in CHINESE_RUN.findall(translation):
                normalized = phrase.strip()
                if len(normalized) < 2:
                    continue
                rank += 1
                identity = (key, normalized)
                output[identity] = min(output.get(identity, rank), rank)
    return sorted(
        ((key, phrase, rank) for (key, phrase), rank in output.items()),
        key=lambda row: (row[0], row[2], row[1]),
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--tokens", required=True, type=Path)
    parser.add_argument("--ecdict", required=True, type=Path)
    parser.add_argument("--ecdict-commit", required=True)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--manifest", required=True, type=Path)
    args = parser.parse_args()

    tokens = args.tokens.resolve(strict=True)
    ecdict = args.ecdict.resolve(strict=True)
    if not re.fullmatch(r"[0-9a-fA-F]{40}", args.ecdict_commit):
        raise ValueError("ecdict commit must be a 40-character SHA")
    eligible = load_eligible_tokens(tokens)
    associations = build_associations(ecdict, eligible)

    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("w", encoding="utf-8", newline="\n") as target:
        target.write("# cnime-english-token-association-v1\n")
        target.write("# key<TAB>chinese_phrase<TAB>rank\n")
        for key, phrase, rank in associations:
            target.write(f"{key}\t{phrase}\t{rank}\n")

    manifest = {
        "schema": "cnime-english-token-association-source-v1",
        "generated_utc": datetime.now(timezone.utc).isoformat(),
        "token_lexicon": {
            "path": "assets/lexicon/cnime-english-tokens.tsv",
            "sha256": sha256(tokens),
            "eligible_tokens": len(eligible),
        },
        "ecdict": {
            "repository": "https://github.com/skywind3000/ECDICT",
            "commit": args.ecdict_commit.lower(),
            "path": "ecdict.csv",
            "sha256": sha256(ecdict),
        },
        "output": {
            "path": "assets/lexicon/cnime-english-token-associations.tsv",
            "rows": len(associations),
            "sha256": sha256(args.output),
        },
    }
    args.manifest.parent.mkdir(parents=True, exist_ok=True)
    args.manifest.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(json.dumps({"status": "passed", **manifest["output"]}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
