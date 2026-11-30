import unittest

from cnime_train.r8_tail import _head_and_tail, select_tail_context_overlay


class R8TailTest(unittest.TestCase):
    def test_head_and_tail_are_disjoint_per_span(self) -> None:
        boundary = {
            "association_direct": {
                "训练": [
                    ("训练模型", 8, 2),
                    ("训练方法", 2, 2),
                    ("训练模型吗", 4, 3),
                    ("训练方法吗", 1, 3),
                ]
            }
        }
        head, tail = _head_and_tail(
            boundary,
            head_limits={2: 1, 3: 1},
            head_minimum_counts={2: 3, 3: 2},
            maximum_ranks={2: 2, 3: 2},
        )
        self.assertEqual(
            {value[0] for value in head["训练"]},
            {"训练模型", "训练模型吗"},
        )
        self.assertEqual(
            {value[0] for value in tail["训练"]},
            {"训练方法", "训练方法吗"},
        )

    def test_selection_filters_context_without_leaking_tail_direct(self) -> None:
        inventory = {
            "schema": "cnime-nextword-r8-tail-context-inventory-v1",
            "head_direct": {"训练": [("训练模型", 8, 2)]},
            "tail_direct": {"训练": [("训练方法", 2, 2)]},
            "tail_context": {
                2: {
                    ("继续", "训练"): [
                        ("训练方法", 2, 2),
                        ("训练模型吗", 1, 3),
                    ]
                }
            },
            "config": {"inventory_context_candidates_per_span": 8},
        }
        selected = select_tail_context_overlay(
            inventory,
            context_minimum_count=2,
            context_candidates_per_span=2,
            include_tail_direct=False,
        )
        self.assertEqual(
            selected["association_direct"]["训练"],
            [("训练模型", 8, 2)],
        )
        self.assertEqual(
            selected["association_context"][2][("继续", "训练")],
            [("训练方法", 2, 2)],
        )


if __name__ == "__main__":
    unittest.main()
