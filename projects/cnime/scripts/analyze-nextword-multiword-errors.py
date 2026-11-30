#!/usr/bin/env python3
"""Build a train-only reachability ledger for validation multi-word misses."""

from __future__ import annotations

import argparse
import json
import sys
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.autoregressive_retrieval import split_gold_tokens
from cnime_train.hybrid_pool import load_hybrid_rows
from cnime_train.multiword_error_ledger import (
    MultiwordTarget,
    classify_multiword_failure,
    index_sources_for_target,
    scan_training_reachability,
)
from cnime_train.phrase_retrieval import (
    domain_ranges,
    load_baseline_tsv,
    load_gold,
    load_phrase_index,
    load_stage_manifest,
    sha256_file,
    stable_hash,
)
from cnime_train.span_pools import build_independent_span_pools


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--multi-baseline", type=Path)
    parser.add_argument("--hybrid", type=Path)
    parser.add_argument("--stage-manifest", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--maximum-cases", type=int, default=256)
    args = parser.parse_args()
    if args.maximum_cases <= 0:
        parser.error("--maximum-cases must be positive")
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    all_cases = load_gold(args.cases)
    if (
        not all_cases
        or {str(value.get("split")) for value in all_cases} != {"validation"}
    ):
        parser.error("--cases must contain validation rows only")
    cases = sorted(
        all_cases,
        key=lambda value: (
            stable_hash(str(value["case_id"])),
            str(value["case_id"]),
        ),
    )[: args.maximum_cases]
    case_ids = {str(value["case_id"]) for value in cases}
    baselines = load_baseline_tsv(args.baseline, case_ids)
    if args.multi_baseline:
        multi = load_baseline_tsv(
            args.multi_baseline,
            case_ids,
            "ngram_multi",
        )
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
            parser.error(f"--hybrid is missing {len(missing)} cases")
    index = load_phrase_index(args.index)
    pools = build_independent_span_pools(
        index,
        cases,
        baselines,
        hybrid_rows,
    )

    targets = []
    target_names = []
    for case in cases:
        tokens = split_gold_tokens(case["gold"])
        for span, name in ((2, "two"), (3, "three")):
            if len(tokens) < span:
                continue
            targets.append(
                MultiwordTarget(
                    case_id=str(case["case_id"]),
                    span=span,
                    term="".join(tokens[:span]),
                    tokens=tokens[:span],
                    context=tuple(str(value) for value in case["context_tokens"]),
                    domain=str(case["domain"]),
                )
            )
            target_names.append(name)
    manifest = load_stage_manifest(args.stage_manifest)
    train_path = Path(str(manifest["splits"]["train"]["output"]))
    reachability = scan_training_reachability(
        train_path,
        domain_ranges(manifest, "train"),
        targets,
    )

    category_counts: dict[str, Counter[str]] = {
        "two": Counter(),
        "three": Counter(),
    }
    domain_counts: dict[str, dict[str, Counter[str]]] = defaultdict(
        lambda: {"two": Counter(), "three": Counter()}
    )
    eligible = Counter()
    recalled = Counter()
    upper_bounds = {
        name: Counter()
        for name in ("two", "three")
    }
    rows = []
    for target, name, evidence in zip(
        targets,
        target_names,
        reachability,
    ):
        candidate = next(
            (
                value
                for value in pools[target.case_id].for_span(target.span)
                if value.term == target.term
            ),
            None,
        )
        sources = index_sources_for_target(index, target)
        category = classify_multiword_failure(
            recalled=candidate is not None,
            reachability=evidence,
            index_sources=sources,
        )
        eligible[name] += 1
        recalled[name] += int(candidate is not None)
        category_counts[name][category] += 1
        domain_counts[target.domain][name][category] += 1
        upper_bounds[name]["raw"] += int(candidate is not None)
        upper_bounds[name]["plus_train_seen"] += int(
            candidate is not None or evidence.train_count > 0
        )
        upper_bounds[name]["plus_domain_seen"] += int(
            candidate is not None or evidence.domain_count > 0
        )
        upper_bounds[name]["plus_bridge_seen"] += int(
            candidate is not None or evidence.bridge_count > 0
        )
        upper_bounds[name]["plus_exact_context_seen"] += int(
            candidate is not None or evidence.maximum_context_order >= 2
        )
        rows.append(
            {
                "schema": "cnime-nextword-multiword-error-v1",
                "case_id": target.case_id,
                "split": "validation",
                "domain": target.domain,
                "span": target.span,
                "term": target.term,
                "tokens": list(target.tokens),
                "context_tokens": list(target.context),
                "recalled": candidate is not None,
                "candidate_sources": (
                    sorted(candidate.sources)
                    if candidate is not None
                    else []
                ),
                "index_sources": sources,
                "train_count": evidence.train_count,
                "domain_count": evidence.domain_count,
                "exact_context_counts": {
                    str(order): count
                    for order, count in enumerate(
                        evidence.exact_context_counts,
                        1,
                    )
                },
                "maximum_context_order": evidence.maximum_context_order,
                "category": category,
            }
        )

    summary = {
        "schema": "cnime-nextword-multiword-error-ledger-v1",
        "milestone": "M0.8/Q1.5-R3-01",
        "selection_split": "validation",
        "test_read": False,
        "train_only_reachability": True,
        "cases": len(cases),
        "eligible": dict(eligible),
        "raw_recall": {
            name: recalled[name] / max(1, eligible[name])
            for name in ("two", "three")
        },
        "categories": {
            name: dict(category_counts[name])
            for name in ("two", "three")
        },
        "domains": {
            domain: {
                name: dict(values[name])
                for name in ("two", "three")
            }
            for domain, values in sorted(domain_counts.items())
        },
        "upper_bounds": {
            name: {
                key: count / max(1, eligible[name])
                for key, count in values.items()
            }
            for name, values in upper_bounds.items()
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
                **(
                    {"multi_baseline": args.multi_baseline}
                    if args.multi_baseline
                    else {}
                ),
                **({"hybrid": args.hybrid} if args.hybrid else {}),
                "stage_manifest": args.stage_manifest,
                "train_tokens": train_path,
            }.items()
        },
    }
    args.out.mkdir(parents=True)
    with (args.out / "ledger.jsonl").open(
        "w",
        encoding="utf-8",
        newline="\n",
    ) as sink:
        for row in rows:
            sink.write(
                json.dumps(row, ensure_ascii=False, separators=(",", ":"))
                + "\n"
            )
    (args.out / "summary.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(summary, ensure_ascii=False), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
