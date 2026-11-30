from __future__ import annotations

import struct
import tempfile
import unittest
from pathlib import Path

from cnime_train.fivegram import FiveGramModel, FiveGramSection, read_section


class FiveGramTests(unittest.TestCase):
    def test_higher_order_and_backoff_are_fused(self) -> None:
        model = FiveGramModel(
            [
                FiveGramSection(1, {(): ((3, 100), (4, 80))}),
                FiveGramSection(2, {(9,): ((4, 100), (3, 10))}),
            ],
            vocabulary_size=10,
            order_weight=2.0,
        )

        proposals = model.next_tokens([1, 9], 2)

        self.assertEqual([value.token_id for value in proposals], [4, 3])
        self.assertAlmostEqual(
            sum(value.probability for value in proposals), 1.0
        )
        self.assertEqual(proposals[0].orders, (2, 1))

    def test_binary_section_reader_validates_accounting(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-fivegram-") as value:
            path = Path(value) / "order-2.bin"
            with path.open("wb") as sink:
                sink.write(b"CNIMEOG1")
                sink.write(struct.pack("<IIIIQQ", 1, 2, 4, 0, 1, 2))
                sink.write(struct.pack("<II", 9, 2))
                sink.write(struct.pack("<II", 4, 10))
                sink.write(struct.pack("<II", 3, 5))
            section = read_section(path)

        self.assertEqual(section.order, 2)
        self.assertEqual(section.records[(9,)], ((4, 10), (3, 5)))


if __name__ == "__main__":
    unittest.main()
