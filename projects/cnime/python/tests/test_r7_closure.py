import unittest

from cnime_train.r7_closure import close_r7


def report(case_results, *, speed, mapped, peak, pool):
    return {
        "split": "r7-frozen",
        "case_results": case_results,
        "cases_per_second": speed,
        "mapped_bytes": mapped,
        "peak_working_set_bytes": peak,
        "maximum_selected_pool_size": pool,
    }


class R7ClosureTest(unittest.TestCase):
    def test_promotes_positive_different_source_without_regression(self) -> None:
        cases = {
            "a": {
                "domain": "public-query",
                "context_tokens": ["请问"],
                "gold": {"two": "如何训练", "three": "如何训练模型"},
            }
        }
        old = [
            {
                "case_id": "a",
                "two": {"raw": False, "selected": False},
                "three": {"raw": False, "selected": False},
            }
        ]
        new = [
            {
                "case_id": "a",
                "two": {"raw": True, "selected": True},
                "three": {"raw": True, "selected": True},
            }
        ]
        result = close_r7(
            seal={
                "different_source_family": True,
                "resource_gate": {
                    "maximum_pool": 640,
                    "preferred_standard_bytes": 350 * 1024 * 1024,
                    "maximum_peak_working_set_bytes": 320 * 1024 * 1024,
                    "minimum_rust_cases_per_second": 20,
                },
            },
            gate={
                "validation_gates_passed": True,
                "source_family_independent": True,
                "validation_checks": {
                    "no_selected_regression": True,
                    "no_raw_regression": True,
                    "minimum_two_selected_gain": True,
                    "minimum_three_selected_gain": True,
                },
            },
            receipt={
                "source_family_independent": True,
                "opened_once": True,
                "used_for_selection": False,
            },
            generation={
                "device": "cuda",
                "device_name": "fixture",
                "cases_per_second": 5,
                "candidate_config_sha256": "fixture",
                "domain_compatibility": {},
                "runtime_compatibility": {},
            },
            r4=report(
                old, speed=30, mapped=150, peak=120, pool=512
            ),
            r7=report(
                new, speed=29, mapped=250, peak=190, pool=640
            ),
            cases=cases,
        )
        self.assertEqual(result["status"], "promoted")
        self.assertEqual(
            result["paired_r4_vs_r7"]["three"]["selected_losses"], 0
        )
        self.assertTrue(result["gates"]["promotion_allowed"])


if __name__ == "__main__":
    unittest.main()
