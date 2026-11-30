import unittest

from cnime_train.r6_association import AssociationAccumulator


class R6AssociationTest(unittest.TestCase):
    def test_conditional_lift_adds_unseen_direct_and_context_boundaries(self) -> None:
        accumulator = AssociationAccumulator()
        accumulator.add_sequence(
            ["我们", "继续", "训练", "计划"], 5.0, "curated-a"
        )
        accumulator.add_sequence(
            ["大家", "继续", "训练", "计划"], 4.0, "curated-b"
        )
        accumulator.add_sequence(
            ["今天", "安排", "训练", "计划"], 1.0, "curated-a"
        )
        overlay, rejected = accumulator.finish(
            base_direct={"继续": [("已有候选", 3, 2)]},
            base_context2={},
            direct_capacity=2,
            context_capacity=2,
            prior_strength=2.0,
            minimum_lift=0.0,
        )
        direct = overlay["association_direct"]
        self.assertEqual(direct["继续"][0][0], "训练计划")
        context = overlay["association_context"][2]
        self.assertIn(("我们", "继续"), context)
        self.assertEqual(rejected["already-in-base"], 0)

    def test_existing_base_candidate_is_excluded(self) -> None:
        accumulator = AssociationAccumulator()
        accumulator.add_sequence(
            ["我们", "继续", "训练", "计划"], 5.0, "curated"
        )
        overlay, rejected = accumulator.finish(
            base_direct={"继续": [("训练计划", 9, 2)]},
            base_context2={},
            direct_capacity=2,
            context_capacity=2,
            prior_strength=2.0,
            minimum_lift=0.0,
        )
        self.assertNotIn("继续", overlay["association_direct"])
        self.assertGreaterEqual(rejected["already-in-base"], 1)


if __name__ == "__main__":
    unittest.main()
