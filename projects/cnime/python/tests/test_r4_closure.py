from __future__ import annotations

import unittest

from cnime_train.r4_closure import close_r4


def evidence(frozen_two: float = 0.20, frozen_three: float = 0.06):
    policy = {
        "teacher_weight": 0.0,
    }
    common = {
        "schema": "cnime-nextword-r4-compact-pool-evaluation-v1",
        "selection_split": "validation",
        "configuration_locked_before_test": True,
        "test_used_for_selection": False,
        "eligible": {"two": 247, "three": 231},
        "upper_recall": {"two": 0.267, "three": 0.121},
        "maximum_selected_pool_size": 512,
        "policy": policy,
    }
    validation = {
        **common,
        "split": "validation",
        "test_read": False,
        "recall": {"two": 0.251, "three": 0.121},
    }
    frozen = {
        **common,
        "split": "test",
        "test_read": True,
        "recall": {"two": frozen_two, "three": frozen_three},
    }
    index = {
        "schema": "cnime-compact-phrase-index-v1-manifest",
        "test_read": False,
        "mmap_layout": True,
        "size_gate_passed": True,
        "bytes": 149_000_000,
        "term_count": 8_000_000,
        "bucket_count": 2_000_000,
        "candidate_count": 17_000_000,
        "output_sha256": "abc",
    }
    parity = {
        "schema": "cnime-compact-phrase-index-parity-v1",
        "test_read": False,
        "mmap": True,
        "candidate_count_match": True,
        "prefix_match": True,
        "queries": 921,
        "checksum": "1234",
    }
    audit = {"structure_valid": True, "size_gate_passed": True}
    benchmark = {
        "schema": "cnime-compact-phrase-index-benchmark-v1",
        "test_read": False,
        "mmap": True,
        "memory_gate_passed": True,
        "load_milliseconds": 0.07,
        "latency_microseconds": {"p95": 6.0, "p99": 34.0},
        "memory_after_queries": {
            "peak_working_set_bytes": 42_000_000,
            "private_bytes": 9_000_000,
        },
    }
    return validation, index, parity, audit, benchmark, frozen


class R4ClosureTests(unittest.TestCase):
    def test_resources_pass_but_frozen_quality_blocks_shadow(self) -> None:
        result = close_r4(
            *evidence(),
            full_test_status="timeout",
            full_test_seconds=3600.3,
        )

        self.assertTrue(result["validation_gates_passed"])
        self.assertTrue(result["resource_gates_passed"])
        self.assertFalse(result["frozen_test_gates_passed"])
        self.assertFalse(result["product_shadow_allowed"])
        self.assertEqual(
            result["frozen_test_action"],
            "read_once_quality_failed_product_shadow_blocked",
        )

    def test_frozen_quality_can_allow_shadow(self) -> None:
        result = close_r4(
            *evidence(0.26, 0.13),
            full_test_status="completed",
            full_test_seconds=120.0,
        )

        self.assertTrue(result["product_shadow_allowed"])


if __name__ == "__main__":
    unittest.main()
