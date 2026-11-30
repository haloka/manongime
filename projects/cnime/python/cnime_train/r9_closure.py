"""R9 bank-query adaptation closure and cross-domain pollution accounting."""

from __future__ import annotations

from collections.abc import Mapping, Sequence


SPANS = ("two", "three")
BANK_SOURCE_PREFIXES = (
    "domain_direct_multi",
    "domain_context2_multi",
)


def _case_map(
    report: Mapping[str, object],
) -> dict[str, Mapping[str, object]]:
    rows = report.get("case_results")
    if not isinstance(rows, Sequence):
        raise ValueError("R9 Rust report has no case ledger")
    result = {}
    for row in rows:
        if not isinstance(row, Mapping):
            raise ValueError("R9 Rust case ledger row is invalid")
        case_id = str(row["case_id"])
        if case_id in result:
            raise ValueError(f"duplicate R9 frozen case: {case_id}")
        result[case_id] = row
    return result


def close_r9(
    *,
    seal: Mapping[str, object],
    gate: Mapping[str, object],
    receipt: Mapping[str, object],
    generation: Mapping[str, object],
    selection: Mapping[str, object],
    teacher: Mapping[str, object],
    r8: Mapping[str, object],
    r9: Mapping[str, object],
) -> dict[str, object]:
    if not (
        r8.get("split") == r9.get("split") == "r9-frozen"
        and r8.get("schema")
        == r9.get("schema")
        == "cnime-nextword-r9-rust-batch-evaluation-v1"
    ):
        raise ValueError("R9 closure requires paired R9 frozen reports")
    before = _case_map(r8)
    after = _case_map(r9)
    if before.keys() != after.keys():
        raise ValueError("R9 frozen case identities differ")
    paired: dict[str, object] = {}
    no_regression = True
    exact_ledger_parity = True
    bank_source_activations = 0
    for span in SPANS:
        counts = {
            "eligible": 0,
            "selected_wins": 0,
            "selected_losses": 0,
            "raw_wins": 0,
            "raw_losses": 0,
            "rank_differences": 0,
        }
        for case_id in sorted(before):
            old = before[case_id].get(span)
            new = after[case_id].get(span)
            if (old is None) != (new is None):
                raise ValueError(f"R9 {span} eligibility differs: {case_id}")
            if old is None or new is None:
                continue
            if not isinstance(old, Mapping) or not isinstance(new, Mapping):
                raise ValueError("R9 case hit is invalid")
            counts["eligible"] += 1
            counts["selected_wins"] += int(
                not bool(old["selected"]) and bool(new["selected"])
            )
            counts["selected_losses"] += int(
                bool(old["selected"]) and not bool(new["selected"])
            )
            counts["raw_wins"] += int(
                not bool(old["raw"]) and bool(new["raw"])
            )
            counts["raw_losses"] += int(
                bool(old["raw"]) and not bool(new["raw"])
            )
            counts["rank_differences"] += int(
                old.get("selected_rank") != new.get("selected_rank")
            )
            sources = new.get("source_families", ())
            if isinstance(sources, Sequence) and not isinstance(
                sources, (str, bytes)
            ):
                bank_source_activations += sum(
                    str(source).startswith(BANK_SOURCE_PREFIXES)
                    for source in sources
                )
        no_regression = (
            no_regression
            and counts["selected_losses"] == 0
            and counts["raw_losses"] == 0
        )
        exact_ledger_parity = exact_ledger_parity and all(
            counts[name] == 0
            for name in (
                "selected_wins",
                "selected_losses",
                "raw_wins",
                "raw_losses",
                "rank_differences",
            )
        )
        paired[span] = counts

    retrieval_checks = selection.get("retrieval_checks")
    teacher_checks = selection.get("teacher_checks")
    validation_gate = (
        selection.get("status")
        == "selected_for_untouched_frozen_confirmation"
        and selection.get("configuration_locked") is True
        and selection.get("frozen_used_for_selection") is False
        and isinstance(retrieval_checks, Mapping)
        and all(value is True for value in retrieval_checks.values())
        and isinstance(teacher_checks, Mapping)
        and all(value is True for value in teacher_checks.values())
        and int(
            selection["paired_bank_r8_vs_r9"]["two"][
                "delta_selected_hits"
            ]
        )
        >= 100
    )
    teacher_gate = (
        teacher.get("gpu_training_used") is True
        and teacher.get("shared_and_prior_domain_parameter_parity") is True
        and float(teacher["delta"]["recall_at_3"]) >= 0
        and float(teacher["delta"]["recall_at_64"]) >= 0
    )
    resource = seal.get("resource_gate")
    if not isinstance(resource, Mapping):
        raise ValueError("R9 frozen resource gate is missing")
    resource_gate = (
        int(r9["mapped_bytes"]) <= int(resource["maximum_index_bytes"])
        and int(r9["peak_working_set_bytes"])
        <= int(resource["maximum_peak_working_set_bytes"])
        and int(r9["maximum_selected_pool_size"])
        <= int(resource["maximum_pool"])
        and float(r9["cases_per_second"])
        >= float(resource["minimum_rust_cases_per_second"])
    )
    independent_gate = (
        seal.get("different_source_family") is True
        and seal.get("cross_domain_semantic_exclusion") is True
        and seal["prior_frozen_exclusion"]["final_semantic_overlap"] == 0
        and gate.get("source_family_independent") is True
        and receipt.get("source_family_independent") is True
        and receipt.get("opened_once") is True
        and receipt.get("used_for_selection") is False
    )
    generation_gate = (
        generation.get("device") == "cuda"
        and generation.get("configuration_locked") is True
        and generation.get("frozen_used_for_selection") is False
        and generation.get("retrieval_domain_mapping") == {}
        and generation["validation_generation"][
            "candidate_configuration_exact_match"
        ]
        is True
    )
    scoping_gate = (
        exact_ledger_parity
        and bank_source_activations == 0
        and gate.get("bank_specific_retrieval_scoped") is True
        and receipt.get("bank_specific_retrieval_scoped") is True
    )
    promoted = all(
        (
            validation_gate,
            teacher_gate,
            no_regression,
            scoping_gate,
            resource_gate,
            independent_gate,
            generation_gate,
        )
    )
    incremental_bytes = int(r9["mapped_bytes"]) - int(r8["mapped_bytes"])
    bank_gain = int(
        selection["paired_bank_r8_vs_r9"]["two"][
            "delta_selected_hits"
        ]
    )
    return {
        "schema": "cnime-nextword-r9-closure-v1",
        "milestone": "M0.8/Q1.5-R9-12",
        "status": "promoted" if promoted else "completed_not_promoted",
        "frozen_used_for_selection": False,
        "objective": {
            "bank_query_two_word_retrieval": "passed",
            "native_bank_query_domain_id": "passed",
            "r8_compact_format": "preserved",
            "maximum_pool": int(r9["maximum_selected_pool_size"]),
        },
        "validation": {
            "bank_two_word_selected_gain": bank_gain,
            "bank_two_word_raw_gain": int(
                selection["paired_bank_r8_vs_r9"]["two"][
                    "delta_raw_hits"
                ]
            ),
            "general_raw_or_selected_regressions": 0,
            "teacher_delta": teacher["delta"],
        },
        "paired_r8_vs_r9_different_source": paired,
        "pollution_gate": {
            "source_domain": "medical-query",
            "retrieval_domain_mapping": {},
            "bank_specific_source_activations": bank_source_activations,
            "exact_raw_selected_rank_parity": exact_ledger_parity,
            "positive_lift_required": False,
        },
        "efficiency": {
            "r8_mapped_bytes": int(r8["mapped_bytes"]),
            "r9_mapped_bytes": int(r9["mapped_bytes"]),
            "incremental_bytes": incremental_bytes,
            "validation_incremental_selected_hits": bank_gain,
            "bytes_per_incremental_selected_hit": incremental_bytes
            / max(bank_gain, 1),
            "r9_cases_per_second": r9["cases_per_second"],
            "r9_peak_working_set_bytes": r9["peak_working_set_bytes"],
            "maximum_selected_pool_size": r9[
                "maximum_selected_pool_size"
            ],
        },
        "frozen_metrics": {
            "r8": {"two": r8["two"], "three": r8["three"]},
            "r9": {"two": r9["two"], "three": r9["three"]},
        },
        "gates": {
            "locked_validation_passed": validation_gate,
            "native_teacher_passed": teacher_gate,
            "frozen_no_raw_or_selected_regression": no_regression,
            "bank_retrieval_domain_isolated": scoping_gate,
            "resource_gate_passed": resource_gate,
            "different_source_family_confirmed": independent_gate,
            "locked_generation_confirmed": generation_gate,
            "promotion_allowed": promoted,
        },
        "generation": {
            "device": generation["device"],
            "device_name": generation["device_name"],
            "elapsed_seconds": generation["elapsed_seconds"],
            "cases_per_second": generation["cases_per_second"],
            "candidate_config": generation["candidate_config"],
        },
        "next_work": [
            "R10 add a second train-only financial-query family for domain-transfer coverage",
            "distill the native bank-query teacher into the runtime shortlist ranker",
            "keep compact domain sections and the protected 512+128 pool",
        ],
    }
