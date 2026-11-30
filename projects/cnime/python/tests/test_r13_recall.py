from __future__ import annotations

import pickle
import tempfile
import unittest
from pathlib import Path

from cnime_train.r13_recall import (
    INVENTORY_SCHEMA,
    merge_protected_overlay,
    select_overlay,
)


class R13RecallTests(unittest.TestCase):
    def test_selects_each_span_independently(self) -> None:
        inventory = {
            "schema": INVENTORY_SCHEMA,
            "direct": {
                ("public-current", "推动"): [
                    ("高质量发展", 9, 2),
                    ("创新体系建设", 7, 2),
                    ("科技创新能力持续提升", 6, 3),
                    ("产业结构优化升级", 5, 3),
                ]
            },
            "context2": {},
        }
        selected = select_overlay(
            inventory,
            minimum_count=6,
            direct_candidates_per_key=1,
            context_candidates_per_key=1,
        )
        self.assertEqual(
            selected["domain_direct"][("public-current", "推动")],
            [
                ("高质量发展", 9, 2),
                ("科技创新能力持续提升", 6, 3),
            ],
        )

    def test_protected_merge_keeps_r10_order(self) -> None:
        baseline = {
            "domain_direct": {
                ("bank-query", "请问"): [
                    ("多久到账", 20, 2),
                    ("如何处理", 12, 2),
                ]
            },
            "domain_context2": {},
        }
        addition = {
            "domain_direct": {
                ("bank-query", "请问"): [
                    ("如何处理", 30, 2),
                    ("是否支持提前还款", 8, 3),
                ]
            },
            "domain_context2": {},
        }
        merged = merge_protected_overlay(baseline, addition)
        self.assertEqual(
            merged["domain_direct"][("bank-query", "请问")],
            [
                ("多久到账", 20, 2),
                ("如何处理", 12, 2),
                ("是否支持提前还款", 8, 3),
            ],
        )
        self.assertEqual(
            merged["selection"]["r10_membership_loss"], 0
        )

    def test_inventory_format_is_pickle_safe(self) -> None:
        value = {
            "schema": INVENTORY_SCHEMA,
            "direct": {("office-governance", "有关"): [("规定执行", 2, 2)]},
            "context2": {},
        }
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "inventory.bin"
            with path.open("wb") as sink:
                pickle.dump(value, sink)
            with path.open("rb") as source:
                self.assertEqual(pickle.load(source), value)


if __name__ == "__main__":
    unittest.main()
