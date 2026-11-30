from __future__ import annotations

import math
import unittest

from cnime_train.phrase_retrieval import RetrievedCandidate
from cnime_train.span_pools import (
    SpanCandidatePools,
    SpanPoolQuotas,
    build_case_span_pools,
    compose_span_pools,
    fit_span_pool_quotas,
    merge_hybrid_span_pools,
    split_candidates_by_span,
)


def candidate(
    term: str,
    span: int,
    score: float,
    *,
    source: str | None = None,
    rank: int = 1,
) -> RetrievedCandidate:
    value = RetrievedCandidate(term=term)
    value.add(source or f"source{span}", score, rank, span)
    value.finish()
    return value


def pools(
    one: list[RetrievedCandidate],
    two: list[RetrievedCandidate],
    three: list[RetrievedCandidate],
) -> SpanCandidatePools:
    return SpanCandidatePools(tuple(one), tuple(two), tuple(three))


class SpanPoolTests(unittest.TestCase):
    def test_multi_direct_source_bypasses_first_word_seed_gate(self) -> None:
        index = {
            "word": {1: {}, 2: {}, 3: {}, 4: {}},
            "char": {},
            "domain": {"conversation": []},
            "global": [],
            "chain": {2: {}, 3: {}},
            "bridge": {2: {}, 3: {}},
            "multi_direct": {
                "开始": [
                    ("训练吗", 7, 2),
                    ("训练吗现在", 5, 3),
                ]
            },
            "config": {},
        }
        case = {
            "case_id": "validation-1",
            "domain": "conversation",
            "context_tokens": ["我们", "开始"],
        }

        result = build_case_span_pools(index, case)

        self.assertEqual([value.term for value in result.two], ["训练吗"])
        self.assertEqual(
            [value.term for value in result.three],
            ["训练吗现在"],
        )
        self.assertEqual(set(result.two[0].sources), {"direct_multi2"})

    def test_chain_and_bridge_are_merged_for_the_same_seed(self) -> None:
        index = {
            "word": {
                1: {("开始",): [("训练", 10, 1)]},
                2: {},
                3: {},
                4: {},
            },
            "char": {},
            "domain": {"conversation": []},
            "global": [],
            "chain": {
                2: {"训练": [("训练模型", 6, 2)]},
                3: {},
            },
            "bridge": {
                2: {("开始", "训练"): [("训练计划", 7, 2)]},
                3: {},
            },
            "multi_direct": {},
            "config": {"chain_seed_limit": 1, "bridge_seed_limit": 1},
        }
        case = {
            "case_id": "validation-1",
            "domain": "conversation",
            "context_tokens": ["开始"],
        }

        result = build_case_span_pools(index, case)

        self.assertEqual(
            {value.term for value in result.two},
            {"训练模型", "训练计划"},
        )

    def test_multi_context_uses_longer_context_without_first_word_seed(self) -> None:
        index = {
            "word": {1: {}, 2: {}, 3: {}, 4: {}},
            "char": {},
            "domain": {"conversation": []},
            "global": [],
            "chain": {2: {}, 3: {}},
            "bridge": {2: {}, 3: {}},
            "multi_direct": {},
            "multi_context": {
                2: {
                    ("开始", "学习"): [
                        ("训练吗", 4, 2),
                        ("训练吗现在", 3, 3),
                    ]
                }
            },
            "config": {},
        }
        case = {
            "case_id": "validation-1",
            "domain": "conversation",
            "context_tokens": ["我们", "开始", "学习"],
        }

        result = build_case_span_pools(index, case)

        self.assertEqual([value.term for value in result.two], ["训练吗"])
        self.assertEqual([value.term for value in result.three], ["训练吗现在"])
        self.assertEqual(set(result.two[0].sources), {"context2_multi2"})

    def test_split_preserves_same_surface_in_multiple_span_pools(self) -> None:
        shared = RetrievedCandidate(term="研究生命")
        shared.add("ngram", 0.8, 1, 1)
        shared.add("ngram_multi", 0.7, 2, 2)
        shared.finish()

        result = split_candidates_by_span([shared])

        self.assertEqual([value.term for value in result.one], ["研究生命"])
        self.assertEqual([value.term for value in result.two], ["研究生命"])
        self.assertEqual(result.one[0].pool_spans, {1})
        self.assertEqual(result.two[0].pool_spans, {2})
        self.assertEqual(set(result.one[0].sources), {"ngram"})
        self.assertEqual(set(result.two[0].sources), {"ngram_multi"})

    def test_hybrid_merge_normalizes_and_deduplicates_inside_each_span(self) -> None:
        base = pools([], [], [])
        row = {
            "candidates": [
                {
                    "term": "一起工作",
                    "span": 2,
                    "log_probability": math.log(0.6),
                },
                {
                    "term": "一起工作",
                    "span": 2,
                    "log_probability": math.log(0.5),
                },
                {
                    "term": "一起工作",
                    "span": 3,
                    "log_probability": math.log(0.4),
                },
            ]
        }

        result = merge_hybrid_span_pools(base, row)

        self.assertEqual(len(result.two), 1)
        self.assertEqual(len(result.three), 1)
        self.assertEqual(result.two[0].pool_spans, {2})
        self.assertEqual(result.three[0].pool_spans, {3})
        self.assertEqual(result.two[0].source_ranks["hybrid"], 1)

    def test_composition_protects_each_pool_and_deduplicates_final_terms(self) -> None:
        value = pools(
            [
                candidate("共享", 1, 1.0),
                candidate("单词", 1, 0.9),
                candidate("单词二", 1, 0.8),
            ],
            [
                candidate("共享", 2, 1.0),
                candidate("二词一", 2, 0.9),
                candidate("二词二", 2, 0.8),
            ],
            [
                candidate("三词一", 3, 1.0),
                candidate("三词二", 3, 0.9),
            ],
        )

        selected = compose_span_pools(
            value,
            SpanPoolQuotas(one=2, two=2, three=2),
            limit=6,
        )
        terms = {item.term for item in selected}

        self.assertEqual(len(selected), 6)
        self.assertIn("单词", terms)
        self.assertIn("二词一", terms)
        self.assertIn("二词二", terms)
        self.assertIn("三词一", terms)
        self.assertIn("三词二", terms)
        shared = next(item for item in selected if item.term == "共享")
        self.assertEqual(shared.pool_spans, {1, 2})

    def test_quota_fit_rejects_a_one_word_regression(self) -> None:
        case = {
            "case_id": "validation-1",
            "gold": {"one": "一词金标", "two": "二词金标", "three": None},
        }
        one = [
            candidate(f"一词干扰{index}", 1, 1.0 - index * 0.05, rank=index + 1)
            for index in range(5)
        ]
        one.append(candidate("一词金标", 1, 0.1, rank=6))
        two = [
            candidate("二词金标", 2, 1.0),
            candidate("二词干扰一", 2, 0.9),
            candidate("二词干扰二", 2, 0.8),
        ]
        selected, report = fit_span_pool_quotas(
            [case],
            {"validation-1": pools(one, two, [])},
            quota_grid=(
                SpanPoolQuotas(4, 3, 0),
                SpanPoolQuotas(6, 1, 0),
            ),
            maximum_one_recall_drop=0.0,
            limit=7,
        )

        self.assertEqual(selected, SpanPoolQuotas(6, 1, 0))
        self.assertFalse(report["trials"][0]["accepted"])
        self.assertTrue(report["trials"][1]["accepted"])
        self.assertEqual(report["selected"]["recall"]["one"], 1.0)
        self.assertEqual(report["selected"]["recall"]["two"], 1.0)
        self.assertFalse(report["test_used_for_selection"])


if __name__ == "__main__":
    unittest.main()
