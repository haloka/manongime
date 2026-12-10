#!/usr/bin/env python3
"""Remove later-split local ranking fingerprints without rebuilding candidates."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path


def fingerprint(value: dict[str, object]) -> tuple[str, str, str, str]:
    return (
        str(value["domain"]),
        str(value["context"]),
        str(value["pinyin"]),
        str(value["target"]),
    )


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--input", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    rows = [
        json.loads(raw)
        for raw in args.input.read_text(encoding="utf-8").splitlines()
        if raw.strip()
    ]
    train_fingerprints = {
        fingerprint(row)
        for row in rows
        if str(row["split"]) == "train"
    }
    kept = []
    removed = []
    for row in rows:
        if (
            str(row["split"]) != "train"
            and fingerprint(row) in train_fingerprints
        ):
            removed.append(str(row["case_id"]))
        else:
            kept.append(row)
    args.out.mkdir(parents=True)
    output = args.out / "cases.jsonl"
    with output.open("w", encoding="utf-8", newline="\n") as sink:
        for row in kept:
            sink.write(json.dumps(row, ensure_ascii=False) + "\n")
    manifest = {
        "schema": "cnime-ranking-split-overlap-filter-v1",
        "input": str(args.input.resolve()),
        "input_sha256": sha256_file(args.input),
        "rows_input": len(rows),
        "rows_output": len(kept),
        "validation_rows_removed": len(removed),
        "removed_case_ids": removed,
        "output": str(output.resolve()),
        "bytes": output.stat().st_size,
        "sha256": sha256_file(output),
        "test_read": False,
    }
    (args.out / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(manifest, ensure_ascii=False), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
