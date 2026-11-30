#!/usr/bin/env python3
"""Pack aligned validation inputs for the end-to-end Rust batch evaluator."""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.hybrid_pool import load_hybrid_rows
from cnime_train.phrase_retrieval import (
    load_baseline_tsv,
    load_gold,
    stable_hash,
)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--multi-baseline", type=Path, required=True)
    parser.add_argument("--hybrid", type=Path, required=True)
    parser.add_argument("--maximum-cases", type=int, default=256)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    args = parser.parse_args()
    for output in (args.out, args.manifest):
        if output.exists():
            parser.error(f"output already exists: {output}")
    cases = sorted(
        load_gold(args.cases),
        key=lambda case: (
            stable_hash(str(case["case_id"])),
            str(case["case_id"]),
        ),
    )[: args.maximum_cases]
    splits = {str(case["split"]) for case in cases}
    if splits != {"validation"}:
        raise ValueError("R5 Rust batch pack accepts validation only")
    case_ids = {str(case["case_id"]) for case in cases}
    baselines = load_baseline_tsv(args.baseline, case_ids)
    multi = load_baseline_tsv(
        args.multi_baseline, case_ids, "ngram_multi"
    )
    for case_id, values in multi.items():
        baselines.setdefault(case_id, []).extend(values)
    hybrid = load_hybrid_rows(args.hybrid, case_ids=case_ids)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("w", encoding="utf-8", newline="\n") as sink:
        for case in cases:
            case_id = str(case["case_id"])
            sink.write(
                json.dumps(
                    {
                        "schema": "cnime-nextword-r5-rust-batch-case-v1",
                        "case_id": case_id,
                        "split": "validation",
                        "domain": case["domain"],
                        "context_tokens": case["context_tokens"],
                        "gold": case["gold"],
                        "baseline": baselines.get(case_id, ()),
                        "hybrid": hybrid[case_id]["candidates"],
                    },
                    ensure_ascii=False,
                    separators=(",", ":"),
                )
                + "\n"
            )
    manifest = {
        "schema": "cnime-nextword-r5-rust-batch-pack-v1",
        "milestone": "M0.8/Q1.5-R5-03",
        "split": "validation",
        "test_read": False,
        "new_frozen_read": False,
        "cases": len(cases),
        "output": {
            "path": str(args.out.resolve()),
            "bytes": args.out.stat().st_size,
            "sha256": sha256_file(args.out),
        },
        "inputs": {
            name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
            for name, path in (
                ("cases", args.cases),
                ("baseline", args.baseline),
                ("multi_baseline", args.multi_baseline),
                ("hybrid", args.hybrid),
            )
        },
    }
    args.manifest.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(manifest, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
