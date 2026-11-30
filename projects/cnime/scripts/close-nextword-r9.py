#!/usr/bin/env python3
"""Close R9 with bank validation and different-source pollution gates."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import sha256_file
from cnime_train.r9_closure import close_r9


def read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def main() -> int:
    parser = argparse.ArgumentParser()
    for name in (
        "seal",
        "gate",
        "receipt",
        "generation",
        "selection",
        "teacher",
        "r8",
        "r9",
        "out",
    ):
        parser.add_argument(f"--{name}", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    values = {
        name: read_json(getattr(args, name))
        for name in (
            "seal",
            "gate",
            "receipt",
            "generation",
            "selection",
            "teacher",
            "r8",
            "r9",
        )
    }
    if (
        values["receipt"]["opened_cases"]["sha256"]
        != values["generation"]["opened_cases"]["sha256"]
        or values["gate"]["frozen_cases_sha256"]
        != values["receipt"]["opened_cases"]["sha256"]
    ):
        raise ValueError("R9 closure input receipts do not align")
    result = close_r9(**values)
    result["evidence"] = {
        name: {
            "path": str(getattr(args, name).resolve()),
            "sha256": sha256_file(getattr(args, name)),
        }
        for name in values
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(
        json.dumps(
            {
                "schema": result["schema"],
                "status": result["status"],
                "validation": result["validation"],
                "pollution_gate": result["pollution_gate"],
                "efficiency": result["efficiency"],
                "gates": result["gates"],
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
