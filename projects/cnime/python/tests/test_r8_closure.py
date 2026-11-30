import unittest

from cnime_train.r8_closure import close_r8


def report(case_results, *, speed, mapped, peak, pool):
    return {
        "split": "r8-frozen",
        "case_results": case_results,
        "cases_per_second": speed,
        "mapped_bytes": mapped,
        "peak_working_set_bytes": peak,
        "maximum_selected_pool_size": pool,
    }


class R8ClosureTest(unittest.TestCase):
    def test_promotes_compact_positive_frozen_without_regression(self) -> None:
        cases = {
            "a": {
                "domain": "bank-query",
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
                "two": {"raw": False, "selected": False},
                "three": {"raw": True, "selected": True},
            }
        ]
        result = close_r8(
            seal={
                "different_source_family": True,
                "resource_gate": {
                    "maximum_index_bytes": 350 * 1024 * 1024,
                    "maximum_pool": 640,
                    "maximum_peak_working_set_bytes": 320 * 1024 * 1024,
                    "minimum_rust_cases_per_second": 20,
                },
            },
            gate={
                "validation_gates_passed": True,
                "source_family_independent": True,
                "validation_checks": {"all_selected_checks": True},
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
            selection={
                "selected": {
                    "eligible": True,
                    "total_selected_gain": 7,
                    "selection": {"context_entries": {"2": 20}},
                }
            },
            r7_standard=report(
                old, speed=27, mapped=240, peak=140, pool=640
            ),
            r7_lightweight=report(
                old, speed=27, mapped=145, peak=120, pool=640
            ),
            r8=report(new, speed=26, mapped=148, peak=125, pool=640),
            cases=cases,
        )
        self.assertEqual(result["status"], "promoted")
        self.assertEqual(
            result["paired_r7_standard_vs_r8"]["three"][
                "selected_losses"
            ],
            0,
        )
        self.assertTrue(result["gates"]["promotion_allowed"])


if __name__ == "__main__":
    unittest.main()
