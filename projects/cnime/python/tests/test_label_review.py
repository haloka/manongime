from __future__ import annotations

import unittest
from pathlib import Path

from cnime_train.label_review import load_keystroke_label_review


class LabelReviewTests(unittest.TestCase):
    def test_applies_one_gold_correction_and_seven_hard_negatives(self) -> None:
        root = Path(__file__).parents[2]
        result = load_keystroke_label_review(
            root / "benchmarks" / "data" / "keystroke-label-review-v1.json",
            root / "benchmarks" / "data" / "keystroke-quality-v1.tsv",
        )

        self.assertEqual(result["reviewed_cases"], 87)
        self.assertEqual(result["gold_corrections"], 1)
        self.assertEqual(
            result["effective_targets"]["KQ-EXACT-tech-011"],
            "下一次",
        )
        self.assertEqual(len(result["hard_negatives"]), 7)
        self.assertEqual(
            result["hard_negatives"]["KQ-TYPO-003"],
            {
                "positive": "文档",
                "negative": "文房",
                "kind": "human-reviewed-literal-competitor",
            },
        )


if __name__ == "__main__":
    unittest.main()
