import importlib.util
from pathlib import Path
import unittest

PATH = Path(__file__).resolve().parents[2] / "scripts" / "finalize-novel-pronunciations.py"
SPEC = importlib.util.spec_from_file_location("novel_pronunciation_review", PATH)
review = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(review)


class NovelPronunciationReviewTests(unittest.TestCase):
    def apply(self, target, old, proposed):
        return review.adjudicate({"target": target, "pinyin": old},
                                 {"pinyin_with_tones": proposed.split(), "confidence": [1.0] * len(target)})

    def test_numbered_tones_and_syllabic_nasals_are_normalized(self):
        self.assertEqual(review.normalize("zeng1"), "zeng")
        self.assertEqual(review.normalize("n2"), "en")
        self.assertEqual(review.normalize("ng4"), "eng")

    def test_standard_surname_reading_can_correct_a_missing_phrase(self):
        result = self.apply("曾毅", "ceng yi", "zeng1 yi4")
        self.assertEqual(result["pinyin"], "zeng yi")

    def test_regional_reading_outside_standard_inventory_is_rejected(self):
        result = self.apply("和", "he", "han4")
        self.assertEqual(result["pinyin"], "he")
        self.assertEqual(result["pronunciation_review"][0]["decision"], "outside-standard-character-readings")

    def test_known_phrase_anchor_is_preserved(self):
        result = self.apply("银行", "yin hang", "yin2 xing2")
        self.assertEqual(result["pinyin"], "yin hang")

    def test_misaligned_annotations_fail_instead_of_silently_zip_truncating(self):
        with self.assertRaises(ValueError):
            self.apply("曾毅", "ceng yi", "zeng1")


if __name__ == "__main__":
    unittest.main()
