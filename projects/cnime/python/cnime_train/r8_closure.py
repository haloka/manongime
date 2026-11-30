"""R8 different-source closure and context-evidence efficiency accounting."""

from __future__ import annotations

from collections import Counter, defaultdict
from collections.abc import Mapping, Sequence


SPANS = ("two", "three")


def _case_map(
    report: Mapping[str, object],
) -> dict[str, Mapping[str, object]]:
    rows = report.get("case_results")
    if not isinstance(rows, Sequence):
        raise ValueError("R8 Rust report has no per-case ledger")
    result = {}
    for row in rows:
        if not isinstance(row, Mapping):
            raise ValueError("R8 per-case ledger row is invalid")
        case_id = str(row["case_id"])
        if case_id in result:
            raise ValueError(f"duplicate R8 ledger case: {case_id}")
        result[case_id] = row
    return result


def _hit(
    row: Mapping[str, object], span: str
) -> Mapping[str, object] | None:
    value = row.get(span)
    if value is None:
        return None
    if not isinstance(value, Mapping):
        raise ValueError(f"R8 {span} case hit is invalid")
    return value


def close_r8(
    *,
    seal: Mapping[str, object],
    gate: Mapping[str, object],
    receipt: Mapping[str, object],
    generation: Mapping[str, object],
    selection: Mapping[str, object],
    r7_standard: Mapping[str, object],
    r7_lightweight: Mapping[str, object],
    r8: Mapping[str, object],
    cases: Mapping[str, Mapping[str, object]],
) -> dict[str, object]:
    if not (
        r7_standard.get("split")
        == r7_lightweight.get("split")
        == r8.get("split")
        == "r8-frozen"
    ):
        raise ValueError("R8 closure requires paired frozen reports")
    standard = _case_map(r7_standard)
    lightweight = _case_map(r7_lightweight)
    after = _case_map(r8)
    if not (
        standard.keys()
        == lightweight.keys()
        == after.keys()
        == cases.keys()
    ):
        raise ValueError("R8 closure case identities differ")
    resource = seal.get("resource_gate")
    if not isinstance(resource, Mapping):
        raise ValueError("R8 resource gate is missing")
    selected = selection.get("selected")
    if not isinstance(selected, Mapping):
        raise ValueError("R8 validation selection is missing")

    paired: dict[str, object] = {}
    domain: dict[str, dict[str, Counter[str]]] = defaultdict(
        lambda: {span: Counter() for span in SPANS}
    )
    examples: dict[str, list[dict[str, object]]] = {
        "selected_gain": [],
        "raw_gain_selected_miss": [],
        "retrieval_miss": [],
    }
    no_regression = True
    total_selected_gain = 0
    for span in SPANS:
        counts = Counter()
        selected_wins = selected_losses = raw_wins = raw_losses = 0
        for case_id in sorted(standard):
            old = _hit(standard[case_id], span)
            new = _hit(after[case_id], span)
            if (old is None) != (new is None):
                raise ValueError(f"R8 {span} eligibility differs: {case_id}")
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
            case = cases[case_id]
            domain_name = str(case["domain"])
            domain[domain_name][span][label] += 1
            if label in examples and len(examples[label]) < 24:
                examples[label].append(
                    {
                        "case_id": case_id,
                        "domain": domain_name,
                        "span": span,
                        "context_tokens": case["context_tokens"],
                        "gold": case["gold"][span],
                    }
                )
        delta_selected = selected_wins - selected_losses
        total_selected_gain += delta_selected
        no_regression = (
            no_regression and selected_losses == 0 and raw_losses == 0
        )
        paired[span] = {
            "eligible": sum(counts.values()),
            "selected_wins": selected_wins,
            "selected_losses": selected_losses,
            "delta_selected_hits": delta_selected,
            "raw_wins": raw_wins,
            "raw_losses": raw_losses,
            "delta_raw_hits": raw_wins - raw_losses,
            "classes": dict(sorted(counts.items())),
        }

    validation_checks = gate.get("validation_checks", {})
    validation_gate = (
        gate.get("validation_gates_passed") is True
        and isinstance(validation_checks, Mapping)
        and all(value is True for value in validation_checks.values())
        and selected.get("eligible") is True
    )
    standard_bytes = int(r7_standard["mapped_bytes"])
    lightweight_bytes = int(r7_lightweight["mapped_bytes"])
    r8_bytes = int(r8["mapped_bytes"])
    removed_bytes = standard_bytes - r8_bytes
    incremental_bytes = r8_bytes - lightweight_bytes
    selected_layout = selected.get("selection")
    if not isinstance(selected_layout, Mapping):
        raise ValueError("R8 selected layout is missing")
    context_entries = sum(
        int(value)
        for value in selected_layout.get("context_entries", {}).values()
    )
    validation_gain = int(selected["total_selected_gain"])
    resource_gate = (
        r8_bytes <= int(resource["maximum_index_bytes"])
        and int(r8["maximum_selected_pool_size"])
        <= int(resource["maximum_pool"])
        and int(r8["peak_working_set_bytes"])
        <= int(resource["maximum_peak_working_set_bytes"])
        and float(r8["cases_per_second"])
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
        and total_selected_gain > 0
        and removed_bytes > 0
        and resource_gate
        and source_independent
    )
    return {
        "schema": "cnime-nextword-r8-closure-v1",
        "milestone": "M0.8/Q1.5-R8-08",
        "status": "promoted" if promoted else "completed_not_promoted",
        "frozen_used_for_selection": False,
        "paired_r7_standard_vs_r8": paired,
        "domain_error_ledger": {
            domain_name: {
                span: dict(sorted(counts.items()))
                for span, counts in spans.items()
            }
            for domain_name, spans in sorted(domain.items())
        },
        "examples": examples,
        "efficiency": {
            "r7_standard_mapped_bytes": standard_bytes,
            "r7_lightweight_mapped_bytes": lightweight_bytes,
            "r8_mapped_bytes": r8_bytes,
            "bytes_removed_vs_r7_standard": removed_bytes,
            "size_reduction_ratio": removed_bytes / standard_bytes,
            "incremental_bytes_vs_r7_lightweight": incremental_bytes,
            "context_entries": context_entries,
            "bytes_per_context_entry": incremental_bytes
            / max(context_entries, 1),
            "validation_incremental_selected_hits": validation_gain,
            "validation_bytes_per_incremental_selected_hit": (
                incremental_bytes / max(validation_gain, 1)
            ),
            "frozen_incremental_selected_hits": total_selected_gain,
            "r7_standard_cases_per_second": r7_standard[
                "cases_per_second"
            ],
            "r8_cases_per_second": r8["cases_per_second"],
            "r8_peak_working_set_bytes": r8["peak_working_set_bytes"],
            "maximum_selected_pool_size": r8[
                "maximum_selected_pool_size"
            ],
        },
        "gates": {
            "locked_validation_passed": validation_gate,
            "frozen_no_raw_or_selected_regression": no_regression,
            "frozen_positive_total_lift": total_selected_gain > 0,
            "smaller_than_promoted_r7_standard": removed_bytes > 0,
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
            "R9 target bank-query two-word retrieval misses from train-only data",
            "preserve the R8 compact context representation and 640 pool bound",
            "train a native bank-query domain id before the next frozen source",
        ],
    }
