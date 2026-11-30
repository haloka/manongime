#!/usr/bin/env python3
"""Build the R5 validation-only domain-shift and long-tail error ledger."""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.compact_phrase_index import CompactPhraseIndex
from cnime_train.compact_span_pools import build_compact_span_pools
from cnime_train.hybrid_pool import load_hybrid_rows
from cnime_train.multiword_error_ledger import (
    MultiwordTarget,
    scan_training_reachability,
)
from cnime_train.phrase_retrieval import (
    domain_ranges,
    load_baseline_tsv,
    load_gold,
    load_stage_manifest,
    stable_hash,
)
from cnime_train.r4_distillation import (
    build_union_rank_signals,
    rank_reserved_union_pool,
    rank_union_rrf_pool,
    source_rank_maps,
)
from cnime_train.r5_domain_ledger import (
    classify_r5_failure,
    frequency_band,
    summarize_domain_ledger,
)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--multi-baseline", type=Path, required=True)
    parser.add_argument("--hybrid", type=Path, required=True)
    parser.add_argument("--stage-manifest", type=Path, required=True)
    parser.add_argument("--maximum-cases", type=int, default=1024)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    all_cases = load_gold(args.cases)
    if {str(case["split"]) for case in all_cases} != {"validation"}:
        raise ValueError("R5 domain ledger accepts validation cases only")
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
        args.multi_baseline, case_ids, "ngram_multi"
    )
    for case_id, values in multi.items():
        baselines.setdefault(case_id, []).extend(values)
    hybrid = load_hybrid_rows(args.hybrid, case_ids=case_ids)

    targets = []
    target_cases = []
    for case in cases:
        for span, name in ((2, "two"), (3, "three")):
            term = case["gold"].get(name)
            if term is None:
                continue
            one = case["gold"]["one"]
            if one is None or not str(term).startswith(str(one)):
                continue
            if span == 2:
                tokens = (str(one), str(term)[len(str(one)) :])
            else:
                two = case["gold"]["two"]
                if two is None or not str(term).startswith(str(two)):
                    continue
                tokens = (
                    str(one),
                    str(two)[len(str(one)) :],
                    str(term)[len(str(two)) :],
                )
            if any(not token for token in tokens):
                continue
            targets.append(
                MultiwordTarget(
                    case_id=str(case["case_id"]),
                    span=span,
                    term=str(term),
                    tokens=tokens,
                    context=tuple(str(value) for value in case["context_tokens"]),
                    domain=str(case["domain"]),
                )
            )
            target_cases.append(case)

    stage = load_stage_manifest(args.stage_manifest)
    train = Path(str(stage["splits"]["train"]["output"]))
    reachability = scan_training_reachability(
        train,
        domain_ranges(stage, "train"),
        targets,
    )
    case_pools = {}
    with CompactPhraseIndex(args.index) as index:
        for case in cases:
            case_id = str(case["case_id"])
            pools = build_compact_span_pools(
                index,
                case,
                baselines.get(case_id, ()),
                hybrid[case_id],
                chain_seed_limit=128,
                bridge_seed_limit=128,
            )
            selected = {}
            for span in (2, 3):
                pool = pools.for_span(span)
                signals = build_union_rank_signals(pool)
                branch_ranks = source_rank_maps(pool)
                rrf = rank_union_rrf_pool(
                    pool,
                    limit=512,
                    rrf_k=4.0,
                    heuristic_weight=0.5,
                    signals=signals,
                )
                selected[span] = rank_reserved_union_pool(
                    pool,
                    rrf_ranked=rrf,
                    limit=512,
                    hybrid_quota=200,
                    direct_quota=128,
                    context_quota=4,
                    bridge_seed_limit=4,
                    bridge_quota=6,
                    branch_ranks=branch_ranks,
                )
            case_pools[case_id] = (pools, selected)

    rows = []
    for target, case, evidence in zip(
        targets, target_cases, reachability, strict=True
    ):
        pools, selected = case_pools[target.case_id]
        raw_candidate = next(
            (
                candidate
                for candidate in pools.for_span(target.span)
                if candidate.term == target.term
            ),
            None,
        )
        selected_candidate = next(
            (
                candidate
                for candidate in selected[target.span]
                if candidate.term == target.term
            ),
            None,
        )
        rows.append(
            {
                "case_id": target.case_id,
                "split": "validation",
                "domain": target.domain,
                "span": target.span,
                "term": target.term,
                "train_count": evidence.train_count,
                "domain_count": evidence.domain_count,
                "maximum_context_order": evidence.maximum_context_order,
                "exact_context_counts": evidence.exact_context_counts,
                "frequency_band": frequency_band(evidence.train_count),
                "raw_union_hit": raw_candidate is not None,
                "selected_hit": selected_candidate is not None,
                "raw_sources": (
                    sorted(raw_candidate.sources)
                    if raw_candidate is not None
                    else []
                ),
                "failure": classify_r5_failure(
                    selected=selected_candidate is not None,
                    raw_union=raw_candidate is not None,
                    reachability=evidence,
                ),
            }
        )

    summary = summarize_domain_ledger(rows)
    report = {
        "schema": "cnime-nextword-r5-domain-shift-ledger-v1",
        "milestone": "M0.8/Q1.5-R5-01",
        "selection_split": "validation",
        "test_read": False,
        "old_test_read": False,
        "new_frozen_read": False,
        "cases_total": len(all_cases),
        "cases_used": len(cases),
        "sampling": "stable-fnv1a-case-id",
        "targets": len(rows),
        "summary": summary,
        "inputs": {
            name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
            for name, path in (
                ("index", args.index),
                ("cases", args.cases),
                ("baseline", args.baseline),
                ("multi_baseline", args.multi_baseline),
                ("hybrid", args.hybrid),
                ("stage_manifest", args.stage_manifest),
            )
        },
    }
    args.out.mkdir(parents=True)
    (args.out / "result.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    with (args.out / "ledger.jsonl").open(
        "w", encoding="utf-8", newline="\n"
    ) as sink:
        for row in rows:
            sink.write(json.dumps(row, ensure_ascii=False) + "\n")
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
