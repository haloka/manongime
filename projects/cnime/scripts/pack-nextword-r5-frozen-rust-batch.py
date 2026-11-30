#!/usr/bin/env python3
"""Open the R5 seal once and pack its retrieval-only Rust evaluation session."""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r5_frozen import authorize_frozen_read


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--frozen-manifest", type=Path, required=True)
    parser.add_argument("--gate", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--receipt", type=Path, required=True)
    args = parser.parse_args()
    consumed = args.gate.with_suffix(args.gate.suffix + ".consumed")
    if consumed.exists():
        parser.error(f"one-shot frozen gate is already consumed: {consumed}")
    for output in (args.out, args.receipt):
        if output.exists():
            parser.error(f"one-shot frozen output already exists: {output}")
    manifest = authorize_frozen_read(args.frozen_manifest, args.gate)
    cases_path = Path(str(manifest["cases"]["path"]))
    args.out.parent.mkdir(parents=True, exist_ok=True)
    count = 0
    with cases_path.open(encoding="utf-8") as source, args.out.open(
        "w", encoding="utf-8", newline="\n"
    ) as sink:
        for line_number, raw in enumerate(source, 1):
            case = json.loads(raw)
            if case.get("split") != "r5-frozen":
                raise ValueError(
                    f"{cases_path}:{line_number}: invalid frozen split"
                )
            sink.write(
                json.dumps(
                    {
                        "schema": "cnime-nextword-r5-rust-batch-case-v1",
                        "case_id": case["case_id"],
                        "split": "r5-frozen",
                        "domain": case["domain"],
                        "context_tokens": case["context_tokens"],
                        "gold": case["gold"],
                        "baseline": [],
                        "hybrid": [],
                    },
                    ensure_ascii=False,
                    separators=(",", ":"),
                )
                + "\n"
            )
            count += 1
    if count != int(manifest["cases"]["count"]):
        raise ValueError("R5 frozen case count changed after sealing")
    receipt = {
        "schema": "cnime-nextword-r5-frozen-open-receipt-v1",
        "milestone": "M0.8/Q1.5-R5-04",
        "evaluation_session": "retrieval-only-r4-vs-r5",
        "opened_once": True,
        "opened_after_validation_and_resource_gates": True,
        "used_for_selection": False,
        "frozen_manifest_sha256": sha256_file(args.frozen_manifest),
        "gate_sha256": sha256_file(args.gate),
        "cases": count,
        "batch": {
            "path": str(args.out.resolve()),
            "bytes": args.out.stat().st_size,
            "sha256": sha256_file(args.out),
        },
        "external_candidate_policy": (
            "empty baseline/hybrid; isolates compact train-only retrieval "
            "generalization for paired R4-vs-R5 comparison"
        ),
    }
    args.receipt.write_text(
        json.dumps(receipt, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    consumed.write_text(
        json.dumps(
            {
                "schema": "cnime-nextword-r5-frozen-gate-consumed-v1",
                "receipt_sha256": sha256_file(args.receipt),
                "batch_sha256": sha256_file(args.out),
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    print(json.dumps(receipt, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
