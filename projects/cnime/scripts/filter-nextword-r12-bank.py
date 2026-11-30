#!/usr/bin/env python3
"""Create the deterministic bank-query view of opened R12 candidates."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r5_frozen import sha256_file


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--input", type=Path, required=True)
    parser.add_argument("--aligned-manifest", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"R12 bank view already exists: {args.out}")
    manifest = json.loads(
        args.aligned_manifest.read_text(encoding="utf-8")
    )
    if (
        manifest.get("schema") != "cnime-nextword-r12-aligned-frozen-v1"
        or manifest.get("split") != "r12-frozen"
        or manifest.get("frozen_used_for_training") is not False
        or manifest.get("frozen_used_for_selection") is not False
        or manifest.get("frozen_used_for_calibration") is not False
        or manifest["output"]["sha256"] != sha256_file(args.input)
    ):
        raise ValueError("invalid R12 aligned manifest")
    args.out.mkdir(parents=True)
    output = args.out / "cases.jsonl"
    rows = 0
    with args.input.open(encoding="utf-8") as source, output.open(
        "w", encoding="utf-8", newline="\n"
    ) as sink:
        for line_number, raw in enumerate(source, 1):
            row = json.loads(raw)
            if (
                row.get("schema")
                != "cnime-nextword-r12-rust-batch-case-v1"
                or row.get("split") != "r12-frozen"
            ):
                raise ValueError(
                    f"{args.input}:{line_number}: invalid R12 case"
                )
            if row.get("domain") != "bank-query":
                continue
            sink.write(
                json.dumps(row, ensure_ascii=False, separators=(",", ":"))
                + "\n"
            )
            rows += 1
    if rows != 2048:
        raise ValueError(f"R12 bank view contains {rows} cases")
    result = {
        "schema": "cnime-nextword-r12-bank-view-v1",
        "milestone": "M0.8/Q1.5-R12-04",
        "split": "r12-frozen",
        "domain": "bank-query",
        "deterministic_filter_only": True,
        "used_for_training": False,
        "used_for_selection": False,
        "used_for_calibration": False,
        "cases": rows,
        "output": {
            "path": str(output.resolve()),
            "bytes": output.stat().st_size,
            "sha256": sha256_file(output),
        },
        "input": {
            "path": str(args.input.resolve()),
            "sha256": sha256_file(args.input),
        },
        "aligned_manifest": {
            "path": str(args.aligned_manifest.resolve()),
            "sha256": sha256_file(args.aligned_manifest),
        },
    }
    (args.out / "manifest.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(result, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
