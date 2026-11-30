from __future__ import annotations

import importlib.util
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "r11_domain_calibration",
    ROOT / "scripts" / "compose-nextword-r11-domain-calibration.py",
)
assert SPEC is not None and SPEC.loader is not None
CALIBRATION = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CALIBRATION)


class R11CalibrationTest(unittest.TestCase):
    def test_domain_selection_uses_protected_fallback_and_stable_tie(self) -> None:
        selection = {
            "candidates": [
                {
                    "general_residual_scale": 0.125,
                    "report": {"path": "large"},
                    "heuristic_domain_top1_deltas": {
                        "conversation": 0.02,
                        "office-governance": -0.01,
                    },
                    "baseline_domain_top1_deltas": {
                        "conversation": 0.04,
                        "office-governance": 0.10,
                    },
                    "checks": {"candidate_membership": True},
                },
                {
                    "general_residual_scale": 0.0625,
                    "report": {"path": "small"},
                    "heuristic_domain_top1_deltas": {
                        "conversation": 0.02,
                        "office-governance": -0.02,
                    },
                    "baseline_domain_top1_deltas": {
                        "conversation": 0.04,
                        "office-governance": 0.09,
                    },
                    "checks": {"candidate_membership": True},
                },
            ]
        }
        gate = {
            "minimum_general_vs_heuristic_worst_top1_delta": -0.002,
            "minimum_worst_domain_top1_delta": -0.002,
        }
        choices = CALIBRATION.compose_choices(selection, gate)
        self.assertEqual(
            choices["conversation"]["general_residual_scale"],
            0.0625,
        )
        self.assertEqual(
            choices["office-governance"]["general_residual_scale"],
            0.0,
        )
        self.assertEqual(
            choices["office-governance"]["source"],
            "exact-heuristic-fallback",
        )


if __name__ == "__main__":
    unittest.main()
