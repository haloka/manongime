"""Closure policy for Q1.5 R4 compact retrieval and frozen-test gating."""

from __future__ import annotations

from collections.abc import Mapping


def close_r4(
    validation: Mapping[str, object],
    index_manifest: Mapping[str, object],
    parity: Mapping[str, object],
    audit: Mapping[str, object],
    benchmark: Mapping[str, object],
    frozen_test: Mapping[str, object],
    *,
    full_test_status: str,
    full_test_seconds: float,
) -> dict[str, object]:
    if (
        validation.get("schema")
        != "cnime-nextword-r4-compact-pool-evaluation-v1"
        or validation.get("split") != "validation"
        or validation.get("test_read") is not False
        or validation.get("test_used_for_selection") is not False
    ):
        raise ValueError("invalid R4 compact validation evidence")
    if (
        index_manifest.get("schema")
        != "cnime-compact-phrase-index-v1-manifest"
        or index_manifest.get("test_read") is not False
        or index_manifest.get("mmap_layout") is not True
    ):
        raise ValueError("invalid R4 compact index evidence")
    if (
        parity.get("schema")
        != "cnime-compact-phrase-index-parity-v1"
        or parity.get("test_read") is not False
        or parity.get("mmap") is not True
    ):
        raise ValueError("invalid R4 Rust parity evidence")
    if (
        audit.get("structure_valid") is not True
        or audit.get("size_gate_passed") is not True
    ):
        raise ValueError("invalid R4 Rust audit evidence")
    if (
        benchmark.get("schema")
        != "cnime-compact-phrase-index-benchmark-v1"
        or benchmark.get("test_read") is not False
        or benchmark.get("mmap") is not True
    ):
        raise ValueError("invalid R4 Rust benchmark evidence")
    if (
        frozen_test.get("schema")
        != "cnime-nextword-r4-compact-pool-evaluation-v1"
        or frozen_test.get("split") != "test"
        or frozen_test.get("test_read") is not True
        or frozen_test.get("configuration_locked_before_test") is not True
        or frozen_test.get("test_used_for_selection") is not False
    ):
        raise ValueError("invalid R4 frozen-test evidence")
    if full_test_status not in {"completed", "timeout", "not_run"}:
        raise ValueError("invalid R4 full-test status")
    if full_test_seconds < 0.0:
        raise ValueError("invalid R4 full-test duration")

    validation_gates = {
        "two_recall_at_least_25pct": (
            float(validation["recall"]["two"]) >= 0.25  # type: ignore[index]
        ),
        "three_recall_at_least_12pct": (
            float(validation["recall"]["three"]) >= 0.12  # type: ignore[index]
        ),
        "candidate_pool_at_most_512": (
            int(validation["maximum_selected_pool_size"]) <= 512
        ),
        "teacher_not_required": (
            float(validation["policy"]["teacher_weight"]) == 0.0  # type: ignore[index]
        ),
    }
    resource_gates = {
        "index_at_most_160_mib": bool(
            index_manifest["size_gate_passed"]
        ),
        "index_structure_valid": bool(audit["structure_valid"]),
        "rust_parity_matches": (
            bool(parity["candidate_count_match"])
            and bool(parity["prefix_match"])
        ),
        "mmap_load": bool(benchmark["mmap"]),
        "active_working_set_at_most_320_mib": bool(
            benchmark["memory_gate_passed"]
        ),
        "bucket_query_p95_at_most_1ms": (
            float(benchmark["latency_microseconds"]["p95"]) <= 1_000.0  # type: ignore[index]
        ),
    }
    frozen_gates = {
        "two_recall_at_least_25pct": (
            float(frozen_test["recall"]["two"]) >= 0.25  # type: ignore[index]
        ),
        "three_recall_at_least_12pct": (
            float(frozen_test["recall"]["three"]) >= 0.12  # type: ignore[index]
        ),
        "candidate_pool_at_most_512": (
            int(frozen_test["maximum_selected_pool_size"]) <= 512
        ),
    }
    validation_passed = all(validation_gates.values())
    resources_passed = all(resource_gates.values())
    frozen_passed = all(frozen_gates.values())
    product_shadow_allowed = (
        validation_passed and resources_passed and frozen_passed
    )
    return {
        "schema": "cnime-q1.5-r4-roadmap-closure-v1",
        "milestone": "M0.8/Q1.5-R4",
        "validation_first": True,
        "configuration_locked_before_test": True,
        "test_used_for_selection": False,
        "test_read": True,
        "validation_gates": validation_gates,
        "resource_gates": resource_gates,
        "frozen_test_gates": frozen_gates,
        "validation_gates_passed": validation_passed,
        "resource_gates_passed": resources_passed,
        "frozen_test_gates_passed": frozen_passed,
        "frozen_test_action": (
            "read_once_quality_passed"
            if frozen_passed
            else "read_once_quality_failed_product_shadow_blocked"
        ),
        "product_shadow_allowed": product_shadow_allowed,
        "full_frozen_test_attempt": {
            "status": full_test_status,
            "seconds": full_test_seconds,
            "used_for_selection": False,
            "result_available": full_test_status == "completed",
        },
        "product_mutations": {
            "ipc_changed": False,
            "install_payload_changed": False,
            "model_pointer_changed": False,
            "dictionary_pointer_changed": False,
            "three_host_manual_gate_required": False,
        },
        "evidence_summary": {
            "validation": {
                "eligible": validation["eligible"],
                "upper_recall": validation["upper_recall"],
                "recall": validation["recall"],
                "maximum_pool": validation["maximum_selected_pool_size"],
            },
            "compact_index": {
                "bytes": index_manifest["bytes"],
                "terms": index_manifest["term_count"],
                "buckets": index_manifest["bucket_count"],
                "candidates": index_manifest["candidate_count"],
                "sha256": index_manifest["output_sha256"],
            },
            "rust": {
                "parity_queries": parity["queries"],
                "parity_checksum": parity["checksum"],
                "load_milliseconds": benchmark["load_milliseconds"],
                "p95_microseconds": benchmark["latency_microseconds"]["p95"],  # type: ignore[index]
                "p99_microseconds": benchmark["latency_microseconds"]["p99"],  # type: ignore[index]
                "peak_working_set_bytes": benchmark[
                    "memory_after_queries"
                ]["peak_working_set_bytes"],  # type: ignore[index]
                "private_bytes": benchmark["memory_after_queries"][
                    "private_bytes"
                ],  # type: ignore[index]
            },
            "frozen_test_stable256": {
                "eligible": frozen_test["eligible"],
                "upper_recall": frozen_test["upper_recall"],
                "recall": frozen_test["recall"],
                "maximum_pool": frozen_test["maximum_selected_pool_size"],
            },
        },
        "next_priority": [
            "build a train/validation domain-shift ledger without tuning on the consumed test",
            "raise train-only direct/context coverage across conversation and long-tail domains",
            "move end-to-end union, RRF, and batch evaluation from Python into Rust",
            "create a new untouched frozen set before the next promotion decision",
        ],
    }
