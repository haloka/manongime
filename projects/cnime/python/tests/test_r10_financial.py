import json
import tempfile
import unittest
from pathlib import Path

from cnime_train.r10_financial import (
    LOCK_SCHEMA,
    load_protocol_lock,
    merge_inventory_counts,
    select_financial_overlay,
    select_protected_overlay,
)


class R10FinancialTest(unittest.TestCase):
    def test_merges_bq_and_atec_counts_without_dropping_old_terms(self) -> None:
        r9 = {
            "direct": {
                ("bank-query", "请问"): [
                    ("怎么还款", 8, 2),
                    ("怎么借款", 3, 2),
                ]
            },
            "context2": {
                ("bank-query", "你好", "请问"): [
                    ("怎么还款", 4, 2)
                ]
            },
        }
        merged = merge_inventory_counts(
            r9,
            [
                ["你好", "请问", "怎么", "还款"],
                ["你好", "请问", "怎么", "开通"],
            ],
        )
        self.assertEqual(
            merged["direct"][("bank-query", "请问")],
            [
                ("怎么还款", 9, 2),
                ("怎么借款", 3, 2),
                ("怎么开通", 1, 2),
            ],
        )
        self.assertEqual(
            merged["context2"][("bank-query", "你好", "请问")],
            [("怎么还款", 5, 2), ("怎么开通", 1, 2)],
        )
        self.assertEqual(merged["atec_positions"], 4)
        selected = select_financial_overlay(
            merged,
            direct_minimum_count=1,
            direct_candidates_per_key=2,
            context2_minimum_count=1,
            context2_candidates_per_key=1,
        )
        self.assertEqual(
            selected["domain_direct"][("bank-query", "请问")],
            [("怎么还款", 9, 2), ("怎么借款", 3, 2)],
        )
        protected = select_protected_overlay(
            r9,
            merged,
            baseline_direct_minimum_count=1,
            baseline_direct_candidates_per_key=2,
            baseline_context2_minimum_count=1,
            baseline_context2_candidates_per_key=1,
            direct_minimum_count=1,
            direct_candidates_per_key=3,
            context2_minimum_count=1,
            context2_candidates_per_key=2,
        )
        self.assertEqual(
            protected["domain_direct"][("bank-query", "请问")],
            [
                ("怎么还款", 8, 2),
                ("怎么借款", 3, 2),
                ("怎么开通", 1, 2),
            ],
        )

    def test_lock_requires_local_full_train_and_test_prohibition(self) -> None:
        lock = {
            "schema": LOCK_SCHEMA,
            "created_before_atec_text_training_validation_or_test_read": True,
            "execution": {
                "training_device":
                    "huggingface-jobs-cuda-primary-local-cuda-fallback",
                "cloud_jobs_allowed": True,
                "cloud_budget_usd": 20.0,
                "cloud_budget_exhaustion_behavior":
                    "resume-locally-from-latest-checkpoint",
                "cloud_checkpoint_required": True,
                "local_fallback_device": "NVIDIA GeForce GTX 1660 SUPER",
                "training_position_cap": None,
                "full_unique_train_texts_each_epoch": True,
            },
            "sources": {
                "atec": {
                    "test_prohibition": {
                        "may_read_before_validation_selection": False,
                        "may_read_for_training": False,
                        "may_read_for_selection": False,
                        "maximum_opens": 1,
                    }
                }
            },
        }
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "lock.json"
            path.write_text(json.dumps(lock), encoding="utf-8")
            self.assertEqual(load_protocol_lock(path)["schema"], LOCK_SCHEMA)
            lock["execution"]["cloud_jobs_allowed"] = False
            path.write_text(json.dumps(lock), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "execution contract"):
                load_protocol_lock(path)


if __name__ == "__main__":
    unittest.main()
