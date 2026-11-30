import unittest

from cnime_train.r9_bank import select_overlay


class R9BankTest(unittest.TestCase):
    def test_selects_bounded_domain_two_word_overlay(self) -> None:
        inventory = {
            "direct": {
                ("bank-query", "怎么"): [
                    ("怎么还款", 8, 2),
                    ("怎么借款", 3, 2),
                    ("怎么开通", 1, 2),
                ]
            },
            "context2": {
                ("bank-query", "请问", "怎么"): [
                    ("怎么还款", 4, 2),
                    ("怎么借款", 2, 2),
                ]
            },
        }
        selected = select_overlay(
            inventory,
            direct_minimum_count=2,
            direct_candidates_per_key=1,
            context2_minimum_count=3,
            context2_candidates_per_key=2,
        )
        self.assertEqual(
            selected["domain_direct"][("bank-query", "怎么")],
            [("怎么还款", 8, 2)],
        )
        self.assertEqual(
            selected["domain_context2"][
                ("bank-query", "请问", "怎么")
            ],
            [("怎么还款", 4, 2)],
        )


if __name__ == "__main__":
    unittest.main()
