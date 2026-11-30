#!/usr/bin/env python3
"""Assemble Q1.2-Q1.5 evidence and enforce the product-shadow decision."""

from __future__ import annotations

import argparse
import json
from pathlib import Path


def read(path: Path) -> dict[str, object]:
    return json.loads(path.read_text(encoding="utf-8"))


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--base-index", type=Path, required=True)
    parser.add_argument("--expanded-corpus", type=Path, required=True)
    parser.add_argument("--expanded-index", type=Path, required=True)
    parser.add_argument("--subword", type=Path, required=True)
    parser.add_argument("--base-metrics", type=Path, required=True)
    parser.add_argument("--expanded-metrics", type=Path, required=True)
    parser.add_argument("--final", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()

    cases = read(args.cases)
    base_index = read(args.base_index)
    expanded_corpus = read(args.expanded_corpus)
    expanded_index = read(args.expanded_index)
    subword = read(args.subword)
    base_metrics = read(args.base_metrics)
    expanded_metrics = read(args.expanded_metrics)
    final_metrics = read(args.final / "metrics.json")
    gates = read(args.final / "gates.json")
    selection = read(args.final / "selection.json")
    benchmark = read(args.final / "benchmark.json")
    if gates["all_passed"] or gates["product_shadow_allowed"]:
        raise RuntimeError("closure expected blocked product shadow while gates fail")
    if not cases["candidate_independent"]:
        raise RuntimeError("candidate-independent labels are required")
    if not base_index["train_only"] or not expanded_index["train_only"]:
        raise RuntimeError("phrase indexes must be train-only")
    if subword["heldout_used_for_training"]:
        raise RuntimeError("subword model used held-out data")

    result = {
        "schema": "cnime-nextword-phrase-roadmap-result-v1",
        "milestones": {
            "Q1.2": {
                "status": "complete",
                "candidate_independent": True,
                "splits": cases["splits"],
            },
            "Q1.3": {
                "status": "complete",
                "base_index": base_index,
                "expanded_training": {
                    "sentences": expanded_corpus["deduplication"][
                        "admitted_split_counts"
                    ]["train"],
                    "tokens": sum(
                        domain["train"]["tokens"]
                        for domain in expanded_corpus["domains"].values()
                    ),
                    "split_leakage_count": expanded_corpus["deduplication"][
                        "split_leakage_count"
                    ],
                },
                "expanded_index": expanded_index,
            },
            "Q1.4": {
                "status": "complete-offline-blocked",
                "subword": subword,
                "ranker_selection": selection,
                "base_metrics": base_metrics,
                "expanded_metrics": expanded_metrics,
                "final_metrics": final_metrics,
            },
            "Q1.5": {
                "status": "blocked-by-offline-gates",
                "protocol_minor_2_implemented": False,
                "product_pointer_changed": False,
                "manual_host_test_run": False,
            },
        },
        "gates": gates,
        "benchmark": benchmark,
        "decision": {
            "product_shadow_allowed": False,
            "reason": "offline recall, multiword, Top-3 and active-memory gates failed",
            "current_product_unchanged": True,
        },
    }
    args.out.mkdir(parents=True, exist_ok=True)
    output = args.out / "result.json"
    output.write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    summary = f"""# Q1.2-Q1.5 closure

- Q1.2 candidate-independent cases: `{cases["splits"]["test"]["cases"]}` test cases.
- Q1.3 expanded train: `{result["milestones"]["Q1.3"]["expanded_training"]["tokens"]}` tokens.
- Final Oracle@128: `{final_metrics["oracle_recall_at_128"]["overall"]:.2f}%`.
- Final K48 recall: `{final_metrics["recall_at_48"]["overall"]:.2f}%`.
- Final exact Top-3: `{final_metrics["exact_top3"]["overall"]:.2f}%`.
- Final multi-reference Hit@3: `{final_metrics["multi_reference_hit_at_3"]:.2f}%`.
- Product shadow: blocked; protocol and current pointers unchanged.
"""
    (args.out / "summary.md").write_text(summary, encoding="utf-8")
    print(json.dumps(result["decision"], ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
