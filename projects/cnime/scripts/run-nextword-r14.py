#!/usr/bin/env python3
"""Seal, open once, evaluate and close the R14 untouched frozen set."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r13_recall import read_json
from cnime_train.r14_frozen import (
    build_source_lock,
    close_confirmation,
    evaluate_once,
    open_frozen,
    seal_frozen,
)

PROTOCOL = ROOT / "experiments" / "nextword-r14" / "protocol.lock.json"
SOURCE_LOCK = (
    ROOT / "experiments" / "nextword-r14" / "sources.lock.json"
)
RUN = ROOT / "data-local" / "runs" / "nextword-r14"


def active_cases(asset_id: str) -> Path:
    active = read_json(ROOT / "data-local" / "active-assets.json")
    matches = [
        row for row in active["assets"] if row["asset_id"] == asset_id
    ]
    if len(matches) != 1:
        raise ValueError(f"active asset not unique: {asset_id}")
    return (
        ROOT
        / "data-local"
        / "datasets"
        / asset_id
        / str(matches[0]["content_id"])
        / "files"
        / "cases.jsonl"
    ).resolve(strict=True)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "command",
        choices=("lock-sources", "seal", "open", "evaluate", "close"),
    )
    args = parser.parse_args()
    if args.command == "lock-sources":
        report = build_source_lock(
            PROTOCOL,
            ROOT / "data-local",
            SOURCE_LOCK,
            project_root=ROOT,
        )
    elif args.command == "seal":
        report = seal_frozen(
            PROTOCOL,
            SOURCE_LOCK,
            ROOT
            / "data-local"
            / "runs"
            / "nextword-r13"
            / "inventory"
            / "inventory.sqlite",
            [
                active_cases("general-regression-validation"),
                active_cases("bank-regression-validation"),
                active_cases("atec-regression-validation"),
                (
                    ROOT
                    / "data-local"
                    / "runs"
                    / "nextword-r13"
                    / "validation"
                    / "cases.jsonl"
                ).resolve(strict=True),
                (
                    ROOT
                    / "data-local"
                    / "runs"
                    / "nextword-r13-backoff"
                    / "validation"
                    / "cases.jsonl"
                ).resolve(strict=True),
            ],
            (
                ROOT
                / "data-local"
                / "evidence"
                / "r12-frozen-seal"
                / "49400557F61F1600B740C9DEFB3807BDE2B73C35011294B410FFD580D4499BF8"
                / "files"
                / "seal.manifest.json"
            ).resolve(strict=True),
            RUN / "sealed" / "cases.jsonl",
            RUN / "sealed" / "manifest.json",
            project_root=ROOT,
        )
    elif args.command == "open":
        report = open_frozen(
            PROTOCOL,
            SOURCE_LOCK,
            RUN / "sealed" / "manifest.json",
            RUN / "sealed" / "cases.jsonl",
            RUN / "opened" / "cases.jsonl",
            RUN / "open-receipt.json",
            project_root=ROOT,
        )
    elif args.command == "evaluate":
        report = evaluate_once(
            PROTOCOL,
            RUN / "open-receipt.json",
            ROOT / "target" / "release" / "cnime-phrase-index.exe",
            ROOT
            / "artifacts"
            / "quality"
            / "accuracy-association-v5"
            / "q1.5-r10-financial-min2-d64-c2-8-v1"
            / "parity.jsonl",
            RUN / "rust-evaluation.json",
            RUN / "runtime-parity.json",
            project_root=ROOT,
        )
    else:
        report = close_confirmation(
            PROTOCOL,
            RUN / "open-receipt.json",
            RUN / "rust-evaluation.json",
            RUN / "runtime-parity.json",
            ROOT
            / "experiments"
            / "nextword-r14"
            / "confirmation.json",
            project_root=ROOT,
        )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
