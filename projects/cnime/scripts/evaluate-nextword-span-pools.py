#!/usr/bin/env python3
"""Fit protected one-/two-/three-word candidate pools on validation only."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.hybrid_pool import load_hybrid_rows
from cnime_train.phrase_retrieval import (
    load_baseline_tsv,
    load_gold,
    load_phrase_index,
    sha256_file,
    stable_hash,
)
from cnime_train.span_pools import (
    SpanCandidatePools,
    SpanPoolQuotas,
    build_independent_span_pools,
    compose_case_pools,
    fit_span_pool_quotas,
)


def parse_quota(value: str) -> SpanPoolQuotas:
    try:
        one, two, three = (int(item) for item in value.split(","))
    except (TypeError, ValueError) as error:
        raise argparse.ArgumentTypeError(
            "quota must be ONE,TWO,THREE"
        ) from error
    quotas = SpanPoolQuotas(one, two, three)
    try:
        quotas.validate()
    except ValueError as error:
        raise argparse.ArgumentTypeError(str(error)) from error
    return quotas


def serialize_candidate(value: object) -> dict[str, object]:
    candidate = value
    return {
        "term": candidate.term,
        "span": candidate.span,
        "pool_spans": sorted(candidate.pool_spans),
        "heuristic_score": candidate.heuristic_score,
        "sources": candidate.sources,
        "source_ranks": candidate.source_ranks,
        "source_spans": candidate.source_spans,
    }


def serialize_pools(
    case_id: str,
    pools: SpanCandidatePools,
    selected: list[object],
    export_per_span: int,
) -> dict[str, object]:
    return {
        "schema": "cnime-nextword-span-pools-v1",
        "case_id": case_id,
        "pools": {
            name: [
                serialize_candidate(value)
                for value in getattr(pools, name)[:export_per_span]
            ]
            for name in ("one", "two", "three")
        },
        "pool_sizes": pools.sizes(),
        "selected": [serialize_candidate(value) for value in selected],
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--multi-baseline", type=Path)
    parser.add_argument("--hybrid", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument(
        "--quota",
        type=parse_quota,
        action="append",
        help="repeatable ONE,TWO,THREE validation quota",
    )
    parser.add_argument("--maximum-one-recall-drop", type=float, default=0.002)
    parser.add_argument("--one-recall-reference", type=float)
    parser.add_argument("--export-per-span", type=int, default=128)
    parser.add_argument("--maximum-cases", type=int, default=0)
    parser.add_argument("--chain-seed-limit", type=int)
    parser.add_argument("--bridge-seed-limit", type=int)
    parser.add_argument("--multi-direct-limit-two", type=int)
    parser.add_argument("--multi-direct-limit-three", type=int)
    args = parser.parse_args()
    if not 0.0 <= args.maximum_one_recall_drop <= 1.0:
        parser.error("invalid one-word recall guardrail")
    if (
        args.one_recall_reference is not None
        and not 0.0 <= args.one_recall_reference <= 1.0
    ):
        parser.error("invalid one-word recall reference")
    if args.export_per_span <= 0:
        parser.error("--export-per-span must be positive")
    if args.maximum_cases < 0:
        parser.error("--maximum-cases cannot be negative")
    if any(
        value is not None and value <= 0
        for value in (
            args.chain_seed_limit,
            args.bridge_seed_limit,
            args.multi_direct_limit_two,
            args.multi_direct_limit_three,
        )
    ):
        parser.error("seed limits must be positive")
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    all_cases = load_gold(args.cases)
    if (
        not all_cases
        or {str(value.get("split")) for value in all_cases} != {"validation"}
    ):
        parser.error("--cases must contain validation rows only")
    total_cases = len(all_cases)
    cases = (
        sorted(
            all_cases,
            key=lambda value: (
                stable_hash(str(value["case_id"])),
                str(value["case_id"]),
            ),
        )[: args.maximum_cases]
        if args.maximum_cases
        else all_cases
    )
    case_ids = {str(case["case_id"]) for case in cases}
    baselines = load_baseline_tsv(args.baseline, case_ids)
    if args.multi_baseline:
        multi = load_baseline_tsv(args.multi_baseline, case_ids, "ngram_multi")
        for case_id, values in multi.items():
            baselines.setdefault(case_id, []).extend(values)
    hybrid_rows = (
        load_hybrid_rows(args.hybrid, case_ids=case_ids)
        if args.hybrid
        else None
    )
    if hybrid_rows is not None:
        missing = case_ids.difference(hybrid_rows)
        if missing:
            parser.error(f"--hybrid is missing {len(missing)} validation cases")
        hybrid_rows = {
            case_id: hybrid_rows[case_id]
            for case_id in case_ids
        }
    index = load_phrase_index(args.index)
    index["config"] = dict(index.get("config", {}))
    if args.chain_seed_limit is not None:
        index["config"]["chain_seed_limit"] = args.chain_seed_limit
    if args.bridge_seed_limit is not None:
        index["config"]["bridge_seed_limit"] = args.bridge_seed_limit
    if (
        args.multi_direct_limit_two is not None
        or args.multi_direct_limit_three is not None
    ):
        stored = index["config"].get(
            "multi_direct_bucket_capacities",
            {2: 128, 3: 128},
        )
        index["config"]["multi_direct_query_capacities"] = {
            2: args.multi_direct_limit_two
            or int(stored.get(2, stored.get("2", 128))),
            3: args.multi_direct_limit_three
            or int(stored.get(3, stored.get("3", 128))),
        }
    pools = build_independent_span_pools(
        index,
        cases,
        baselines,
        hybrid_rows,
        None,
    )
    selected_quotas, report = fit_span_pool_quotas(
        cases,
        pools,
        quota_grid=tuple(args.quota) if args.quota else None,
        maximum_one_recall_drop=args.maximum_one_recall_drop,
        one_recall_reference=args.one_recall_reference,
    ) if args.quota else fit_span_pool_quotas(
        cases,
        pools,
        maximum_one_recall_drop=args.maximum_one_recall_drop,
        one_recall_reference=args.one_recall_reference,
    )
    selected_pools = (
        compose_case_pools(pools, selected_quotas)
        if selected_quotas is not None
        else {}
    )
    selected_metrics = report.get("selected")
    gates = {
        "oracle_overall": (
            selected_metrics is not None
            and float(selected_metrics["overall_recall"]) >= 0.72
        ),
        "oracle_two": (
            selected_metrics is not None
            and float(selected_metrics["recall"]["two"]) >= 0.25
        ),
        "oracle_three": (
            selected_metrics is not None
            and float(selected_metrics["recall"]["three"]) >= 0.12
        ),
    }
    manifest = {
        "schema": "cnime-nextword-span-pool-selection-v1",
        "milestone": "M0.8/Q1.5-R2-01",
        "selection_split": "validation",
        "test_used_for_selection": False,
        "validation_cases_total": total_cases,
        "validation_cases_used": len(cases),
        "smoke_subset": len(cases) != total_cases,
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
                **(
                    {"multi_baseline": args.multi_baseline}
                    if args.multi_baseline
                    else {}
                ),
                **({"hybrid": args.hybrid} if args.hybrid else {}),
            }.items()
        },
        "quota_fit": report,
        "validation_oracle_gate": gates,
        "all_oracle_gates_passed": all(gates.values()),
        "retrieval_overrides": {
            "chain_seed_limit": args.chain_seed_limit,
            "bridge_seed_limit": args.bridge_seed_limit,
            "multi_direct_limit_two": args.multi_direct_limit_two,
            "multi_direct_limit_three": args.multi_direct_limit_three,
        },
    }

    args.out.mkdir(parents=True)
    (args.out / "selection.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    if selected_quotas is not None:
        with (args.out / "candidate-pools.jsonl").open(
            "w", encoding="utf-8", newline="\n"
        ) as sink:
            for case in cases:
                case_id = str(case["case_id"])
                sink.write(
                    json.dumps(
                        serialize_pools(
                            case_id,
                            pools[case_id],
                            selected_pools[case_id],
                            args.export_per_span,
                        ),
                        ensure_ascii=False,
                    )
                    + "\n"
                )
    print(json.dumps(manifest, ensure_ascii=False), flush=True)
    return 0 if selected_quotas is not None else 2


if __name__ == "__main__":
    raise SystemExit(main())
