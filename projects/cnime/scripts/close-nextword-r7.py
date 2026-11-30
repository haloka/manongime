#!/usr/bin/env python3
"""Close R7 with different-source frozen metrics and efficiency evidence."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import sha256_file
from cnime_train.r7_closure import close_r7


def read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def load_cases(path: Path) -> dict[str, dict[str, object]]:
    result = {}
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            row = json.loads(raw)
            case_id = str(row.get("case_id", ""))
            if not case_id or case_id in result:
                raise ValueError(
                    f"{path}:{line_number}: invalid or duplicate case"
                )
            result[case_id] = row
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--seal", type=Path, required=True)
    parser.add_argument("--gate", type=Path, required=True)
    parser.add_argument("--receipt", type=Path, required=True)
    parser.add_argument("--generation", type=Path, required=True)
    parser.add_argument("--opened-cases", type=Path, required=True)
    parser.add_argument("--r4", type=Path, required=True)
    parser.add_argument("--r7", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    seal = read_json(args.seal)
    gate = read_json(args.gate)
    receipt = read_json(args.receipt)
    generation = read_json(args.generation)
    r4 = read_json(args.r4)
    r7 = read_json(args.r7)
    if (
        receipt["opened_cases"]["sha256"]
        != sha256_file(args.opened_cases)
        or generation["opened_cases"]["sha256"]
        != sha256_file(args.opened_cases)
        or generation.get("frozen_used_for_selection") is not False
    ):
        raise ValueError("R7 closure input receipts do not align")
    result = close_r7(
        seal=seal,
        gate=gate,
        receipt=receipt,
        generation=generation,
        r4=r4,
        r7=r7,
        cases=load_cases(args.opened_cases),
    )
    result["evidence"] = {
        name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
        for name, path in (
            ("seal", args.seal),
            ("gate", args.gate),
            ("receipt", args.receipt),
            ("generation", args.generation),
            ("opened_cases", args.opened_cases),
            ("r4", args.r4),
            ("r7", args.r7),
        )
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
                "paired_r4_vs_r7": result["paired_r4_vs_r7"],
                "efficiency": result["efficiency"],
                "gates": result["gates"],
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
