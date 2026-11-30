"""Paired R6 frozen evaluation closure and error-ledger accounting."""

from __future__ import annotations

from collections import Counter, defaultdict
from collections.abc import Mapping, Sequence


SPANS = ("two", "three")


def _case_map(
    report: Mapping[str, object],
) -> dict[str, Mapping[str, object]]:
    rows = report.get("case_results")
    if not isinstance(rows, Sequence):
        raise ValueError("R6 Rust report has no per-case ledger")
    result = {}
    for row in rows:
        if not isinstance(row, Mapping):
            raise ValueError("R6 per-case ledger row is invalid")
        case_id = str(row["case_id"])
        if case_id in result:
            raise ValueError(f"duplicate R6 ledger case: {case_id}")
        result[case_id] = row
    return result


def _hit(
    row: Mapping[str, object], span: str
) -> Mapping[str, object] | None:
    value = row.get(span)
    if value is None:
        return None
    if not isinstance(value, Mapping):
        raise ValueError(f"R6 {span} case hit is invalid")
    return value


def classify_pair(
    before: Mapping[str, object],
    after: Mapping[str, object],
) -> str:
    old_raw = bool(before["raw"])
    old_selected = bool(before["selected"])
    new_raw = bool(after["raw"])
    new_selected = bool(after["selected"])
    if old_selected and not new_selected:
        return "selected_regression"
    if not old_selected and new_selected:
        return "selected_gain"
    if new_selected:
        return "selected_retained"
    if new_raw:
        return "r6_raw_hit_selected_miss"
    if old_raw and not new_raw:
        return "raw_regression"
    return "retrieval_miss"


def close_r6(
    *,
    seal: Mapping[str, object],
    gate: Mapping[str, object],
    receipt: Mapping[str, object],
    generation: Mapping[str, object],
    r4: Mapping[str, object],
    r6: Mapping[str, object],
    cases: Mapping[str, Mapping[str, object]],
) -> dict[str, object]:
    if not (r4.get("split") == r6.get("split") == "r6-frozen"):
        raise ValueError("R6 closure requires paired frozen reports")
    before = _case_map(r4)
    after = _case_map(r6)
    if before.keys() != after.keys() or before.keys() != cases.keys():
        raise ValueError("R6 closure case identities differ")
    promotion = seal["promotion_gate"]
    if not isinstance(promotion, Mapping):
        raise ValueError("R6 promotion gate is missing")

    paired: dict[str, object] = {}
    domain: dict[str, dict[str, Counter[str]]] = defaultdict(
        lambda: {span: Counter() for span in SPANS}
    )
    classes = {span: Counter() for span in SPANS}
    examples: dict[str, list[dict[str, object]]] = {
        label: []
        for label in (
            "selected_regression",
            "selected_gain",
            "r6_raw_hit_selected_miss",
            "retrieval_miss",
        )
    }
    no_regression = True
    for span in SPANS:
        eligible = wins = losses = raw_wins = raw_losses = 0
        for case_id in sorted(before):
            old = _hit(before[case_id], span)
            new = _hit(after[case_id], span)
            if (old is None) != (new is None):
                raise ValueError(f"R6 {span} eligibility differs: {case_id}")
            if old is None or new is None:
                continue
            eligible += 1
            label = classify_pair(old, new)
            classes[span][label] += 1
            wins += int(label == "selected_gain")
            losses += int(label == "selected_regression")
            raw_wins += int(not bool(old["raw"]) and bool(new["raw"]))
            raw_losses += int(bool(old["raw"]) and not bool(new["raw"]))
            row = cases[case_id]
            domain_name = str(row["domain"])
            domain[domain_name][span]["eligible"] += 1
            domain[domain_name][span][label] += 1
            if label in examples and len(examples[label]) < 24:
                examples[label].append(
                    {
                        "case_id": case_id,
                        "domain": domain_name,
                        "span": span,
                        "context_tokens": row["context_tokens"],
                        "gold": row["gold"][span],
                    }
                )
        no_regression = no_regression and losses == 0 and raw_losses == 0
        paired[span] = {
            "eligible": eligible,
            "selected_wins": wins,
            "selected_losses": losses,
            "delta_selected_hits": wins - losses,
            "raw_wins": raw_wins,
            "raw_losses": raw_losses,
            "delta_raw_hits": raw_wins - raw_losses,
            "classes": dict(sorted(classes[span].items())),
        }

    two_gate = int(paired["two"]["delta_selected_hits"]) >= int(
        promotion["minimum_two_selected_gain_hits"]
    )
    three_gate = int(paired["three"]["delta_selected_hits"]) >= int(
        promotion["minimum_three_selected_gain_hits"]
    )
    quality_thresholds = no_regression and two_gate and three_gate
    source_independent = gate.get("source_family_independent") is True
    resource_gate = (
        int(r6["maximum_selected_pool_size"])
        <= int(promotion["maximum_pool"])
        and int(r6["mapped_bytes"])
        <= int(promotion["maximum_compact_bytes"])
        and float(r6["cases_per_second"])
        >= float(promotion["minimum_rust_cases_per_second"])
    )
    product_shadow = quality_thresholds and resource_gate and source_independent
    return {
        "schema": "cnime-nextword-r6-closure-v1",
        "milestone": "M0.8/Q1.5-R6-06",
        "status": "promoted" if product_shadow else "completed_not_promoted",
        "frozen_used_for_selection": False,
        "paired_r4_vs_r6": paired,
        "domain_error_ledger": {
            domain_name: {
                span: dict(sorted(counts.items()))
                for span, counts in spans.items()
            }
            for domain_name, spans in sorted(domain.items())
        },
        "examples": examples,
        "gates": {
            "no_raw_or_selected_regression": no_regression,
            "minimum_two_selected_gain": two_gate,
            "minimum_three_selected_gain": three_gate,
            "quality_thresholds_passed": quality_thresholds,
            "resource_gate_passed": resource_gate,
            "different_source_family_confirmed": source_independent,
            "product_shadow_allowed": product_shadow,
        },
        "generation": {
            "device": generation["device"],
            "device_name": generation["device_name"],
            "cases_per_second": generation["cases_per_second"],
            "candidate_config_sha256": generation[
                "candidate_config_sha256"
            ],
        },
        "receipt": {
            "opened_once": receipt["opened_once"],
            "used_for_selection": receipt["used_for_selection"],
        },
        "next_work": [
            "different-source-family untouched frozen confirmation",
            "three-token association and boundary coverage",
            "learned raw-to-selected shortlist replacement policy",
        ],
    }
