from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from cnime_train.phrase_retrieval import (
    FtrlFusion,
    attach_observed_references,
    build_phrase_bridge_index,
    build_phrase_index,
    evaluate_retrieval,
    load_phrase_index,
    load_baseline_tsv,
    retrieve_candidates,
    sampled_gold_cases,
    stable_hash,
)


class PhraseRetrievalTests(unittest.TestCase):
    def test_baseline_loader_preserves_named_source(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-baseline-") as value:
            path = Path(value) / "baseline.tsv"
            path.write_text(
                "case_id\tcandidate\tbase_weight\tbase_rank\tsegment_count\n"
                "case-1\t你好\t1.0\t1\t2\n",
                encoding="utf-8",
            )

            loaded = load_baseline_tsv(
                path, {"case-1"}, source_name="ngram_multi"
            )

        self.assertEqual(loaded["case-1"][0]["source"], "ngram_multi")

    def write_stage(self, root: Path) -> Path:
        split_lines = {
            "train": [
                "我 喜欢 猕猴桃",
                "我 喜欢 猕猴桃",
                "我 喜欢 苹果",
                "今天 天气 很 好",
            ],
            "validation": [
                "我 喜欢 猕猴桃",
                "我 喜欢 香蕉",
            ],
            "test": [
                "我 喜欢 猕猴桃",
                "今天 天气 很 好",
            ],
        }
        splits = {}
        for split, lines in split_lines.items():
            path = root / f"{split}.txt"
            path.write_text("\n".join(lines) + "\n", encoding="utf-8")
            splits[split] = {
                "output": str(path),
                "sources": [
                    {
                        "domain": "conversation",
                        "lines": len(lines),
                    }
                ],
            }
        manifest = root / "stage.json"
        manifest.write_text(
            json.dumps(
                {
                    "schema": "cnime-local-ceiling-ngram-stage-v1",
                    "splits": splits,
                }
            ),
            encoding="utf-8",
        )
        return manifest

    def test_fnv_hash_matches_rust_constant(self) -> None:
        self.assertEqual(stable_hash("test\0" + "0\0" + "1"), 2308224002888095362)

    def test_text_positions_include_binary_bos_offset(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-phrase-") as value:
            root = Path(value)
            self.write_stage(root)
            cases = sampled_gold_cases(
                root / "test.txt",
                "test",
                [(2, "conversation")],
                1,
                100,
            )
            self.assertEqual(cases[0]["case_id"], "NW-test-00000000-0001")
            self.assertEqual(cases[0]["gold"]["one"], "我")

    def test_candidate_independent_labels_and_observed_references(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-phrase-") as value:
            root = Path(value)
            manifest = json.loads(self.write_stage(root).read_text())
            cases = sampled_gold_cases(
                root / "test.txt",
                "test",
                [(2, "conversation")],
                1,
                100,
            )
            attach_observed_references(cases, root / "test.txt")
            target = next(case for case in cases if case["gold"]["one"] == "猕猴桃")
            self.assertEqual(target["gold"]["two"], None)
            self.assertIn("猕猴桃", target["references"])
            self.assertEqual(target["schema"], "cnime-nextword-case-v2")

    def test_phrase_index_retrieval_and_ftrl(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-phrase-") as value:
            root = Path(value)
            stage = self.write_stage(root)
            index_path = root / "phrase.bin"
            report = build_phrase_index(
                stage,
                index_path,
                phrase_capacity=100,
                context_capacities={2: 100, 3: 100, 4: 100},
                char_capacity=100,
                bucket_capacity=8,
            )
            self.assertTrue(report["train_only"])
            index = load_phrase_index(index_path)
            candidates = retrieve_candidates(
                index, ["我", "喜欢"], "conversation", limit=16
            )
            self.assertIn("猕猴桃", {candidate.term for candidate in candidates})

            model = FtrlFusion(dimension=256)
            case = {
                "context_tokens": ["我", "喜欢"],
                "domain": "conversation",
            }
            target = next(c for c in candidates if c.term == "猕猴桃")
            before = model.predict(model.features(case, target))
            for _ in range(20):
                model.update(model.features(case, target), 1.0, 5.0)
            self.assertGreater(model.predict(model.features(case, target)), before)

    def test_evaluator_keeps_retrieval_and_ranking_failures_separate(self) -> None:
        index = {
            "schema": "cnime-phrase-index-v1",
            "word": {1: {("喜欢",): [("猕猴桃", 3, 1)]}, 2: {}, 3: {}, 4: {}},
            "char": {4: {}, 8: {}, 16: {}},
            "domain": {"conversation": []},
            "global": [],
        }
        case = {
            "schema": "cnime-nextword-case-v2",
            "case_id": "a",
            "split": "test",
            "domain": "conversation",
            "context": "我 喜欢",
            "context_tokens": ["我", "喜欢"],
            "gold": {"one": "猕猴桃", "two": None, "three": None},
            "references": ["猕猴桃"],
        }
        metrics, ledger = evaluate_retrieval(index, [case], {}, None)
        self.assertEqual(metrics["oracle_recall_at_128"]["one"], 100.0)
        self.assertEqual(metrics["exact_top3"]["one"], 100.0)
        self.assertEqual(metrics["conditional_exact_top3"], 100.0)
        self.assertEqual(ledger, [])

    def test_k128_source_quotas_preserve_ngram_candidates(self) -> None:
        index = {
            "schema": "cnime-phrase-index-v1",
            "word": {1: {("上文",): []}, 2: {}, 3: {}, 4: {}},
            "char": {4: {}, 8: {}, 16: {}},
            "domain": {"conversation": []},
            "global": [],
        }

        class Semantic:
            def search(self, _context, limit=64):
                return [
                    {"term": f"语义{i}", "score": 1.0, "rank": i + 1, "span": 1}
                    for i in range(limit)
                ]

        baseline = [
            {"term": f"基线{i}", "base_weight": 1.0, "rank": i + 1, "span": 1}
            for i in range(64)
        ]
        candidates = retrieve_candidates(
            index,
            ["上文"],
            "conversation",
            baseline,
            128,
            Semantic(),
        )
        terms = {candidate.term for candidate in candidates}
        self.assertTrue({f"基线{i}" for i in range(64)}.issubset(terms))

    def test_chained_generation_expands_a_retrieved_first_word(self) -> None:
        index = {
            "schema": "cnime-phrase-index-v2",
            "word": {1: {}, 2: {}, 3: {}, 4: {}},
            "char": {4: {}, 8: {}, 16: {}},
            "domain": {"conversation": []},
            "global": [],
            "chain": {
                2: {"吃": [("吃猕猴桃", 7, 2)]},
                3: {"吃": [("吃一个猕猴桃", 5, 3)]},
            },
            "bridge": {2: {}, 3: {}},
        }
        baseline = [
            {"term": "吃", "base_weight": 1.0, "rank": 1, "span": 1}
        ]
        candidates = retrieve_candidates(
            index,
            ["今天", "想"],
            "conversation",
            baseline,
            128,
        )
        terms = {candidate.term for candidate in candidates}
        self.assertIn("吃猕猴桃", terms)
        self.assertIn("吃一个猕猴桃", terms)
        chained = next(
            candidate for candidate in candidates if candidate.term == "吃猕猴桃"
        )
        self.assertIn("chain2@0", chained.sources)

    def test_bridge_generation_uses_context_and_first_word(self) -> None:
        index = {
            "schema": "cnime-phrase-index-v2",
            "word": {1: {}, 2: {}, 3: {}, 4: {}},
            "char": {1: {}, 2: {}, 3: {}, 4: {}, 6: {}, 8: {}, 12: {}, 16: {}},
            "domain": {"conversation": []},
            "global": [],
            "chain": {2: {}, 3: {}},
            "bridge": {
                2: {("想", "吃"): [("吃猕猴桃", 3, 2)]},
                3: {},
            },
        }
        baseline = [
            {"term": "吃", "base_weight": 1.0, "rank": 1, "span": 1}
        ]
        candidates = retrieve_candidates(
            index,
            ["今天", "想"],
            "conversation",
            baseline,
            128,
        )
        target = next(
            candidate for candidate in candidates if candidate.term == "吃猕猴桃"
        )
        self.assertIn("bridge2@0", target.sources)

    def test_multi_ngram_receives_a_separate_k128_quota(self) -> None:
        index = {
            "schema": "cnime-phrase-index-v2",
            "word": {
                1: {
                    ("上下文",): [
                        (f"填充{rank}", 200 - rank, 1)
                        for rank in range(80)
                    ]
                }
            },
            "char": {},
            "domain": {},
            "global": [],
            "chain": {2: {}, 3: {}},
            "bridge": {2: {}, 3: {}},
            "config": {},
        }
        baseline = [
            {
                "term": f"单{rank}",
                "base_weight": 100 - rank,
                "rank": rank,
                "span": 1,
                "source": "ngram",
            }
            for rank in range(1, 65)
        ] + [
            {
                "term": f"短语{rank}",
                "base_weight": 50 - rank,
                "rank": rank,
                "span": 2,
                "source": "ngram_multi",
            }
            for rank in range(1, 25)
        ] + [
            {
                "term": f"多词流单字{rank}",
                "base_weight": 80 - rank,
                "rank": rank,
                "span": 1,
                "source": "ngram_multi",
            }
            for rank in range(1, 9)
        ]

        candidates = retrieve_candidates(
            index, ["上下文"], "conversation", baseline, 128
        )
        terms = {candidate.term for candidate in candidates}

        self.assertIn("单64", terms)
        self.assertIn("短语24", terms)

    def test_repeated_sources_do_not_overflow_and_prune_primary_quota(self) -> None:
        repeated = [
            (f"重复{rank}", 200 - rank, 1)
            for rank in range(80)
        ]
        index = {
            "schema": "cnime-phrase-index-v2",
            "word": {1: {("上下文",): repeated}},
            "char": {4: {"上下文": repeated}},
            "domain": {"conversation": repeated},
            "global": repeated,
            "chain": {2: {}, 3: {}},
            "bridge": {2: {}, 3: {}},
            "config": {},
        }
        baseline = [
            {
                "term": f"主{rank}",
                "base_weight": 65 - rank,
                "rank": rank,
                "span": 1,
                "source": "ngram",
            }
            for rank in range(1, 65)
        ]

        candidates = retrieve_candidates(
            index, ["上下文"], "conversation", baseline, 128
        )
        terms = {candidate.term for candidate in candidates}

        self.assertEqual(len(candidates), 128)
        self.assertTrue({f"主{rank}" for rank in range(1, 65)}.issubset(terms))

    def test_bridge_builder_attaches_to_existing_index(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-bridge-") as value:
            root = Path(value)
            stage = self.write_stage(root)
            base_path = root / "base.bin"
            build_phrase_index(
                stage,
                base_path,
                phrase_capacity=100,
                context_capacities={2: 100, 3: 100, 4: 100},
                char_capacity=100,
                bucket_capacity=8,
                maximum_sentences=4,
            )
            output = root / "bridge.bin"
            report = build_phrase_bridge_index(
                stage,
                base_path,
                output,
                bridge_capacity=100,
                bridge_bucket_capacities={2: 8, 3: 4},
                bridge_seed_limit=8,
                maximum_sentences=4,
            )
            self.assertTrue(report["train_only"])
            index = load_phrase_index(output)
            self.assertEqual(index["schema"], "cnime-phrase-index-v3")
            self.assertTrue(index["bridge"][2])


if __name__ == "__main__":
    unittest.main()
