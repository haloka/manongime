from __future__ import annotations

import unittest
from types import SimpleNamespace

import torch

from cnime_train.autoregressive_retrieval import (
    AutoregressiveIndexRetriever,
    AutoregressiveTeacherRetriever,
    HybridAutoregressiveRetriever,
    split_gold_tokens,
)
from cnime_train.fivegram import FiveGramModel, FiveGramSection


class ScriptedTeacher(torch.nn.Module):
    def __init__(self) -> None:
        super().__init__(
        )
        self.config = SimpleNamespace(
            vocabulary_size=7,
            domain_count=1,
            max_context=4,
            pad_id=0,
        )

    def encode(
        self,
        contexts: torch.Tensor,
        lengths: torch.Tensor,
        domains: torch.Tensor,
    ) -> torch.Tensor:
        del domains
        result = torch.zeros((len(contexts), 4))
        result[:, 0] = contexts.gather(1, (lengths - 1).view(-1, 1)).squeeze(1)
        return result

    def full_scores(self, encoded: torch.Tensor) -> torch.Tensor:
        scores = torch.full((len(encoded), 7), -20.0)
        for row, last in enumerate(encoded[:, 0].tolist()):
            if int(last) in {1, 3}:
                scores[row, 4] = 6.0  # 猕
                scores[row, 6] = 4.0  # 桃
            elif int(last) == 4:
                scores[row, 5] = 6.0  # 猴
            elif int(last) == 5:
                scores[row, 6] = 6.0  # 桃
        return scores


class AutoregressiveRetrievalTests(unittest.TestCase):
    def test_recovers_token_boundaries_from_joined_labels(self) -> None:
        self.assertEqual(
            split_gold_tokens(
                {"one": "猕", "two": "猕猴", "three": "猕猴桃"}
            ),
            ("猕", "猴", "桃"),
        )
        with self.assertRaisesRegex(ValueError, "prefix-consistent"):
            split_gold_tokens({"one": "猕", "two": "桃"})

    def test_composes_phrase_missing_from_vocabulary(self) -> None:
        retriever = AutoregressiveTeacherRetriever(
            ScriptedTeacher(),
            ["<unk>", "<s>", "</s>", "想吃", "猕", "猴", "桃"],
            ["conversation"],
        )

        candidates = retriever.generate_batch(
            [["想吃"]],
            ["conversation"],
            first_width=2,
            beam_width=2,
            branch_width=2,
        )[0]

        by_term = {candidate.term: candidate for candidate in candidates}
        self.assertEqual(by_term["猕猴"].span, 2)
        self.assertEqual(by_term["猕猴桃"].tokens, ("猕", "猴", "桃"))
        self.assertNotIn("<s>", by_term)

    def test_rejects_unknown_domain(self) -> None:
        retriever = AutoregressiveTeacherRetriever(
            ScriptedTeacher(),
            ["<unk>", "<s>", "</s>", "想吃", "猕", "猴", "桃"],
            ["conversation"],
        )
        with self.assertRaisesRegex(ValueError, "unknown teacher domain"):
            retriever.generate_batch([["想吃"]], ["office"])

    def test_index_retriever_composes_train_only_transitions(self) -> None:
        index = {
            "schema": "cnime-phrase-index-v2",
            "word": {
                1: {
                    ("想吃",): [("猕", 10, 1)],
                    ("猕",): [("猴", 9, 1)],
                    ("猴",): [("桃", 8, 1)],
                }
            },
            "char": {},
            "domain": {"conversation": []},
            "global": [],
            "chain": {2: {}, 3: {}},
            "bridge": {2: {}, 3: {}},
            "config": {},
        }

        candidates = AutoregressiveIndexRetriever(index).generate(
            ["想吃"],
            "conversation",
            first_width=1,
            beam_width=1,
            branch_width=1,
        )

        by_term = {candidate.term: candidate for candidate in candidates}
        self.assertEqual(by_term["猕猴"].span, 2)
        self.assertEqual(by_term["猕猴桃"].tokens, ("猕", "猴", "桃"))

    def test_hybrid_fuses_sources_again_inside_each_beam(self) -> None:
        neural = AutoregressiveTeacherRetriever(
            ScriptedTeacher(),
            ["<unk>", "<s>", "</s>", "想吃", "猕", "猴", "桃"],
            ["conversation"],
        )
        fivegram = FiveGramModel(
            [
                FiveGramSection(
                    1, {(): ((4, 100), (6, 50))}
                ),
                FiveGramSection(
                    2,
                    {
                        (3,): ((4, 100),),
                        (4,): ((5, 100),),
                        (5,): ((6, 100),),
                    },
                ),
            ],
            vocabulary_size=7,
        )
        retriever = HybridAutoregressiveRetriever(
            neural,
            fivegram,
            neural_weight=0.4,
            fivegram_weight=0.6,
        )

        candidates = retriever.generate_batch(
            [["想吃"]],
            ["conversation"],
            first_width=2,
            beam_width=2,
            branch_width=2,
            source_width=2,
        )[0]

        by_term = {candidate.term: candidate for candidate in candidates}
        self.assertEqual(by_term["猕猴桃"].tokens, ("猕", "猴", "桃"))
        self.assertEqual(by_term["猕猴桃"].span, 3)


if __name__ == "__main__":
    unittest.main()
