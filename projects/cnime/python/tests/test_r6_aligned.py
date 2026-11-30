import unittest

from cnime_train.fivegram import (
    FiveGramModel,
    FiveGramSection,
)
from cnime_train.r6_aligned import AlignedCandidateGenerator


class FixtureNeural:
    vocabulary = ("<unk>", "<s>", "</s>", "我们", "继续", "训练", "计划")

    @staticmethod
    def _context_ids(tokens):
        ids = {token: index for index, token in enumerate(FixtureNeural.vocabulary)}
        return tuple(ids.get(token, 0) for token in tokens)


class R6AlignedTest(unittest.TestCase):
    def test_fivegram_baseline_emits_single_and_bounded_multi_spans(self) -> None:
        sections = (
            FiveGramSection(
                1,
                {(): ((4, 10), (5, 8), (6, 6))},
            ),
            FiveGramSection(
                2,
                {
                    (3,): ((4, 10), (5, 4)),
                    (4,): ((5, 10), (6, 3)),
                    (5,): ((6, 10),),
                },
            ),
        )
        model = FiveGramModel(sections, 7)
        generator = object.__new__(AlignedCandidateGenerator)
        generator.neural = FixtureNeural()
        generator.fivegram = model
        rows = generator.baseline(["我们"])
        self.assertTrue(any(row["span"] == 1 for row in rows))
        self.assertTrue(any(row["span"] == 2 for row in rows))
        self.assertTrue(any(row["span"] == 3 for row in rows))
        self.assertLessEqual(
            sum(row["span"] == 2 for row in rows),
            20,
        )


if __name__ == "__main__":
    unittest.main()
