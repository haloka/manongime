import unittest

from cnime_train.r5_closure import close_r5


def rust_result(two: int, three: int, split: str = "r5-frozen"):
    return {
        "split": split,
        "cases": 10,
        "two": {"eligible": 10, "raw_hits": two, "selected_hits": two},
        "three": {"eligible": 10, "raw_hits": three, "selected_hits": three},
        "maximum_selected_pool_size": 512,
        "peak_working_set_bytes": 100,
        "cases_per_second": 30.0,
    }


class R5ClosureTest(unittest.TestCase):
    def test_completes_without_promoting_a_no_gain_overlay(self) -> None:
        result = close_r5(
            seal={
                "schema": "cnime-nextword-r5-frozen-seal-v1",
                "candidate_independent": True,
                "used_for_selection": False,
                "cases": {"count": 10},
            },
            gate={
                "validation_gates_passed": True,
                "resource_gates_passed": True,
                "configuration_locked": True,
            },
            receipt={
                "opened_once": True,
                "used_for_selection": False,
                "evaluation_session": "retrieval-only-r4-vs-r5",
            },
            ledger={"selection_split": "validation", "new_frozen_read": False},
            overlay={
                "train_only": True,
                "validation_used_for_inventory": False,
                "new_frozen_read": False,
            },
            index={"size_gate_passed": True},
            benchmark={"memory_gate_passed": True},
            validation_python={
                "quality_floor_passed": True,
                "candidate_pool_gate_passed": True,
                "upper_hits": {"two": 4, "three": 2},
                "hits": {"two": 3, "three": 2},
            },
            validation_rust={
                **rust_result(3, 2, "validation"),
                "two": {"eligible": 10, "raw_hits": 4, "selected_hits": 3},
            },
            frozen_r4=rust_result(2, 1),
            frozen_r5=rust_result(2, 1),
        )
        self.assertEqual(result["status"], "completed")
        self.assertFalse(result["independent_frozen"]["longtail_gain_proven"])
        self.assertFalse(result["product_shadow_allowed"])


if __name__ == "__main__":
    unittest.main()
