#!/usr/bin/env python3
"""Close R8 with different-source metrics and context byte efficiency."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import sha256_file
from cnime_train.r8_closure import close_r8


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
    parser.add_argument("--selection", type=Path, required=True)
    parser.add_argument("--opened-cases", type=Path, required=True)
    parser.add_argument("--r7-standard", type=Path, required=True)
    parser.add_argument("--r7-lightweight", type=Path, required=True)
    parser.add_argument("--r8", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    seal = read_json(args.seal)
    gate = read_json(args.gate)
    receipt = read_json(args.receipt)
    generation = read_json(args.generation)
    selection = read_json(args.selection)
    r7_standard = read_json(args.r7_standard)
    r7_lightweight = read_json(args.r7_lightweight)
    r8 = read_json(args.r8)
    if (
        receipt["opened_cases"]["sha256"]
        != sha256_file(args.opened_cases)
        or generation["opened_cases"]["sha256"]
        != sha256_file(args.opened_cases)
        or generation.get("frozen_used_for_selection") is not False
    ):
        raise ValueError("R8 closure input receipts do not align")
    result = close_r8(
        seal=seal,
        gate=gate,
        receipt=receipt,
        generation=generation,
        selection=selection,
        r7_standard=r7_standard,
        r7_lightweight=r7_lightweight,
        r8=r8,
        cases=load_cases(args.opened_cases),
    )
    result["evidence"] = {
        name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
        for name, path in (
            ("seal", args.seal),
            ("gate", args.gate),
            ("receipt", args.receipt),
            ("generation", args.generation),
            ("selection", args.selection),
            ("opened_cases", args.opened_cases),
            ("r7_standard", args.r7_standard),
            ("r7_lightweight", args.r7_lightweight),
            ("r8", args.r8),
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
                "paired": result["paired_r7_standard_vs_r8"],
                "efficiency": result["efficiency"],
                "gates": result["gates"],
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
