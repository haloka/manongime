from __future__ import annotations

import unittest
from pathlib import Path

from cnime_train.rime_horizontal import (
    ActionBuffer,
    candidate_fingerprint,
    character_accuracy,
    normalize_tone_pinyin,
    read_keystroke_cases,
)


class RimeHorizontalTests(unittest.TestCase):
    def test_replays_correction_actions(self) -> None:
        buffer = ActionBuffer()
        for action in ("n", "i", "x", "h", "a", "o", "<HOME>", "<RIGHT>", "<RIGHT>", "<DEL>", "<END>"):
            buffer.apply(action)
        self.assertEqual(buffer.text, "nihao")
        self.assertEqual(buffer.cursor, len(buffer.text))

    def test_normalizes_tone_encoded_pinyin(self) -> None:
        self.assertEqual(normalize_tone_pinyin("nǐ hǎo"), "nihao")
        self.assertEqual(normalize_tone_pinyin("lǚ sè"), "lvse")
        self.assertEqual(normalize_tone_pinyin("ni3 hao3"), "nihao")

    def test_candidate_fingerprint_ignores_latency_by_contract(self) -> None:
        rows = [("case", 1, 1, "你"), ("case", 2, 1, "你好")]
        self.assertEqual(candidate_fingerprint(rows), candidate_fingerprint(rows))
        self.assertNotEqual(
            candidate_fingerprint(rows),
            candidate_fingerprint([("case", 1, 1, "尼")]),
        )

    def test_character_accuracy_uses_global_edit_distance(self) -> None:
        self.assertAlmostEqual(
            character_accuracy([("你好", "你好"), ("输入法", "输入")]),
            0.8,
        )

    def test_v1_freezes_user_reported_multiword_question_particle(self) -> None:
        root = Path(__file__).parents[2]
        cases = read_keystroke_cases(
            root / "benchmarks" / "data" / "keystroke-quality-v1.tsv"
        )
        focus = next(case for case in cases if case.case_id == "KQ-EXACT-tech-014")
        self.assertEqual(len(cases), 87)
        self.assertEqual("".join(focus.actions), "xunlianma")
        self.assertEqual(focus.target_text, "训练吗")
        self.assertEqual(focus.baseline_actions, 10)
        self.assertEqual(
            focus.source_ref, "user-reported-multiword-question-particle"
        )


if __name__ == "__main__":
    unittest.main()
