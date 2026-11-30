from __future__ import annotations

import unittest

from cnime_train.r6_closure import classify_pair, close_r6


class R6ClosureTest(unittest.TestCase):
    def test_classifies_gain_and_selection_miss(self) -> None:
        self.assertEqual(
            classify_pair(
                {"raw": False, "selected": False},
                {"raw": True, "selected": True},
            ),
            "selected_gain",
        )
        self.assertEqual(
            classify_pair(
                {"raw": False, "selected": False},
                {"raw": True, "selected": False},
            ),
            "r6_raw_hit_selected_miss",
        )

    def test_same_source_family_blocks_promotion(self) -> None:
        rows_before = [
            {
                "case_id": "a",
                "domain": "conversation",
                "two": {"raw": False, "selected": False},
                "three": {"raw": False, "selected": False},
            }
        ]
        rows_after = [
            {
                "case_id": "a",
                "domain": "conversation",
                "two": {"raw": True, "selected": True},
                "three": {"raw": True, "selected": True},
            }
        ]
        result = close_r6(
            seal={
                "promotion_gate": {
                    "minimum_two_selected_gain_hits": 1,
                    "minimum_three_selected_gain_hits": 1,
                    "maximum_pool": 512,
                    "maximum_compact_bytes": 200,
                    "minimum_rust_cases_per_second": 20,
                }
            },
            gate={"source_family_independent": False},
            receipt={"opened_once": True, "used_for_selection": False},
            generation={
                "device": "cuda",
                "device_name": "fixture",
                "cases_per_second": 5,
                "candidate_config_sha256": "abc",
            },
            r4={"split": "r6-frozen", "case_results": rows_before},
            r6={
                "split": "r6-frozen",
                "case_results": rows_after,
                "maximum_selected_pool_size": 512,
                "mapped_bytes": 199,
                "cases_per_second": 21,
            },
            cases={
                "a": {
                    "domain": "conversation",
                    "context_tokens": ["你好"],
                    "gold": {"two": "世界啊", "three": "世界啊好"},
                }
            },
        )
        self.assertTrue(result["gates"]["quality_thresholds_passed"])
        self.assertFalse(result["gates"]["product_shadow_allowed"])


if __name__ == "__main__":
    unittest.main()
