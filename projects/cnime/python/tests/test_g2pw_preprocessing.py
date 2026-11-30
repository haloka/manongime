from __future__ import annotations

import unittest

from cnime_train.g2pw_onnx import _wordize_and_map


class G2PWPreprocessingTests(unittest.TestCase):
    def test_wordize_preserves_character_alignment(self) -> None:
        words, text_to_word, word_to_text = _wordize_and_map("银行 A20")
        self.assertEqual(words, ["银", "行", "A20"])
        self.assertEqual(text_to_word, [0, 1, None, 2, 2, 2])
        self.assertEqual(word_to_text, [(0, 1), (1, 2), (3, 6)])


if __name__ == "__main__":
    unittest.main()
