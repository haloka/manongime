from __future__ import annotations

import copy
import unittest

from cnime_train.r12_resource_repeat import compare_resource_repeats


def report() -> dict[str, object]:
    return {
        "schema": "cnime-nextword-r12-rust-batch-evaluation-v1",
        "split": "r12-frozen",
        "new_frozen_read": True,
        "r12_frozen_read": True,
        "int8_ranker_used": True,
        "fusion_calibration_used": True,
        "case_results": [{"case_id": "a", "domain": "conversation"}],
        "checksum": "ranked",
        "membership_checksum": "members",
        "elapsed_seconds": 100.0,
        "cases_per_second": 19.0,
        "peak_working_set_bytes": 150_000_000,
    }


class R12ResourceRepeatTests(unittest.TestCase):
    def test_accepts_resource_only_change(self) -> None:
        contended = report()
        uncontended = copy.deepcopy(contended)
        uncontended["elapsed_seconds"] = 60.0
        uncontended["cases_per_second"] = 32.0
        uncontended["peak_working_set_bytes"] = 160_000_000
        receipt = compare_resource_repeats(
            contended,
            uncontended,
            minimum_cases_per_second=20.0,
            maximum_peak_working_set_bytes=335_544_320,
        )
        self.assertEqual(
            receipt["status"], "verified-uncontended-resource-repeat"
        )
        self.assertTrue(all(receipt["checks"].values()))

    def test_rejects_quality_change(self) -> None:
        contended = report()
        uncontended = copy.deepcopy(contended)
        uncontended["case_results"] = [
            {"case_id": "a", "domain": "encyclopedia"}
        ]
        with self.assertRaisesRegex(ValueError, "non-resource"):
            compare_resource_repeats(
                contended,
                uncontended,
                minimum_cases_per_second=20.0,
                maximum_peak_working_set_bytes=335_544_320,
            )


if __name__ == "__main__":
    unittest.main()
