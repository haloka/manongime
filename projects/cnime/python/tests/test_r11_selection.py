from __future__ import annotations

import importlib.util
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "r11_selection",
    ROOT / "scripts" / "select-nextword-r11-validation.py",
)
assert SPEC is not None and SPEC.loader is not None
SELECTION = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SELECTION)


def report(
    *,
    membership_checksum: str = "0123456789abcdef",
    rank: int = 1,
) -> dict[str, object]:
    return {
        "case_results": [
            {
                "case_id": "case-1",
                "domain": "conversation",
                "two": {
                    "raw": True,
                    "selected": True,
                    "selected_rank": rank,
                },
            }
        ],
        "membership_checksum": membership_checksum,
        "cases_per_second": 25.0,
        "peak_working_set_bytes": 64 * 1024 * 1024,
        "int8_ranker_bytes": 8224,
    }


class R11SelectionTest(unittest.TestCase):
    def test_reranking_preserves_exact_candidate_membership(self) -> None:
        result = SELECTION.compare_pair(report(rank=2), report(rank=1))
        self.assertTrue(result["candidate_membership_exact"])
        self.assertEqual(
            result["membership_checksum"],
            "0123456789abcdef",
        )
        self.assertEqual(
            result["domains"]["conversation"]["top1_delta"],
            1.0,
        )

    def test_changed_candidate_membership_is_rejected(self) -> None:
        with self.assertRaisesRegex(ValueError, "exact selected candidate set"):
            SELECTION.compare_pair(
                report(),
                report(membership_checksum="fedcba9876543210"),
            )


if __name__ == "__main__":
    unittest.main()
