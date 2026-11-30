from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from cnime_train.multiword_error_ledger import (
    MultiwordTarget,
    TrainingReachability,
    bucket_contains,
    classify_multiword_failure,
    scan_training_reachability,
)


class MultiwordErrorLedgerTests(unittest.TestCase):
    def test_scan_counts_global_domain_bridge_and_context_orders(self) -> None:
        target = MultiwordTarget(
            case_id="case-1",
            span=2,
            term="训练吗",
            tokens=("训练", "吗"),
            context=("我们", "开始"),
            domain="conversation",
        )
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "train.tokens.txt"
            path.write_text(
                "我们 开始 训练 吗\n别处 训练 吗\n",
                encoding="utf-8",
            )
            result = scan_training_reachability(
                path,
                ((1, "conversation"), (2, "encyclopedia")),
                (target,),
            )[0]

        self.assertEqual(result.train_count, 2)
        self.assertEqual(result.domain_count, 1)
        self.assertEqual(result.exact_context_counts, [1, 1, 0, 0])
        self.assertEqual(result.maximum_context_order, 2)

    def test_failure_categories_follow_reachability_depth(self) -> None:
        self.assertEqual(
            classify_multiword_failure(
                recalled=False,
                reachability=TrainingReachability(),
                index_sources=(),
            ),
            "unseen_boundary_sequence",
        )
        self.assertEqual(
            classify_multiword_failure(
                recalled=False,
                reachability=TrainingReachability(
                    train_count=2,
                    domain_count=1,
                    exact_context_counts=[1, 0, 0, 0],
                ),
                index_sources=(),
            ),
            "bridge_inventory_or_bucket_truncation",
        )
        self.assertEqual(
            classify_multiword_failure(
                recalled=False,
                reachability=TrainingReachability(train_count=2),
                index_sources=("bridge2",),
            ),
            "chain_or_bridge_seed_gating",
        )

    def test_bucket_identity_includes_span(self) -> None:
        bucket = [("训练吗", 3, 2)]
        self.assertTrue(bucket_contains(bucket, "训练吗", 2))
        self.assertFalse(bucket_contains(bucket, "训练吗", 3))


if __name__ == "__main__":
    unittest.main()
