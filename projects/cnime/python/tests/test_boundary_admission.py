import unittest
from cnime_train.boundary_admission import observed_continuations


class BoundaryAdmissionTests(unittest.TestCase):
    def test_sentence_dedup_preserves_multiple_observed_continuations(self):
        tags = {"学习": 1, "的": 2, "历史": 3}
        result = observed_continuations(["学习", "的", "学习", "历史", "学习", "的"], tags)
        self.assertEqual(result["学习"], ({2, 3}, {"的"}))

    def test_unknown_punctuation_and_sentence_end_are_not_positive_evidence(self):
        tags = {"学习": 1, "的": 2}
        for tokens in [["学习"], ["学习", "未知词"], ["学习", "，", "的"]]:
            self.assertEqual(observed_continuations(tokens, tags)["学习"], (set(), set()))

    def test_never_concatenate_across_source_boundaries(self):
        tags = {"自学": 1, "自": 2, "学习": 1, "的": 3}
        result = observed_continuations(["自", "学习", "的"], tags)
        self.assertNotIn("自学", result)
        self.assertEqual(result["学习"], ({3}, {"的"}))


if __name__ == "__main__":
    unittest.main()
