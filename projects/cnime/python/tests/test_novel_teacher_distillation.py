from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

import numpy as np

from cnime_train.novel_teacher_distillation import (
    load_vocabulary_policy,
    schema_two_candidate_features,
    select_context_positions,
    split_two_token_term,
)


class NovelTeacherDistillationTest(unittest.TestCase):
    def make_vocabulary(self, directory: str) -> Path:
        path = Path(directory) / "vocab.tsv"
        path.write_text(
            "id\ttoken\ttrain_count\n"
            "0\t<unk>\t0\n"
            "1\t<s>\t0\n"
            "2\t</s>\t0\n"
            "3\t机器\t100\n"
            "4\t学习\t80\n"
            "5\t模型\t60\n"
            "6\t训练\t50\n"
            "7\t某专名\t1\n",
            encoding="utf-8",
        )
        return path

    def test_rare_context_is_masked_and_rare_target_is_dropped(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            policy = load_vocabulary_policy(
                self.make_vocabulary(directory),
                minimum_context_count=32,
                minimum_target_count=8,
            )
            corpus = Path(directory) / "train.tokens.txt"
            corpus.write_text(
                "某专名 机器 学习 模型 训练\n"
                "机器 某专名 学习\n",
                encoding="utf-8",
            )
            rows, report = select_context_positions(
                corpus,
                policy,
                maximum_positions=2,
                max_context=4,
                seed=7,
                purpose="test",
            )
        self.assertTrue(report["full_source_scan"])
        self.assertGreater(report["masked_context_tokens"], 0)
        self.assertTrue(any("<unk>" in row.safe_context for row in rows))
        self.assertTrue(all(row.target_id != 7 for row in rows))

    def test_candidate_terms_are_split_only_with_general_vocabulary(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            policy = load_vocabulary_policy(
                self.make_vocabulary(directory),
                minimum_context_count=32,
                minimum_target_count=8,
            )
            self.assertEqual(split_two_token_term("模型训练", policy), (5, 6))
            self.assertIsNone(split_two_token_term("某专名训练", policy))

    def test_schema_two_has_a_separate_numeric_residual_partition(self) -> None:
        features = schema_two_candidate_features(
            domain="technical-scholarly",
            context=("机器", "学习"),
            term="模型训练",
            sources={"direct_multi2_assoc": 3},
        )
        self.assertTrue(any(4096 <= value < 8192 for value in features))
        self.assertTrue(any(8192 <= value < 65535 for value in features))
        self.assertEqual(np.asarray(features).dtype.kind, "i")


if __name__ == "__main__":
    unittest.main()
