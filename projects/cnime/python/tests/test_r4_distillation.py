from __future__ import annotations

import unittest

from cnime_train.phrase_retrieval import RetrievedCandidate
from cnime_train.r4_distillation import (
    DistillationLimits,
    candidate_survives,
    distill_ranked_pool,
    interleave_ranked_pools,
    rank_reserved_union_pool,
    rank_union_rrf_pool,
    source_rank_maps,
)


def candidate(term: str, source: str, rank: int, span: int) -> RetrievedCandidate:
    result = RetrievedCandidate(term=term)
    result.add(source, 1.0, rank, span)
    result.finish()
    return result


class R4DistillationTests(unittest.TestCase):
    def test_pruned_direct_candidate_can_survive_from_another_source(self) -> None:
        limits = DistillationLimits(32, 24, 8, 6, 64, 64)
        value = candidate("训练吗", "direct_multi2", 40, 2)
        value.add("bridge2", 0.8, 3, 2)

        self.assertTrue(candidate_survives(value, limits))

    def test_distilled_pool_obeys_hard_limit_and_source_rank(self) -> None:
        limits = DistillationLimits(1, 1, 1, 1, 1, 1)
        pruned = candidate("被裁掉", "direct_multi2", 2, 2)
        kept = candidate("被保留", "direct_multi2", 1, 2)

        result = distill_ranked_pool([pruned, kept], 2, limits)

        self.assertEqual([value.term for value in result], ["被保留"])

    def test_source_rank_maps_reorders_seed_local_ranks_by_evidence(self) -> None:
        weak = candidate("弱", "chain2", 1, 2)
        weak.sources["chain2"] = 0.2
        strong = candidate("强", "chain2", 5, 2)
        strong.sources["chain2"] = 0.9

        ranks = source_rank_maps([weak, strong])

        self.assertEqual(ranks["chain2"], {"强": 1, "弱": 2})

    def test_rrf_preserves_a_candidate_strong_in_a_minor_branch(self) -> None:
        dominant = [
            candidate(f"主{i}", "hybrid", i + 1, 2)
            for i in range(8)
        ]
        protected = candidate("支路命中", "context4_multi2", 1, 2)
        protected.heuristic_score = 0.01

        result = rank_union_rrf_pool(
            dominant + [protected],
            limit=3,
            rrf_k=8.0,
        )

        self.assertIn("支路命中", [value.term for value in result])

    def test_rrf_rejects_mismatched_teacher_scores(self) -> None:
        with self.assertRaisesRegex(ValueError, "teacher score count"):
            rank_union_rrf_pool(
                [candidate("一", "hybrid", 1, 2)],
                limit=1,
                rrf_k=8.0,
                teacher_scores=[],
                teacher_weight=1.0,
            )

    def test_reserved_union_keeps_prefixes_before_rrf_backfill(self) -> None:
        values = [
            candidate("混合", "hybrid", 1, 2),
            candidate("直接", "direct_multi2", 1, 2),
            candidate("上下文", "context2_multi2", 1, 2),
            candidate("回填", "chain2@0", 1, 2),
        ]

        result = rank_reserved_union_pool(
            values,
            rrf_ranked=list(reversed(values)),
            limit=3,
            hybrid_quota=1,
            direct_quota=1,
            context_quota=1,
        )

        self.assertEqual(
            [value.term for value in result],
            ["混合", "直接", "上下文"],
        )

    def test_association_does_not_consume_core_direct_reserve(self) -> None:
        core = candidate("核心", "direct_multi2", 1, 2)
        association = candidate("关联", "direct_multi2_assoc", 1, 2)

        result = rank_reserved_union_pool(
            [core, association],
            rrf_ranked=[association, core],
            limit=1,
            hybrid_quota=0,
            direct_quota=1,
            context_quota=0,
        )

        self.assertEqual([value.term for value in result], ["核心"])

    def test_interleave_ranked_pools_is_weighted_and_deduplicated(self) -> None:
        a = [candidate(value, "hybrid", rank, 2) for rank, value in enumerate(
            ("甲", "乙", "丙"), 1
        )]
        b = [candidate(value, "direct_multi2", rank, 2) for rank, value in enumerate(
            ("甲", "丁"), 1
        )]

        result = interleave_ranked_pools([a, b], [2, 1])

        self.assertEqual(
            [value.term for value in result],
            ["甲", "乙", "丙", "丁"],
        )

    def test_reserved_union_can_bound_early_seed_bridge_prefixes(self) -> None:
        values = [
            candidate("早种子", "bridge2@1", 2, 2),
            candidate("晚种子", "bridge2@8", 1, 2),
            candidate("回填", "chain2@0", 1, 2),
        ]

        result = rank_reserved_union_pool(
            values,
            rrf_ranked=list(reversed(values)),
            limit=2,
            hybrid_quota=0,
            direct_quota=0,
            context_quota=0,
            bridge_seed_limit=4,
            bridge_quota=2,
        )

        self.assertEqual(
            [value.term for value in result],
            ["早种子", "回填"],
        )


if __name__ == "__main__":
    unittest.main()
