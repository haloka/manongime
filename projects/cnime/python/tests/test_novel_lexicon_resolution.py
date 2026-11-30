from __future__ import annotations

import importlib.util
import unittest
from pathlib import Path


def load_module():
    path = Path(__file__).parents[2] / "scripts" / "resolve-novel-lexicon.py"
    spec = importlib.util.spec_from_file_location("resolve_novel_lexicon", path)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class NovelLexiconResolutionTests(unittest.TestCase):
    def test_aho_matcher_reports_overlapping_terms(self) -> None:
        module = load_module()
        matcher = module.AhoMatcher(["现金", "先进", "先进模型", "模型"])
        self.assertEqual(
            list(matcher.finditer("使用先进模型")),
            [
                ("先进", 2, 4),
                ("先进模型", 2, 6),
                ("模型", 4, 6),
            ],
        )

    def test_vote_is_deterministic(self) -> None:
        module = load_module()
        winner, share, votes = module.select_vote(["xing", "xing", "hang"])
        self.assertEqual(winner, "xing")
        self.assertAlmostEqual(share, 2 / 3)
        self.assertEqual(votes, {"hang": 1, "xing": 2})

    def test_tones_are_removed_without_changing_syllables(self) -> None:
        module = load_module()
        self.assertEqual(module.strip_tones(("xian1", "jin4")), "xian jin")
        self.assertIsNone(module.strip_tones(("xian1", None)))

    def test_embedded_policy_terms_block_longer_candidates(self) -> None:
        module = load_module()
        self.assertEqual(module.embedded_policy_term("帐号密码", {"帐号"}), "帐号")


if __name__ == "__main__":
    unittest.main()
