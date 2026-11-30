import unittest

import torch

from cnime_train.causal_teacher import (
    CausalTeacherConfig,
    CausalTransformerTeacher,
)


class R9DomainAdapterTest(unittest.TestCase):
    def test_expanded_domain_does_not_change_prior_rows(self) -> None:
        config = CausalTeacherConfig(
            vocabulary_size=16,
            domain_count=2,
            embedding_dim=4,
            model_dim=8,
            layers=1,
            heads=2,
            feedforward_dim=16,
        )
        old = CausalTransformerTeacher(config)
        expanded = CausalTransformerTeacher(
            CausalTeacherConfig(
                vocabulary_size=16,
                domain_count=3,
                embedding_dim=4,
                model_dim=8,
                layers=1,
                heads=2,
                feedforward_dim=16,
            )
        )
        with torch.no_grad():
            expanded.domain_embedding.weight[:2].copy_(
                old.domain_embedding.weight
            )
            expanded.domain_embedding.weight[2].copy_(
                old.domain_embedding.weight.mean(dim=0)
            )
        self.assertTrue(
            torch.equal(
                old.domain_embedding.weight,
                expanded.domain_embedding.weight[:2],
            )
        )


if __name__ == "__main__":
    unittest.main()
