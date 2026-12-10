from __future__ import annotations

import importlib.util
import tempfile
import unittest
from pathlib import Path


def load_module():
    path = Path(__file__).parents[2] / "scripts" / "mine-novel-lexicon.py"
    spec = importlib.util.spec_from_file_location("mine_novel_lexicon", path)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class NovelLexiconMiningTests(unittest.TestCase):
    def test_token_windows_are_bounded_and_include_compounds(self) -> None:
        module = load_module()
        values = list(module.windows(["本地", "小", "模型"]))
        terms = [row[0] for row in values]
        self.assertIn("本地", terms)
        self.assertIn("本地小", terms)
        self.assertIn("小模型", terms)
        self.assertNotIn("本地小模型", terms)

    def test_raw_windows_cover_unsegmented_candidates(self) -> None:
        module = load_module()
        values = list(module.raw_windows("先进模型"))
        terms = [row[0] for row in values]
        self.assertIn("先进", terms)
        self.assertIn("先进模型", terms)
        self.assertIn("模型", terms)
        self.assertNotIn("先进模型很", terms)

    def test_boundary_sketch_is_deterministic(self) -> None:
        module = load_module()
        self.assertEqual(module.hash_bit("前"), module.hash_bit("前"))
        self.assertEqual(module.hash_bit("前").bit_count(), 1)

    def test_base_entry_fragments_are_rejected(self) -> None:
        module = load_module()
        fragments = module.find_base_fragments(
            {"为什么", "实验室", "现金"}, {"为什", "验室", "现金", "不存在"}
        )
        self.assertEqual(fragments, {"为什", "验室"})

    def test_rime_policy_comments_form_a_denylist(self) -> None:
        module = load_module()
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "base.dict.yaml"
            source.write_text(
                "# 「渡劫、噗嗤」→「度劫、扑哧」\n---\n...\n度劫\tdu jie\t1\n",
                encoding="utf-8",
            )
            policy_directory = Path(directory) / "policy"
            policy_directory.mkdir()
            (policy_directory / "错别字.txt").write_text(
                "冒然\n# -_-\n不是错词\n", encoding="utf-8"
            )
            terms, policy = module.load_base_terms(Path(directory))
        self.assertEqual(terms, {"度劫"})
        self.assertTrue({"渡劫", "噗嗤", "冒然"}.issubset(policy))
        self.assertFalse({"度劫", "扑哧"} & policy)
        self.assertNotIn("不是错词", policy)


if __name__ == "__main__":
    unittest.main()
