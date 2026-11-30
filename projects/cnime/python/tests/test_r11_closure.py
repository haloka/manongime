from __future__ import annotations

import unittest

from cnime_train.r11_closure import close_r11


def fixture() -> dict[str, object]:
    model_sha = "a" * 64
    return {
        "protocol": {
            "schema": (
                "cnime-nextword-r11-multidomain-ranker-protocol-lock-v1"
            ),
            "promotion_gate": {"maximum_ranker_bytes": 1024 * 1024},
        },
        "storage_policy": {
            "schema": "cnime-private-cloud-storage-policy-v1",
            "default_visibility": "private",
            "forbid_public_fallback": True,
        },
        "hardware": {
            "formal_attempts": {
                "v2": {
                    "job_id": "ncsine/job",
                    "status": "completed",
                    "input_manifest_sha256": "b" * 64,
                }
            }
        },
        "cloud_receipt": {
            "schema": "cnime-nextword-r11-private-cloud-receipt-v1",
            "bucket_private": True,
            "job_status": "completed",
            "job_id": "ncsine/job",
            "input_manifest_sha256": "b" * 64,
            "model_sha256": model_sha,
            "cost_upper_bound_usd": 0.2,
            "training_completed": True,
            "output_persisted": True,
        },
        "training": {
            "schema": "cnime-nextword-r11-multidomain-ranker-v1",
            "smoke_mode": False,
            "full_general_train_scan": True,
            "full_financial_train_scan": True,
            "forbidden_test_read": False,
            "feature_count": 8192,
            "feature_schema": 1,
            "outputs": {
                "model": {"sha256": model_sha, "bytes": 8224}
            },
        },
        "selection": {
            "schema": "cnime-nextword-r11-validation-selection-v1",
            "status": "selected_for_r12_total_frozen",
            "r12_unlocked": True,
            "checks": {"quality": True, "resources": True},
            "summary": {"macro_general_top1_delta": 0.01},
        },
        "model_bytes": 8224,
        "model_sha256": model_sha,
    }


class R11ClosureTest(unittest.TestCase):
    def test_full_private_validation_receipt_unlocks_r12(self) -> None:
        result = close_r11(**fixture())
        self.assertTrue(result["r12_unlocked"])
        self.assertFalse(result["frozen_test_read"])

    def test_public_bucket_never_closes_r11(self) -> None:
        values = fixture()
        values["cloud_receipt"]["bucket_private"] = False
        with self.assertRaisesRegex(ValueError, "private cloud"):
            close_r11(**values)

    def test_timeout_after_persistence_is_a_valid_cloud_receipt(self) -> None:
        values = fixture()
        status = "error_job_timeout_after_successful_persistence"
        values["hardware"]["formal_attempts"]["v2"].update(
            {
                "status": status,
                "output_persisted_before_timeout": True,
            }
        )
        values["cloud_receipt"]["job_status"] = status
        result = close_r11(**values)
        self.assertEqual(result["cloud"]["job_status"], status)

    def test_timeout_without_persistence_never_closes_r11(self) -> None:
        values = fixture()
        status = "error_job_timeout_after_successful_persistence"
        values["hardware"]["formal_attempts"]["v2"]["status"] = status
        values["cloud_receipt"]["job_status"] = status
        with self.assertRaisesRegex(ValueError, "did not complete"):
            close_r11(**values)


if __name__ == "__main__":
    unittest.main()
