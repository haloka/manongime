"""Validation-first closure policy for the Q1.5 R3 retrieval round."""

from __future__ import annotations

from collections.abc import Mapping


def close_r3(
    span_selection: Mapping[str, object],
    ranker_training: Mapping[str, object],
    ranker_selection: Mapping[str, object],
    index_composition: Mapping[str, object],
    *,
    maximum_index_bytes: int = 160 * 1024 * 1024,
    maximum_raw_pool_size: float = 512.0,
) -> dict[str, object]:
    if (
        span_selection.get("schema")
        != "cnime-nextword-span-pool-selection-v1"
        or span_selection.get("selection_split") != "validation"
        or span_selection.get("test_used_for_selection") is not False
    ):
        raise ValueError("invalid R3 span-pool validation evidence")
    if (
        ranker_training.get("schema")
        != "cnime-nextword-shortlist-ftrl-v1-training"
        or ranker_training.get("train_only") is not True
        or ranker_training.get("heldout_used_for_training") is not False
        or ranker_training.get("test_read") is not False
    ):
        raise ValueError("invalid R3 shortlist training evidence")
    if (
        ranker_selection.get("schema")
        != "cnime-nextword-shortlist-ftrl-v1-selection"
        or ranker_selection.get("selection_split") != "validation"
        or ranker_selection.get("test_used_for_selection") is not False
    ):
        raise ValueError("invalid R3 shortlist selection evidence")
    if (
        index_composition.get("schema")
        != "cnime-phrase-index-composition-v1-manifest"
        or index_composition.get("train_only") is not True
        or index_composition.get("heldout_used_for_training") is not False
    ):
        raise ValueError("invalid R3 composed index evidence")

    raw = span_selection["quota_fit"]["raw_pool_metrics"]  # type: ignore[index]
    selected = ranker_selection["selected"]
    trials = ranker_selection["trials"]
    heuristic = next(
        trial
        for trial in trials  # type: ignore[union-attr]
        if abs(float(trial["alpha"])) <= 1e-12
    )
    selected_recall = selected["selected_recall"]  # type: ignore[index]
    heuristic_recall = heuristic["metrics"]["selected_recall"]
    selected_multi = (
        float(selected_recall["two"])
        + 1.25 * float(selected_recall["three"])
    )
    heuristic_multi = (
        float(heuristic_recall["two"])
        + 1.25 * float(heuristic_recall["three"])
    )
    quality_gates = {
        "raw_two_recall_at_least_25pct": (
            float(raw["recall"]["two"]) >= 0.25
        ),
        "raw_three_recall_at_least_12pct": (
            float(raw["recall"]["three"]) >= 0.12
        ),
        "shortlist_ranker_selected": bool(
            ranker_selection["ranker_selected"]
        ),
        "shortlist_multi_recall_improved": (
            selected_multi > heuristic_multi + 1e-12
        ),
        "shortlist_one_recall_not_regressed": (
            float(selected_recall["one"])
            >= float(heuristic_recall["one"]) - 0.002
        ),
    }
    resource_gates = {
        "index_at_most_160_mib": (
            int(index_composition["bytes"]) <= maximum_index_bytes
        ),
        "raw_two_pool_at_most_512": (
            float(raw["average_pool_size"]["two"])
            <= maximum_raw_pool_size
        ),
        "raw_three_pool_at_most_512": (
            float(raw["average_pool_size"]["three"])
            <= maximum_raw_pool_size
        ),
        "shortlist_model_at_most_8_mib": (
            int(ranker_training["model_bytes"]) <= 8 * 1024 * 1024
        ),
    }
    quality_passed = all(quality_gates.values())
    resource_passed = all(resource_gates.values())
    frozen_test_allowed = quality_passed and resource_passed
    return {
        "schema": "cnime-q1.5-r3-roadmap-closure-v1",
        "milestone": "M0.8/Q1.5-R3",
        "validation_first": True,
        "test_read": False,
        "quality_gates": quality_gates,
        "resource_gates": resource_gates,
        "quality_gates_passed": quality_passed,
        "resource_gates_passed": resource_passed,
        "frozen_test_allowed": frozen_test_allowed,
        "frozen_test_action": (
            "eligible_after_resource_compression"
            if quality_passed and not resource_passed
            else (
                "eligible"
                if frozen_test_allowed
                else "not_read_validation_quality_failed"
            )
        ),
        "product_shadow_allowed": frozen_test_allowed,
        "product_mutations": {
            "ipc_changed": False,
            "install_payload_changed": False,
            "model_pointer_changed": False,
            "dictionary_pointer_changed": False,
            "three_host_manual_gate_required": False,
        },
        "evidence_summary": {
            "raw_pool_recall": raw["recall"],
            "raw_average_pool_size": raw["average_pool_size"],
            "index_bytes": int(index_composition["bytes"]),
            "index_limit_bytes": maximum_index_bytes,
            "shortlist_selected_alpha": ranker_selection[
                "selected_alpha"
            ],
            "shortlist_heuristic_recall": heuristic_recall,
            "shortlist_selected_recall": selected_recall,
            "shortlist_model_bytes": ranker_training["model_bytes"],
        },
        "next_priority": [
            "distill the 128-seed and order-2 retrieval union into compact tables",
            "bound raw two- and three-word pools before shortlist scoring",
            "encode compact tables for the Rust batch runtime",
            "read frozen test only after validation quality and resource gates pass",
        ],
    }
