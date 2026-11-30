import unittest
from cnime_train.predicate_admission import observed_heads


class PredicateAdmissionTest(unittest.TestCase):
    def setUp(self):
        self.tags = {"甲": 1, "乙": 1, "丙": 2, "对象": 3, "了": 4}

    def heads(self, tokens):
        return observed_heads(tokens, self.tags, {1}, {1, 2}, {3})

    def test_intact_and_split_heads_agree(self):
        self.assertEqual(self.heads(["甲乙", "对象"]), {"甲乙": True})
        self.assertEqual(self.heads(["甲", "乙", "对象"]), {"甲乙": True})

    def test_repeated_mentions_count_once_per_sentence(self):
        self.assertEqual(self.heads(["甲丙", "了", "甲丙", "对象"]), {"甲丙": True})

    def test_no_substring_or_punctuation_crossing(self):
        self.assertEqual(self.heads(["甲乙丙", "对象"]), {})
        self.assertEqual(self.heads(["甲", "，", "乙", "对象"]), {})
        self.assertEqual(self.heads(["甲乙", "，", "对象"]), {"甲乙": False})


if __name__ == "__main__":
    unittest.main()
