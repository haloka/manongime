"""Read adopted causal/five-gram candidate rows and score pool coverage.

The validation-fitted fixed/dynamic quota selectors were retired after they
failed the one-word protection gates.  Pool selection now belongs to the
protected Rust 512+128 runtime; this module retains only format validation and
candidate-independent coverage metrics used by the current lineage.
"""

from __future__ import annotations

import json
from collections.abc import Mapping, Sequence
from pathlib import Path

from .phrase_retrieval import RetrievedCandidate


def load_hybrid_rows(
    path: Path,
    case_ids: set[str] | None = None,
) -> dict[str, dict[str, object]]:
    if case_ids is not None and not case_ids:
        raise ValueError("hybrid row case filter is empty")
    result = {}
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            if not raw.strip():
                continue
            value = json.loads(raw)
            case_id = str(value.get("case_id", ""))
            if (
                value.get("schema")
                not in {
                    "cnime-hybrid-beam-candidates-v1",
                    "cnime-nextword-r6-rust-batch-case-v1",
                }
                or not case_id
                or not isinstance(value.get("candidates"), list)
                and not isinstance(value.get("hybrid"), list)
            ):
                raise ValueError(f"{path}:{line_number}: invalid hybrid row")
            if "candidates" not in value:
                value = {**value, "candidates": value["hybrid"]}
            if case_ids is not None and case_id not in case_ids:
                continue
            if case_id in result:
                raise ValueError(
                    f"{path}:{line_number}: duplicate case {case_id}"
                )
            result[case_id] = value
            if case_ids is not None and len(result) == len(case_ids):
                break
    if not result:
        raise ValueError(f"{path}: no hybrid candidate rows")
    return result


def oracle_metrics(
    cases: Sequence[dict[str, object]],
    pools: Mapping[str, Sequence[RetrievedCandidate]],
) -> dict[str, object]:
    eligible = {"one": 0, "two": 0, "three": 0}
    hits = {"one": 0, "two": 0, "three": 0}
    overall = 0
    for case in cases:
        case_id = str(case["case_id"])
        if case_id not in pools:
            raise ValueError(f"missing candidate pool for case {case_id}")
        terms = {value.term for value in pools[case_id]}
        case_hit = False
        gold = case["gold"]
        if not isinstance(gold, Mapping):
            raise TypeError(f"case {case_id} has no gold mapping")
        for name in ("one", "two", "three"):
            target = gold.get(name)
            if target is None:
                continue
            eligible[name] += 1
            hit = str(target) in terms
            hits[name] += int(hit)
            case_hit = case_hit or hit
        overall += int(case_hit)
    recall = {
        name: hits[name] / eligible[name] if eligible[name] else 0.0
        for name in eligible
    }
    return {
        "cases": len(cases),
        "eligible": eligible,
        "hits": hits,
        "recall": recall,
        "overall_recall": overall / max(1, len(cases)),
        "multi_recall": (
            (hits["two"] + hits["three"])
            / max(1, eligible["two"] + eligible["three"])
        ),
    }
