#!/usr/bin/env python3
"""Compile a private reviewed entity list into a plaintext-free hash catalog."""

from __future__ import annotations

import argparse
import hashlib
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.release_content_policy import normalize_fragment

KINDS = {"character", "fictional-location"}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--input",
        required=True,
        type=Path,
        help="Local TSV: surface, kind, review_status",
    )
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()

    rows: set[tuple[str, int, str, str]] = set()
    for number, raw in enumerate(
        args.input.read_text(encoding="utf-8").splitlines(),
        1,
    ):
        line = raw.strip()
        if not line or line.startswith("#") or line.startswith("surface\t"):
            continue
        columns = line.split("\t")
        if len(columns) < 3:
            parser.error(f"invalid review row {number}")
        surface, kind, review_status = columns[:3]
        if review_status != "approved":
            continue
        if kind not in KINDS:
            parser.error(f"invalid entity kind at row {number}: {kind}")
        normalized = normalize_fragment(surface)
        if len(normalized) < 2:
            parser.error(f"restricted entity is too short at row {number}")
        rows.add(
            (
                hashlib.sha256(normalized.encode("utf-8")).hexdigest(),
                len(normalized),
                kind,
                review_status,
            )
        )
    if not rows:
        parser.error("no approved restricted entities")

    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("w", encoding="utf-8", newline="\n") as sink:
        sink.write("sha256\tnormalized_length\tkind\treview_status\n")
        for row in sorted(rows):
            sink.write("\t".join(str(value) for value in row) + "\n")
    print(f"compiled {len(rows)} restricted entity hash(es)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
