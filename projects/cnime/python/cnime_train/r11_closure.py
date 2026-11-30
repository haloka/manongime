"""R11 closure checks for the multi-domain INT8 shortlist ranker."""

from __future__ import annotations

from collections.abc import Mapping


def close_r11(
    *,
    protocol: Mapping[str, object],
    storage_policy: Mapping[str, object],
    hardware: Mapping[str, object],
    cloud_receipt: Mapping[str, object],
    training: Mapping[str, object],
    selection: Mapping[str, object],
    model_bytes: int,
    model_sha256: str,
) -> dict[str, object]:
    if (
        protocol.get("schema")
        != "cnime-nextword-r11-multidomain-ranker-protocol-lock-v1"
    ):
        raise ValueError("invalid R11 protocol lock")
    if (
        storage_policy.get("schema")
        != "cnime-private-cloud-storage-policy-v1"
        or storage_policy.get("default_visibility") != "private"
        or storage_policy.get("forbid_public_fallback") is not True
    ):
        raise ValueError("R11 private cloud policy is not locked")
    attempts = hardware.get("formal_attempts")
    if not isinstance(attempts, Mapping):
        raise ValueError("R11 hardware receipt has no formal attempts")
    formal = attempts.get("v2")
    formal_statuses = {
        "completed",
        "error_job_timeout_after_successful_persistence",
    }
    if (
        not isinstance(formal, Mapping)
        or formal.get("status") not in formal_statuses
        or (
            formal.get("status")
            == "error_job_timeout_after_successful_persistence"
            and formal.get("output_persisted_before_timeout") is not True
        )
    ):
        raise ValueError("R11 formal v2 job did not complete")
    if (
        cloud_receipt.get("schema")
        != "cnime-nextword-r11-private-cloud-receipt-v1"
        or cloud_receipt.get("bucket_private") is not True
        or cloud_receipt.get("job_status") != formal.get("status")
        or cloud_receipt.get("job_id") != formal.get("job_id")
        or cloud_receipt.get("input_manifest_sha256")
        != formal.get("input_manifest_sha256")
        or cloud_receipt.get("training_completed") is not True
        or cloud_receipt.get("output_persisted") is not True
    ):
        raise ValueError("R11 private cloud receipt is invalid")
    if (
        training.get("schema")
        != "cnime-nextword-r11-multidomain-ranker-v1"
        or training.get("smoke_mode") is not False
        or training.get("full_general_train_scan") is not True
        or training.get("full_financial_train_scan") is not True
        or training.get("forbidden_test_read") is not False
        or training.get("feature_count") != 8192
        or training.get("feature_schema") != 1
    ):
        raise ValueError("R11 full training contract is incomplete")
    outputs = training.get("outputs")
    if not isinstance(outputs, Mapping) or not isinstance(
        outputs.get("model"), Mapping
    ):
        raise ValueError("R11 training metrics have no model evidence")
    if (
        outputs["model"].get("sha256") != model_sha256
        or int(outputs["model"].get("bytes", -1)) != model_bytes
        or cloud_receipt.get("model_sha256") != model_sha256
    ):
        raise ValueError("R11 model changed after private training receipt")
    if (
        selection.get("schema")
        != "cnime-nextword-r11-validation-selection-v1"
        or selection.get("status") != "selected_for_r12_total_frozen"
        or selection.get("r12_unlocked") is not True
    ):
        raise ValueError("R11 validation did not unlock R12")
    checks = selection.get("checks")
    if not isinstance(checks, Mapping) or not all(
        value is True for value in checks.values()
    ):
        raise ValueError("R11 validation selection has a failed gate")
    gate = protocol["promotion_gate"]
    if model_bytes > int(gate["maximum_ranker_bytes"]):
        raise ValueError("R11 INT8 ranker exceeds the locked size gate")
    return {
        "schema": "cnime-nextword-r11-closure-v1",
        "milestone": "M0.8/Q1.5-R11-05",
        "status": "selected_for_r12_total_frozen",
        "scope": "offline-multidomain-int8-shortlist-baseline",
        "r12_unlocked": True,
        "frozen_test_read": False,
        "product_pointer_changed": False,
        "ipc_changed": False,
        "manual_three_host_gate_triggered": False,
        "model": {
            "bytes": model_bytes,
            "sha256": model_sha256,
            "feature_count": 8192,
            "feature_schema": 1,
        },
        "validation": selection["summary"],
        "checks": dict(checks),
        "cloud": {
            "job_id": formal["job_id"],
            "job_status": formal["status"],
            "bucket_private": True,
            "input_manifest_sha256": formal["input_manifest_sha256"],
            "cost_upper_bound_usd": cloud_receipt[
                "cost_upper_bound_usd"
            ],
        },
        "fusion_calibration": selection.get("fusion_calibration"),
    }
