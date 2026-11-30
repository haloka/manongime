"""Closure policy for Q1.5 R5 independent frozen evaluation."""

from __future__ import annotations

from collections.abc import Mapping


def _span_rate(result: Mapping[str, object], span: str, field: str) -> float:
    value = result[span]
    assert isinstance(value, Mapping)
    eligible = int(value["eligible"])
    return int(value[field]) / eligible if eligible else 0.0


def close_r5(
    *,
    seal: Mapping[str, object],
    gate: Mapping[str, object],
    receipt: Mapping[str, object],
    ledger: Mapping[str, object],
    overlay: Mapping[str, object],
    index: Mapping[str, object],
    benchmark: Mapping[str, object],
    validation_python: Mapping[str, object],
    validation_rust: Mapping[str, object],
    frozen_r4: Mapping[str, object],
    frozen_r5: Mapping[str, object],
) -> dict[str, object]:
    integrity = {
        "independent_frozen_sealed_before_selection": (
            seal.get("schema") == "cnime-nextword-r5-frozen-seal-v1"
            and seal.get("candidate_independent") is True
            and seal.get("used_for_selection") is False
        ),
        "unlock_after_gates": (
            gate.get("validation_gates_passed") is True
            and gate.get("resource_gates_passed") is True
            and gate.get("configuration_locked") is True
        ),
        "opened_once": (
            receipt.get("opened_once") is True
            and receipt.get("used_for_selection") is False
        ),
        "ledger_validation_only": (
            ledger.get("selection_split") == "validation"
            and ledger.get("new_frozen_read") is False
        ),
        "overlay_train_only": (
            overlay.get("train_only") is True
            and overlay.get("validation_used_for_inventory") is False
            and overlay.get("new_frozen_read") is False
        ),
    }
    validation = {
        "quality_floor": validation_python.get("quality_floor_passed") is True,
        "pool_limit": validation_python.get("candidate_pool_gate_passed") is True,
        "rust_two_raw_parity": int(validation_rust["two"]["raw_hits"])
        == int(validation_python["upper_hits"]["two"]),
        "rust_two_selected_parity": int(validation_rust["two"]["selected_hits"])
        == int(validation_python["hits"]["two"]),
        "rust_three_raw_parity": int(validation_rust["three"]["raw_hits"])
        == int(validation_python["upper_hits"]["three"]),
        "rust_three_selected_parity": int(
            validation_rust["three"]["selected_hits"]
        )
        == int(validation_python["hits"]["three"]),
    }
    resources = {
        "index_size": index.get("size_gate_passed") is True,
        "query_memory": benchmark.get("memory_gate_passed") is True,
        "batch_memory": int(validation_rust["peak_working_set_bytes"])
        <= 320 * 1024 * 1024,
        "batch_throughput": float(validation_rust["cases_per_second"]) >= 20.0,
        "pool_limit": int(validation_rust["maximum_selected_pool_size"]) <= 512,
    }
    if frozen_r4.get("split") != "r5-frozen" or frozen_r5.get("split") != "r5-frozen":
        raise ValueError("R5 closure requires paired new-frozen results")
    if int(frozen_r4["cases"]) != int(frozen_r5["cases"]):
        raise ValueError("paired R5 frozen case counts differ")
    paired = {}
    no_regression = True
    total_delta = 0
    for span in ("two", "three"):
        if int(frozen_r4[span]["eligible"]) != int(frozen_r5[span]["eligible"]):
            raise ValueError(f"paired R5 frozen {span} eligibility differs")
        before = _span_rate(frozen_r4, span, "selected_hits")
        after = _span_rate(frozen_r5, span, "selected_hits")
        delta_hits = int(frozen_r5[span]["selected_hits"]) - int(
            frozen_r4[span]["selected_hits"]
        )
        paired[span] = {
            "eligible": int(frozen_r5[span]["eligible"]),
            "r4_raw_recall": _span_rate(frozen_r4, span, "raw_hits"),
            "r4_selected_recall": before,
            "r5_raw_recall": _span_rate(frozen_r5, span, "raw_hits"),
            "r5_selected_recall": after,
            "delta_selected_hits": delta_hits,
            "delta_percentage_points": 100.0 * (after - before),
        }
        no_regression = no_regression and delta_hits >= 0
        total_delta += delta_hits
    longtail_gain = no_regression and total_delta > 0
    external_candidates_excluded = (
        receipt.get("evaluation_session") == "retrieval-only-r4-vs-r5"
    )
    completed = (
        all(integrity.values())
        and all(validation.values())
        and all(resources.values())
        and int(frozen_r5["cases"]) == int(seal["cases"]["count"])
    )
    return {
        "schema": "cnime-nextword-r5-roadmap-closure-v1",
        "milestone": "M0.8/Q1.5-R5",
        "status": "completed" if completed else "blocked",
        "integrity_gates": integrity,
        "integrity_gates_passed": all(integrity.values()),
        "validation_gates": validation,
        "validation_gates_passed": all(validation.values()),
        "resource_gates": resources,
        "resource_gates_passed": all(resources.values()),
        "independent_frozen": {
            "cases": int(frozen_r5["cases"]),
            "paired_r4_vs_r5": paired,
            "no_regression": no_regression,
            "total_delta_selected_hits": total_delta,
            "longtail_gain_proven": longtail_gain,
            "external_candidates_excluded": external_candidates_excluded,
        },
        "longtail_overlay_action": (
            "retain_as_research_layer"
            if longtail_gain
            else "do_not_promote_no_independent_gain"
        ),
        "product_shadow_allowed": (
            completed and longtail_gain and not external_candidates_excluded
        ),
        "next_work": [
            "replace frequency tails with conditional-lift or learned direct association",
            "add independent-source train data for unseen boundary sequences",
            "generate aligned baseline and hybrid candidates for the independent frozen protocol",
        ],
    }
