from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from cnime_train.vocabulary import parse_vocabulary


class VocabularyTests(unittest.TestCase):
    def test_parses_dense_vocabulary_and_sampling_distribution(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "vocab.tsv"
            path.write_text(
                "id\ttoken\tcount\n"
                "0\t<unk>\t1\n"
                "1\t<s>\t1\n"
                "2\t</s>\t1\n"
                "3\t训练\t9\n"
                "4\t模型\t4\n",
                encoding="utf-8",
            )
            tokens, frequencies = parse_vocabulary(path)
            self.assertEqual(
                tokens, ["<unk>", "<s>", "</s>", "训练", "模型"]
            )
            self.assertEqual(float(frequencies[:3].sum()), 0.0)
            self.assertAlmostEqual(float(frequencies.sum()), 1.0)


if __name__ == "__main__":
    unittest.main()
