from __future__ import annotations

import unittest

from cnime_train.r3_closure import close_r3


def evidence(index_bytes: int = 494_000_000):
    span = {
        "schema": "cnime-nextword-span-pool-selection-v1",
        "selection_split": "validation",
        "test_used_for_selection": False,
        "quota_fit": {
            "raw_pool_metrics": {
                "recall": {"one": 0.55, "two": 0.267, "three": 0.121},
                "average_pool_size": {
                    "one": 126.0,
                    "two": 2821.0,
                    "three": 1973.0,
                },
            }
        },
    }
    training = {
        "schema": "cnime-nextword-shortlist-ftrl-v1-training",
        "train_only": True,
        "heldout_used_for_training": False,
        "test_read": False,
        "model_bytes": 330_000,
    }
    selected_metrics = {
        "selected_recall": {"one": 0.52, "two": 0.15, "three": 0.08}
    }
    selection = {
        "schema": "cnime-nextword-shortlist-ftrl-v1-selection",
        "selection_split": "validation",
        "test_used_for_selection": False,
        "selected_alpha": 0.5,
        "selected": selected_metrics,
        "trials": [
            {
                "alpha": 0.0,
                "metrics": {
                    "selected_recall": {
                        "one": 0.45,
                        "two": 0.13,
                        "three": 0.06,
                    }
                },
            },
            {"alpha": 0.5, "metrics": selected_metrics},
        ],
        "ranker_selected": True,
    }
    composition = {
        "schema": "cnime-phrase-index-composition-v1-manifest",
        "train_only": True,
        "heldout_used_for_training": False,
        "bytes": index_bytes,
    }
    return span, training, selection, composition


class R3ClosureTests(unittest.TestCase):
    def test_quality_passes_but_resource_blocks_test_and_shadow(self) -> None:
        result = close_r3(*evidence())

        self.assertTrue(result["quality_gates_passed"])
        self.assertFalse(result["resource_gates_passed"])
        self.assertFalse(result["frozen_test_allowed"])
        self.assertFalse(result["product_shadow_allowed"])
        self.assertFalse(result["test_read"])


if __name__ == "__main__":
    unittest.main()
