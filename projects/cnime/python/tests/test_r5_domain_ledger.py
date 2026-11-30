import unittest

from cnime_train.multiword_error_ledger import TrainingReachability
from cnime_train.r5_domain_ledger import (
    classify_r5_failure,
    frequency_band,
    summarize_domain_ledger,
)


class R5DomainLedgerTest(unittest.TestCase):
    def test_failure_cascade_separates_generation_and_pruning(self) -> None:
        unseen = TrainingReachability()
        context = TrainingReachability(
            train_count=3,
            domain_count=2,
            exact_context_counts=[3, 1, 0, 0],
        )
        self.assertEqual(
            classify_r5_failure(
                selected=False, raw_union=True, reachability=context
            ),
            "bounded-pool-prune",
        )
        self.assertEqual(
            classify_r5_failure(
                selected=False, raw_union=False, reachability=unseen
            ),
            "unseen-boundary-sequence",
        )
        self.assertEqual(
            classify_r5_failure(
                selected=False, raw_union=False, reachability=context
            ),
            "direct-context-coverage",
        )

    def test_summary_reports_domain_drift(self) -> None:
        rows = [
            {
                "domain": "a",
                "failure": "recalled",
                "frequency_band": "count-2-4",
                "maximum_context_order": 2,
                "raw_union_hit": True,
                "selected_hit": True,
            },
            {
                "domain": "b",
                "failure": "unseen-boundary-sequence",
                "frequency_band": "unseen",
                "maximum_context_order": 0,
                "raw_union_hit": False,
                "selected_hit": False,
            },
        ]
        value = summarize_domain_ledger(rows)
        self.assertEqual(value["worst_domain"]["domain"], "b")
        self.assertEqual(value["selected_recall"], 0.5)
        self.assertEqual(frequency_band(16), "count-16-plus")


if __name__ == "__main__":
    unittest.main()
