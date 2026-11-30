#!/usr/bin/env python3
"""Audit the locked R10 BQ+ATEC retrieval grid without opening ATEC test."""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import sha256_file
from cnime_train.r10_financial import (
    load_inventory,
    load_protocol_lock,
    select_financial_overlay,
    select_protected_overlay,
)
from cnime_train.r9_bank import load_inventory as load_r9_inventory


def load_cases(path: Path, split: str) -> list[dict[str, object]]:
    result = []
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            row = json.loads(raw)
            if row.get("split") != split:
                raise ValueError(
                    f"{path}:{line_number}: expected split {split}"
                )
            result.append(row)
    if not result:
        raise ValueError(f"{path}: empty case set")
    return result


def overlay_hits(
    overlay: Mapping[str, object],
    cases: Sequence[Mapping[str, object]],
) -> set[str]:
    hits = set()
    direct = overlay["domain_direct"]
    context2 = overlay["domain_context2"]
    assert isinstance(direct, Mapping) and isinstance(context2, Mapping)
    for case in cases:
        gold = case["gold"]["two"]
        context = case["context_tokens"]
        if gold is None or not context:
            continue
        values = direct.get(("bank-query", context[-1]), ())
        hit = any(value[0] == gold for value in values)
        if not hit and len(context) >= 2:
            values = context2.get(
                ("bank-query", context[-2], context[-1]), ()
            )
            hit = any(value[0] == gold for value in values)
        if hit:
            hits.add(str(case["case_id"]))
    return hits


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r10/protocol.lock.json",
    )
    parser.add_argument("--r9-inventory", type=Path, required=True)
    parser.add_argument("--r10-inventory", type=Path, required=True)
    parser.add_argument("--r9-index-manifest", type=Path, required=True)
    parser.add_argument("--atec-validation", type=Path, required=True)
    parser.add_argument("--bq-validation", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    lock = load_protocol_lock(args.protocol_lock.resolve(strict=True))
    inventory = load_inventory(args.r10_inventory.resolve(strict=True))
    r9_inventory = load_r9_inventory(args.r9_inventory.resolve(strict=True))
    r9_manifest = json.loads(
        args.r9_index_manifest.read_text(encoding="utf-8")
    )
    baseline_selection = r9_manifest["bank_selection"]
    baseline_overlay = select_financial_overlay(
        r9_inventory,
        direct_minimum_count=int(
            baseline_selection["direct_minimum_count"]
        ),
        direct_candidates_per_key=int(
            baseline_selection["direct_candidates_per_key"]
        ),
        context2_minimum_count=int(
            baseline_selection["context2_minimum_count"]
        ),
        context2_candidates_per_key=int(
            baseline_selection["context2_candidates_per_key"]
        ),
    )
    atec = load_cases(args.atec_validation, "r10-validation")
    bq = load_cases(args.bq_validation, "r9-validation")
    atec_baseline = overlay_hits(baseline_overlay, atec)
    bq_baseline = overlay_hits(baseline_overlay, bq)

    grid = lock["retrieval_grid"]
    results = []
    for direct_minimum in grid["direct_minimum_count"]:
        for direct_cap in grid["direct_candidates_per_key"]:
            for context_minimum in grid["context2_minimum_count"]:
                for context_cap in grid["context2_candidates_per_key"]:
                    overlay = select_protected_overlay(
                        r9_inventory,
                        inventory,
                        baseline_direct_minimum_count=int(
                            baseline_selection["direct_minimum_count"]
                        ),
                        baseline_direct_candidates_per_key=int(
                            baseline_selection[
                                "direct_candidates_per_key"
                            ]
                        ),
                        baseline_context2_minimum_count=int(
                            baseline_selection["context2_minimum_count"]
                        ),
                        baseline_context2_candidates_per_key=int(
                            baseline_selection[
                                "context2_candidates_per_key"
                            ]
                        ),
                        direct_minimum_count=int(direct_minimum),
                        direct_candidates_per_key=int(direct_cap),
                        context2_minimum_count=int(context_minimum),
                        context2_candidates_per_key=int(context_cap),
                    )
                    atec_hits = overlay_hits(overlay, atec)
                    bq_hits = overlay_hits(overlay, bq)
                    selection = overlay["selection"]
                    entries = int(selection["direct_entries"]) + int(
                        selection["context2_entries"]
                    )
                    results.append(
                        {
                            "selection": selection,
                            "atec": {
                                "hits": len(atec_hits),
                                "wins": len(atec_hits - atec_baseline),
                                "losses": len(atec_baseline - atec_hits),
                                "delta": len(atec_hits)
                                - len(atec_baseline),
                            },
                            "bq": {
                                "hits": len(bq_hits),
                                "wins": len(bq_hits - bq_baseline),
                                "losses": len(bq_baseline - bq_hits),
                                "delta": len(bq_hits) - len(bq_baseline),
                            },
                            "entries": entries,
                        }
                    )
    protected = [
        result
        for result in results
        if result["bq"]["losses"] == 0
        and result["atec"]["losses"] == 0
    ]
    protected.sort(
        key=lambda value: (
            -value["atec"]["delta"],
            -value["bq"]["delta"],
            value["entries"],
        )
    )
    report = {
        "schema": "cnime-nextword-r10-financial-grid-audit-v1",
        "milestone": "M0.8/Q1.5-R10-04",
        "validation_only": True,
        "atec_test_read": False,
        "protocol_lock_sha256": sha256_file(args.protocol_lock),
        "r9_inventory_sha256": sha256_file(args.r9_inventory),
        "r10_inventory_sha256": sha256_file(args.r10_inventory),
        "r9_index_manifest_sha256": sha256_file(args.r9_index_manifest),
        "cases": {"atec": len(atec), "bq": len(bq)},
        "baseline": {
            "selection": baseline_selection,
            "atec_hits": len(atec_baseline),
            "bq_hits": len(bq_baseline),
        },
        "results": results,
        "protected_ranked": protected,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(
        json.dumps(
            {
                "baseline": report["baseline"],
                "best_protected": protected[:10],
            },
            ensure_ascii=False,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
