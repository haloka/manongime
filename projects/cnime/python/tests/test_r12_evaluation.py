from __future__ import annotations

import unittest

from cnime_train.r12_evaluation import (
    GENERAL_DOMAINS,
    REPORT_SCHEMA,
    evaluate_confirmation,
)


def report(
    ranks: dict[str, int],
    *,
    ranker: bool,
    calibration: bool,
    domains: set[str] | None = None,
) -> dict[str, object]:
    selected_domains = domains or (set(GENERAL_DOMAINS) | {"bank-query"})
    rows = []
    for index, domain in enumerate(sorted(selected_domains)):
        rows.append(
            {
                "case_id": f"case-{domain}",
                "domain": domain,
                "two": {
                    "raw": True,
                    "selected": True,
                    "selected_rank": ranks[domain],
                    "source_families": [],
                    "source_evidence": [],
                },
                "three": None,
            }
        )
    return {
        "schema": REPORT_SCHEMA,
        "split": "r12-frozen",
        "new_frozen_read": True,
        "r12_frozen_read": True,
        "int8_ranker_used": ranker,
        "int8_ranker_bytes": 8224 if calibration else 4128 if ranker else 0,
        "fusion_calibration_used": calibration,
        "fusion_calibration_ranker_sha256": (
            "a" * 64 if calibration else None
        ),
        "case_results": rows,
        "membership_checksum": "same",
        "maximum_selected_pool_size": 640,
        "cases_per_second": 25.0,
        "peak_working_set_bytes": 200_000_000,
    }


class R12EvaluationTests(unittest.TestCase):
    def test_confirmation_uses_heuristic_for_general_and_r10_for_bank(
        self,
    ) -> None:
        all_domains = set(GENERAL_DOMAINS) | {"bank-query"}
        baseline_ranks = {domain: 2 for domain in all_domains}
        candidate_ranks = {domain: 1 for domain in all_domains}
        heuristic = report(
            baseline_ranks, ranker=False, calibration=False
        )
        r10_bank = report(
            {"bank-query": 2},
            ranker=True,
            calibration=False,
            domains={"bank-query"},
        )
        r11 = report(candidate_ranks, ranker=True, calibration=True)
        protocol = {
            "locked_runtime": {
                "r10_ranker": {"bytes": 4128},
                "r11_ranker": {"bytes": 8224, "sha256": "a" * 64},
                "r11_fusion_calibration": {"sha256": "b" * 64},
            },
            "confirmation_gate": {
                "minimum_general_macro_top1_delta_vs_heuristic": 0.0,
                "minimum_worst_general_domain_top1_delta_vs_heuristic": -0.002,
                "minimum_bank_query_top1_delta_vs_r10": -0.002,
                "maximum_selected_pool": 640,
                "minimum_rust_cases_per_second": 20.0,
                "maximum_peak_working_set_bytes": 335_544_320,
                "failure_behavior": "do not retune",
            },
        }
        result, ledger = evaluate_confirmation(
            protocol, heuristic, r10_bank, r11
        )
        self.assertEqual(
            result["status"], "confirmed-r11-on-multisource-frozen"
        )
        self.assertTrue(all(result["checks"].values()))
        self.assertEqual(ledger, [])


if __name__ == "__main__":
    unittest.main()
