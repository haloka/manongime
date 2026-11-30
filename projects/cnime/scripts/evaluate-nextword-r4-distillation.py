#!/usr/bin/env python3
"""Fit bounded multi-word union distillation on validation only."""

from __future__ import annotations

import argparse
import itertools
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.hybrid_pool import load_hybrid_rows
from cnime_train.phrase_retrieval import (
    FtrlFusion,
    load_baseline_tsv,
    load_gold,
    load_phrase_index,
    sha256_file,
    stable_hash,
)
from cnime_train.r4_distillation import (
    DistillationLimits,
    distill_ranked_pool,
    rank_teacher_pool,
    trial_cost,
)
from cnime_train.span_pools import build_case_span_pools


def parse_grid(value: str) -> tuple[int, ...]:
    result = tuple(int(item) for item in value.split(",") if item)
    if not result or any(item <= 0 for item in result):
        raise argparse.ArgumentTypeError("grid values must be positive integers")
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--multi-baseline", type=Path, required=True)
    parser.add_argument("--hybrid", type=Path, required=True)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--alpha", type=float, default=0.5)
    parser.add_argument("--maximum-cases", type=int, default=256)
    parser.add_argument("--chain-seed-limit", type=int, default=128)
    parser.add_argument("--bridge-seed-limit", type=int, default=128)
    parser.add_argument(
        "--direct-grid",
        type=parse_grid,
        default=(32, 64, 96, 128),
    )
    parser.add_argument(
        "--context-grid",
        type=parse_grid,
        default=(4, 8, 12),
    )
    parser.add_argument(
        "--pool-grid",
        type=parse_grid,
        default=(256, 384, 512),
    )
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if not 0.0 <= args.alpha <= 1.0:
        parser.error("--alpha must be within [0, 1]")
    if min(
        args.maximum_cases,
        args.chain_seed_limit,
        args.bridge_seed_limit,
    ) <= 0:
        parser.error("case and seed limits must be positive")
    if any(value > 512 for value in args.pool_grid):
        parser.error("pool grid cannot exceed 512")
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    all_cases = load_gold(args.cases)
    if {str(case["split"]) for case in all_cases} != {"validation"}:
        parser.error("--cases must contain validation only")
    cases = sorted(
        all_cases,
        key=lambda case: (
            stable_hash(str(case["case_id"])),
            str(case["case_id"]),
        ),
    )[: args.maximum_cases]
    case_ids = {str(case["case_id"]) for case in cases}
    baselines = load_baseline_tsv(args.baseline, case_ids)
    multi = load_baseline_tsv(
        args.multi_baseline,
        case_ids,
        "ngram_multi",
    )
    for case_id, values in multi.items():
        baselines.setdefault(case_id, []).extend(values)
    hybrid = load_hybrid_rows(args.hybrid, case_ids=case_ids)
    missing = case_ids.difference(hybrid)
    if missing:
        parser.error(f"--hybrid is missing {len(missing)} cases")
    index = load_phrase_index(args.index)
    index["config"] = dict(index.get("config", {}))
    index["config"]["chain_seed_limit"] = args.chain_seed_limit
    index["config"]["bridge_seed_limit"] = args.bridge_seed_limit
    model = FtrlFusion.load(args.model)

    limits = [
        DistillationLimits(
            direct_two=direct,
            direct_three=direct,
            context_two=min(context, 16),
            context_three=min(context, 12),
            pool_two=pool,
            pool_three=pool,
        )
        for direct, context, pool in itertools.product(
            args.direct_grid,
            args.context_grid,
            args.pool_grid,
        )
    ]
    counters = [
        {
            "eligible": {"two": 0, "three": 0},
            "hits": {"two": 0, "three": 0},
            "survivors": {"two": 0, "three": 0},
        }
        for _ in limits
    ]
    upper = {
        "eligible": {"two": 0, "three": 0},
        "hits": {"two": 0, "three": 0},
        "sizes": {"two": 0, "three": 0},
    }
    for case in cases:
        case_id = str(case["case_id"])
        pools = build_case_span_pools(
            index,
            case,
            baselines.get(case_id, ()),
            hybrid[case_id],
        )
        for span, name in ((2, "two"), (3, "three")):
            target = case["gold"].get(name)  # type: ignore[union-attr]
            if target is None:
                continue
            ranked = rank_teacher_pool(
                model,
                case,
                pools.for_span(span),
                args.alpha,
            )
            upper["eligible"][name] += 1
            upper["hits"][name] += int(
                any(candidate.term == target for candidate in ranked)
            )
            upper["sizes"][name] += len(ranked)
            for trial_index, trial_limits in enumerate(limits):
                selected = distill_ranked_pool(
                    ranked,
                    span,
                    trial_limits,
                )
                counter = counters[trial_index]
                counter["eligible"][name] += 1
                counter["hits"][name] += int(
                    any(candidate.term == target for candidate in selected)
                )
                counter["survivors"][name] += len(selected)

    trials = []
    for trial_limits, counter in zip(limits, counters, strict=True):
        recall = {
            name: (
                counter["hits"][name] / counter["eligible"][name]
                if counter["eligible"][name]
                else 0.0
            )
            for name in ("two", "three")
        }
        average_size = {
            name: (
                counter["survivors"][name] / counter["eligible"][name]
                if counter["eligible"][name]
                else 0.0
            )
            for name in ("two", "three")
        }
        trials.append(
            {
                "limits": trial_limits.to_dict(),
                "cost": trial_cost(trial_limits),
                "hits": counter["hits"],
                "recall": recall,
                "average_pool_size": average_size,
                "accepted": recall["two"] >= 0.25
                and recall["three"] >= 0.12
                and max(
                    trial_limits.pool_two,
                    trial_limits.pool_three,
                )
                <= 512,
            }
        )
    accepted = [trial for trial in trials if trial["accepted"]]
    selected = (
        min(
            accepted,
            key=lambda trial: (
                trial["cost"],
                trial["limits"]["pool_two"],
                trial["limits"]["direct_two"],
                trial["limits"]["context_two"],
            ),
        )
        if accepted
        else None
    )
    upper_recall = {
        name: upper["hits"][name] / upper["eligible"][name]
        for name in ("two", "three")
    }
    result = {
        "schema": "cnime-nextword-r4-distillation-selection-v1",
        "selection_split": "validation",
        "test_read": False,
        "test_used_for_selection": False,
        "cases_total": len(all_cases),
        "cases_used": len(cases),
        "teacher_alpha": args.alpha,
        "teacher_model": str(args.model.resolve()),
        "teacher_model_sha256": sha256_file(args.model),
        "upper": {
            "hits": upper["hits"],
            "recall": upper_recall,
            "average_pool_size": {
                name: upper["sizes"][name] / upper["eligible"][name]
                for name in ("two", "three")
            },
        },
        "trials": trials,
        "selected": selected,
        "quality_gate_passed": selected is not None,
        "candidate_pool_gate_passed": selected is not None,
        "retrieval_overrides": {
            "chain_seed_limit": args.chain_seed_limit,
            "bridge_seed_limit": args.bridge_seed_limit,
        },
        "inputs": {
            name: {
                "path": str(path.resolve()),
                "bytes": path.stat().st_size,
                "sha256": sha256_file(path),
            }
            for name, path in {
                "index": args.index,
                "cases": args.cases,
                "baseline": args.baseline,
                "multi_baseline": args.multi_baseline,
                "hybrid": args.hybrid,
            }.items()
        },
    }
    args.out.mkdir(parents=True)
    (args.out / "selection.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(result, ensure_ascii=False), flush=True)
    return 0 if selected is not None else 2


if __name__ == "__main__":
    raise SystemExit(main())
