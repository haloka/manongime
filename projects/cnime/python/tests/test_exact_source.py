import unittest
from cnime_train.exact_source import source_certificates, observed_spans


class ExactSourceTests(unittest.TestCase):
    def test_normalizes_external_only_word_on_shared_trusted_scale(self):
        a, b = ("甲乙", "jia yi"), ("甲衣", "jia yi")
        result = source_certificates({a: 3000}, {a: 5000, b: 4800})
        self.assertEqual(len(result), 1)
        self.assertEqual(result[0]["preferred"], "甲乙")
        self.assertEqual(result[0]["calibrated_previous_weight"], 2880)
        self.assertEqual(result[0]["trusted_weight"], 3000)

    def test_abstains_for_disagreement_ties_large_gaps_and_different_readings(self):
        a, b, c = ("甲乙", "jia yi"), ("甲衣", "jia yi"), ("甲一", "jia yi")
        for trusted, external in [({a:3000},{a:4800,b:5000}),({a:3000},{a:5000,b:5000}),
                                  ({a:3},{a:5000,b:4800}),({a:3000,c:4000},{a:5000,b:4800}),
                                  ({a:3000},{("甲乙","jia e"):5000,b:4800})]:
            self.assertEqual(source_certificates(trusted, external), [])

    def test_counts_token_combinations_once_without_crossing_punctuation_or_words(self):
        words = {"小疙瘩", "哥大"}
        self.assertEqual(observed_spans(["小","疙瘩","小疙瘩","大哥大"], words), {"小疙瘩"})
        self.assertEqual(observed_spans(["小","，","疙瘩"], words), set())


if __name__ == "__main__":
    unittest.main()
