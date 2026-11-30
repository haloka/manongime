#!/usr/bin/env python3
"""Audit the locked R9 bank overlay grid without generating an index."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import sha256_file
from cnime_train.r9_bank import (
    load_inventory,
    load_protocol_lock,
    select_overlay,
)


def load_cases(path: Path) -> list[dict[str, object]]:
    result = []
    with path.open(encoding="utf-8") as source:
        for raw in source:
            row = json.loads(raw)
            if row.get("split") != "r9-validation":
                raise ValueError("R9 grid audit accepts validation only")
            result.append(row)
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r9/protocol.lock.json",
    )
    parser.add_argument("--inventory", type=Path, required=True)
    parser.add_argument("--validation", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    lock = load_protocol_lock(args.protocol_lock.resolve(strict=True))
    inventory = load_inventory(args.inventory.resolve(strict=True))
    cases = load_cases(args.validation.resolve(strict=True))
    grid = lock["retrieval_grid"]
    results = []
    for direct_minimum in grid["direct_minimum_count"]:
        for direct_cap in grid["direct_candidates_per_key"]:
            for context_minimum in grid["context2_minimum_count"]:
                for context_cap in grid["context2_candidates_per_key"]:
                    overlay = select_overlay(
                        inventory,
                        direct_minimum_count=int(direct_minimum),
                        direct_candidates_per_key=int(direct_cap),
                        context2_minimum_count=int(context_minimum),
                        context2_candidates_per_key=int(context_cap),
                    )
                    hits = direct_hits = context_hits = 0
                    for case in cases:
                        gold = case["gold"]["two"]
                        context = case["context_tokens"]
                        if gold is None or not context:
                            continue
                        direct = overlay["domain_direct"].get(
                            ("bank-query", context[-1]), ()
                        )
                        direct_hit = any(
                            value[0] == gold for value in direct
                        )
                        context_hit = False
                        if len(context) >= 2:
                            values = overlay["domain_context2"].get(
                                (
                                    "bank-query",
                                    context[-2],
                                    context[-1],
                                ),
                                (),
                            )
                            context_hit = any(
                                value[0] == gold for value in values
                            )
                        direct_hits += int(direct_hit)
                        context_hits += int(context_hit)
                        hits += int(direct_hit or context_hit)
                    selection = overlay["selection"]
                    entries = int(selection["direct_entries"]) + int(
                        selection["context2_entries"]
                    )
                    results.append(
                        {
                            "selection": selection,
                            "overlay_hits": hits,
                            "direct_hits": direct_hits,
                            "context2_hits": context_hits,
                            "entries": entries,
                            "entries_per_overlay_hit": entries
                            / max(hits, 1),
                        }
                    )
    pareto = []
    for candidate in results:
        dominated = any(
            other["overlay_hits"] >= candidate["overlay_hits"]
            and other["entries"] <= candidate["entries"]
            and (
                other["overlay_hits"] > candidate["overlay_hits"]
                or other["entries"] < candidate["entries"]
            )
            for other in results
        )
        if not dominated:
            pareto.append(candidate)
    pareto.sort(
        key=lambda value: (
            value["entries_per_overlay_hit"],
            value["entries"],
        )
    )
    report = {
        "schema": "cnime-nextword-r9-bank-grid-audit-v1",
        "milestone": "M0.8/Q1.5-R9-04",
        "validation_only": True,
        "r8_frozen_read": False,
        "protocol_lock_sha256": sha256_file(args.protocol_lock),
        "inventory_sha256": sha256_file(args.inventory),
        "validation_sha256": sha256_file(args.validation),
        "cases": len(cases),
        "results": results,
        "pareto": pareto,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps({"pareto": pareto}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
