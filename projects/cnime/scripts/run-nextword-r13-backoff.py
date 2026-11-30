#!/usr/bin/env python3
"""Seal the fresh R13.1 backoff validation boundary."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r13_backoff import (
    build_source_lock,
    build_validation,
    select_backoff_grid,
)
from cnime_train.r13_recall import read_json

PROTOCOL = ROOT / "experiments" / "nextword-r13" / "backoff-protocol.lock.json"
SOURCE_LOCK = ROOT / "experiments" / "nextword-r13" / "backoff-sources.lock.json"
RUN = ROOT / "data-local" / "runs" / "nextword-r13-backoff"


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
        choices=(
            "lock-sources",
            "build-validation",
            "select",
            "all",
        ),
    )
    args = parser.parse_args()
    commands = (
        ("lock-sources", "build-validation", "select")
        if args.command == "all"
        else (args.command,)
    )
    report = {}
    for command in commands:
        if command == "lock-sources":
            report = build_source_lock(
                PROTOCOL,
                ROOT / "data-local",
                SOURCE_LOCK,
                project_root=ROOT,
            )
        elif command == "build-validation":
            report = build_validation(
                PROTOCOL,
                SOURCE_LOCK,
                ROOT
                / "data-local"
                / "runs"
                / "nextword-r13"
                / "inventory"
                / "train.text-sha256.txt",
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
                ],
                RUN / "validation" / "cases.jsonl",
                RUN / "validation" / "manifest.json",
                project_root=ROOT,
            )
        else:
            report = select_backoff_grid(
                PROTOCOL,
                ROOT
                / "data-local"
                / "runs"
                / "nextword-r13"
                / "inventory"
                / "inventory.sqlite",
                ROOT
                / "data-local"
                / "runs"
                / "nextword-r13"
                / "inventory"
                / "inventory.bin",
                RUN / "validation" / "cases.jsonl",
                RUN / "baseline-rust.json",
                RUN / "selection.json",
                project_root=ROOT,
            )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
