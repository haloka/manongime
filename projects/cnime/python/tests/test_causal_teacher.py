from __future__ import annotations

import unittest

import torch

from cnime_train.causal_teacher import (
    CausalTeacherConfig,
    CausalTransformerTeacher,
)


class CausalTeacherTests(unittest.TestCase):
    def test_padding_is_outside_vocabulary_and_scores_are_shaped(self) -> None:
        config = CausalTeacherConfig(
            vocabulary_size=20,
            domain_count=2,
            embedding_dim=8,
            model_dim=16,
            layers=2,
            heads=4,
            feedforward_dim=32,
            max_context=4,
            dropout=0.0,
        )
        model = CausalTransformerTeacher(config)
        contexts = torch.tensor(
            [
                [1, 3, config.pad_id, config.pad_id],
                [0, 4, 5, config.pad_id],
            ]
        )
        lengths = torch.tensor([2, 3])
        domains = torch.tensor([0, 1])
        encoded = model.encode(contexts, lengths, domains)

        self.assertEqual(config.pad_id, 20)
        self.assertEqual(tuple(encoded.shape), (2, 8))
        self.assertEqual(
            tuple(model.candidate_scores(encoded, torch.tensor([3, 4])).shape),
            (2, 2),
        )
        self.assertEqual(
            tuple(
                model.row_candidate_scores(
                    encoded, torch.tensor([[3, 4], [4, 5]])
                ).shape
            ),
            (2, 2),
        )
        self.assertEqual(tuple(model.full_scores(encoded).shape), (2, 20))

    def test_config_round_trip_rejects_pad_drift(self) -> None:
        config = CausalTeacherConfig(vocabulary_size=10, domain_count=2)
        loaded = CausalTeacherConfig.from_dict(config.to_dict())
        self.assertEqual(loaded, config)
        value = config.to_dict()
        value["pad_id"] = 99
        with self.assertRaisesRegex(ValueError, "pad_id"):
            CausalTeacherConfig.from_dict(value)


if __name__ == "__main__":
    unittest.main()
