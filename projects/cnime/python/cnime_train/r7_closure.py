"""R7 different-source frozen closure and efficiency accounting."""

from __future__ import annotations

from collections import Counter, defaultdict
from collections.abc import Mapping, Sequence


SPANS = ("two", "three")


def _case_map(
    report: Mapping[str, object],
) -> dict[str, Mapping[str, object]]:
    rows = report.get("case_results")
    if not isinstance(rows, Sequence):
        raise ValueError("R7 Rust report has no per-case ledger")
    result = {}
    for row in rows:
        if not isinstance(row, Mapping):
            raise ValueError("R7 per-case ledger row is invalid")
        case_id = str(row["case_id"])
        if case_id in result:
            raise ValueError(f"duplicate R7 ledger case: {case_id}")
        result[case_id] = row
    return result


def _hit(
    row: Mapping[str, object], span: str
) -> Mapping[str, object] | None:
    value = row.get(span)
    if value is None:
        return None
    if not isinstance(value, Mapping):
        raise ValueError(f"R7 {span} case hit is invalid")
    return value


def close_r7(
    *,
    seal: Mapping[str, object],
    gate: Mapping[str, object],
    receipt: Mapping[str, object],
    generation: Mapping[str, object],
    r4: Mapping[str, object],
    r7: Mapping[str, object],
    cases: Mapping[str, Mapping[str, object]],
) -> dict[str, object]:
    if not (r4.get("split") == r7.get("split") == "r7-frozen"):
        raise ValueError("R7 closure requires paired frozen reports")
    before = _case_map(r4)
    after = _case_map(r7)
    if before.keys() != after.keys() or before.keys() != cases.keys():
        raise ValueError("R7 closure case identities differ")
    resource = seal.get("resource_gate")
    if not isinstance(resource, Mapping):
        raise ValueError("R7 resource gate is missing")

    paired: dict[str, object] = {}
    domain: dict[str, dict[str, Counter[str]]] = defaultdict(
        lambda: {span: Counter() for span in SPANS}
    )
    no_regression = True
    positive_each_span = True
    examples: dict[str, list[dict[str, object]]] = {
        "selected_gain": [],
        "raw_gain_selected_miss": [],
        "retrieval_miss": [],
    }
    for span in SPANS:
        counts = Counter()
        selected_wins = selected_losses = raw_wins = raw_losses = 0
        for case_id in sorted(before):
            old = _hit(before[case_id], span)
            new = _hit(after[case_id], span)
            if (old is None) != (new is None):
                raise ValueError(f"R7 {span} eligibility differs: {case_id}")
            if old is None or new is None:
                continue
            selected_wins += int(
                not bool(old["selected"]) and bool(new["selected"])
            )
            selected_losses += int(
                bool(old["selected"]) and not bool(new["selected"])
            )
            raw_wins += int(not bool(old["raw"]) and bool(new["raw"]))
            raw_losses += int(bool(old["raw"]) and not bool(new["raw"]))
            if bool(old["selected"]) and not bool(new["selected"]):
                label = "selected_regression"
            elif not bool(old["selected"]) and bool(new["selected"]):
                label = "selected_gain"
            elif bool(old["raw"]) and not bool(new["raw"]):
                label = "raw_regression"
            elif not bool(old["raw"]) and bool(new["raw"]):
                label = "raw_gain_selected_miss"
            elif bool(new["selected"]):
                label = "selected_retained"
            elif bool(new["raw"]):
                label = "raw_hit_selected_miss"
            else:
                label = "retrieval_miss"
            counts[label] += 1
            row = cases[case_id]
            domain_name = str(row["domain"])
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
        no_regression = (
            no_regression and selected_losses == 0 and raw_losses == 0
        )
        positive_each_span = positive_each_span and selected_wins > 0
        paired[span] = {
            "eligible": sum(counts.values()),
            "selected_wins": selected_wins,
            "selected_losses": selected_losses,
            "delta_selected_hits": selected_wins - selected_losses,
            "raw_wins": raw_wins,
            "raw_losses": raw_losses,
            "delta_raw_hits": raw_wins - raw_losses,
            "classes": dict(sorted(counts.items())),
        }

    validation_gate = (
        gate.get("validation_gates_passed") is True
        and all(
            gate.get("validation_checks", {}).get(name) is True
            for name in (
                "no_selected_regression",
                "no_raw_regression",
                "minimum_two_selected_gain",
                "minimum_three_selected_gain",
            )
        )
    )
    resource_gate = (
        int(r7["maximum_selected_pool_size"])
        <= int(resource["maximum_pool"])
        and int(r7["mapped_bytes"])
        <= int(resource["preferred_standard_bytes"])
        and int(r7["peak_working_set_bytes"])
        <= int(resource["maximum_peak_working_set_bytes"])
        and float(r7["cases_per_second"])
        >= float(resource["minimum_rust_cases_per_second"])
    )
    source_independent = (
        gate.get("source_family_independent") is True
        and receipt.get("source_family_independent") is True
        and seal.get("different_source_family") is True
    )
    promoted = (
        validation_gate
        and no_regression
        and positive_each_span
        and resource_gate
        and source_independent
    )
    return {
        "schema": "cnime-nextword-r7-closure-v1",
        "milestone": "M0.8/Q1.5-R7-08",
        "status": "promoted" if promoted else "completed_not_promoted",
        "frozen_used_for_selection": False,
        "paired_r4_vs_r7": paired,
        "domain_error_ledger": {
            domain_name: {
                span: dict(sorted(counts.items()))
                for span, counts in spans.items()
            }
            for domain_name, spans in sorted(domain.items())
        },
        "examples": examples,
        "efficiency": {
            "r4_cases_per_second": r4["cases_per_second"],
            "r7_cases_per_second": r7["cases_per_second"],
            "throughput_ratio": float(r7["cases_per_second"])
            / float(r4["cases_per_second"]),
            "r4_mapped_bytes": r4["mapped_bytes"],
            "r7_mapped_bytes": r7["mapped_bytes"],
            "r7_peak_working_set_bytes": r7["peak_working_set_bytes"],
            "maximum_selected_pool_size": r7[
                "maximum_selected_pool_size"
            ],
        },
        "gates": {
            "validation_plus_50_plus_23_passed": validation_gate,
            "frozen_no_raw_or_selected_regression": no_regression,
            "frozen_positive_lift_each_span": positive_each_span,
            "resource_gate_passed": resource_gate,
            "different_source_family_confirmed": source_independent,
            "promotion_allowed": promoted,
        },
        "generation": {
            "device": generation["device"],
            "device_name": generation["device_name"],
            "cases_per_second": generation["cases_per_second"],
            "candidate_config_sha256": generation[
                "candidate_config_sha256"
            ],
            "domain_compatibility": generation["domain_compatibility"],
            "runtime_compatibility": generation["runtime_compatibility"],
        },
        "receipt": {
            "opened_once": receipt["opened_once"],
            "used_for_selection": receipt["used_for_selection"],
        },
        "next_work": [
            "R8 error-ledger-driven long-tail coverage without core displacement",
            "compact context evidence to reduce mmap bytes per gained hit",
            "separate query-domain teacher id in the next model training cycle",
        ],
    }
