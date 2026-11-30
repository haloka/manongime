#!/usr/bin/env python3
"""Consume the R12 gate and open its sealed cases exactly once."""

from __future__ import annotations

import argparse
import json
import sys
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r12_frozen import (
    OPEN_RECEIPT_SCHEMA,
    authorize_frozen_read,
)
from cnime_train.r5_frozen import sha256_file


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--frozen-manifest", type=Path, required=True)
    parser.add_argument("--gate", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--receipt", type=Path, required=True)
    args = parser.parse_args()
    consumed = args.gate.with_suffix(args.gate.suffix + ".consumed")
    temporary = args.out.with_suffix(args.out.suffix + ".opening")
    if consumed.exists():
        parser.error(f"R12 one-shot gate is already consumed: {consumed}")
    for output in (args.out, args.receipt, temporary):
        if output.exists():
            parser.error(f"R12 one-shot output already exists: {output}")

    manifest = authorize_frozen_read(
        args.frozen_manifest.resolve(strict=True),
        args.gate.resolve(strict=True),
    )
    cases_path = Path(str(manifest["cases"]["path"]))
    args.out.parent.mkdir(parents=True, exist_ok=True)
    count = 0
    with cases_path.open(encoding="utf-8") as source, temporary.open(
        "w", encoding="utf-8", newline="\n"
    ) as sink:
        for line_number, raw in enumerate(source, 1):
            case = json.loads(raw)
            if case.get("split") != "r12-frozen":
                raise ValueError(
                    f"{cases_path}:{line_number}: invalid R12 split"
                )
            sink.write(
                json.dumps(case, ensure_ascii=False, separators=(",", ":"))
                + "\n"
            )
            count += 1
    if count != int(manifest["cases"]["count"]):
        raise ValueError("R12 frozen case count changed after sealing")
    temporary.replace(args.out)
    receipt = {
        "schema": OPEN_RECEIPT_SCHEMA,
        "milestone": "M0.8/Q1.5-R12-03",
        "opened_at_utc": datetime.now(timezone.utc).isoformat(),
        "evaluation_session": "r11-calibrated-total-multisource-frozen",
        "opened_once": True,
        "opened_after_all_gates": True,
        "used_for_training": False,
        "used_for_selection": False,
        "used_for_calibration": False,
        "no_tuning_after_open": True,
        "frozen_manifest_sha256": sha256_file(args.frozen_manifest),
        "gate_sha256": sha256_file(args.gate),
        "cases": count,
        "opened_cases": {
            "path": str(args.out.resolve()),
            "bytes": args.out.stat().st_size,
            "sha256": sha256_file(args.out),
        },
    }
    args.receipt.write_text(
        json.dumps(receipt, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    consumed.write_text(
        json.dumps(
            {
                "schema": "cnime-nextword-r12-gate-consumed-v1",
                "receipt_sha256": sha256_file(args.receipt),
                "opened_cases_sha256": sha256_file(args.out),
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
