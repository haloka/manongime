from __future__ import annotations

import sys
import unittest
from pathlib import Path

PYTHON_DIR = Path(__file__).resolve().parents[1]
if str(PYTHON_DIR) not in sys.path:
    sys.path.insert(0, str(PYTHON_DIR))

from cnime_train.clean_lexicon_builder import (  # noqa: E402
    BenchmarkExclusionFilter,
    LEXICALIZED_INHERENT_XHAO_HEADS,
    NON_RESULTATIVE_VHAO_HEADS,
    SINGLE_VULGAR_CHARS,
    STRONG_PROFANITY_RE,
    calibrate_vhao_weight,
    compute_vhao_parity_threshold,
    fix_qian_gan_misconversion,
    is_malformed_radical_term,
    is_pure_chinese_numeral_noise,
)


class CleanLexiconBuilderHygieneTests(unittest.TestCase):
    def test_non_resultative_vhao_heads_block_pseudo_words(self) -> None:
        for bad_head in ("跟", "地", "得", "的", "单", "但", "惊", "闪", "滴", "低", "该", "题", "山", "门", "病", "远", "哭", "漏"):
            self.assertIn(bad_head, NON_RESULTATIVE_VHAO_HEADS, f"{bad_head} must be blocked")
        for valid_verb in ("建", "配", "切", "改", "装", "调", "写", "做", "办", "搞", "连", "分"):
            self.assertNotIn(valid_verb, NON_RESULTATIVE_VHAO_HEADS, f"{valid_verb} must remain allowed")
        self.assertIn("你", LEXICALIZED_INHERENT_XHAO_HEADS)

    def test_three_tier_vhao_calibration_prevents_xhao_inversion_and_keeps_lattice(self) -> None:
        # Jianhao: W_1+1 ~ 51788, 减号 M_other=28000 < 35000, strong dev cooccur -> ~59556 > 51788
        w_jian = calibrate_vhao_weight(
            cur_weight=220_000.0,
            vc=50,
            w_1p1=51_788.0,
            m_other_trusted=28_000.0,
            is_lexicalized=False,
            strong_dev_cooccur=True,
        )
        self.assertGreater(w_jian, 51_788.0)
        self.assertLess(w_jian, 70_000.0)

        # Fenhao: 分号 M_other=30000, non-exempt V+好 capped <= 0.45 * M_other
        w_fen = calibrate_vhao_weight(
            cur_weight=220_000.0,
            vc=10,
            w_1p1=15_000.0,
            m_other_trusted=30_000.0,
            is_lexicalized=False,
            strong_dev_cooccur=False,
        )
        self.assertLessEqual(w_fen, 0.45 * 30_000.0)

        # Peihao: M_other < 5000, calibrated to 1.20 * W_1+1 + 300*vc clamped in [14000, 68000]
        w_pei = calibrate_vhao_weight(
            cur_weight=220_000.0,
            vc=15,
            w_1p1=4_027.0,
            m_other_trusted=1_200.0,
            is_lexicalized=False,
            strong_dev_cooccur=False,
        )
        self.assertGreaterEqual(w_pei, 14_000.0)
        self.assertLessEqual(w_pei, 68_000.0)

        # Lexicalized X好 keeps natural corpus weight
        self.assertEqual(
            calibrate_vhao_weight(90_000.0, 40, 12_000.0, 2_965.0, is_lexicalized=True),
            90_000.0,
        )
        self.assertAlmostEqual(compute_vhao_parity_threshold(100_000.0, 100_000.0), 100_000.0 * 100_000.0 * 2.061153622438558e-9, places=2)

    def test_numeral_radical_and_qian_gan_cleaners(self) -> None:
        self.assertTrue(is_pure_chinese_numeral_noise("三千九百二十九", tok_freqs={}, dict_terms=set()))
        self.assertFalse(is_pure_chinese_numeral_noise("十万八千里", tok_freqs={"十万八千里": 120}, dict_terms=set()))
        self.assertFalse(is_pure_chinese_numeral_noise("二十", tok_freqs={}, dict_terms=set()))
        self.assertTrue(is_malformed_radical_term("地尔硫艹卓"))
        self.assertFalse(is_malformed_radical_term("阿司匹林"))
        self.assertEqual(fix_qian_gan_misconversion("qian qing men", "干清门"), "乾清门")
        self.assertEqual(fix_qian_gan_misconversion("qian xian guo kui", "干县锅盔"), "乾县锅盔")
        self.assertEqual(fix_qian_gan_misconversion("gan jing", "干净"), "干净")

    def test_benchmark_exclusion_filter_ignores_pure_ascii_spans_and_blocks_han_spans(self) -> None:
        import json
        import tempfile

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            bench_dir = root / "cnime-research" / "benchmarks" / "candidate-hygiene-v1" / "suites"
            bench_dir.mkdir(parents=True, exist_ok=True)
            rows = [
                {"case_id": "ascii-01", "raw_pinyin": "json", "context": "", "target": "JSON"},
                {"case_id": "han-01", "raw_pinyin": "qiangdekepa", "context": "", "target": "强得可怕"},
                {"case_id": "han-02", "raw_pinyin": "fanghao", "context": "把东西", "target": "放好"},
                {"case_id": "mix-01", "raw_pinyin": "yongnodexiehouduan", "context": "", "target": "用Node写后端"},
            ]
            (bench_dir / "sample.jsonl").write_text(
                "\n".join(json.dumps(r, ensure_ascii=False) for r in rows) + "\n",
                encoding="utf-8",
            )
            excl = BenchmarkExclusionFilter.from_root(root)
            self.assertFalse(excl.matches_line("读取 JSON 配置文件并解析字段"))
            self.assertTrue(excl.matches_line("这个模型强得可怕啊"))
            self.assertTrue(excl.matches_line("请你把东西放好再走"))
            self.assertTrue(excl.matches_line("我们用Node写后端接口"))

    def test_tiered_lm_exclusion_preserves_tech_phrases_and_blocks_hygiene_and_6han(self) -> None:
        import json
        import tempfile

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            hyg_dir = root / "cnime-research" / "benchmarks" / "candidate-hygiene-v1" / "suites"
            tech_dir = root / "cnime-research" / "benchmarks" / "release-baseline-v1" / "suites"
            hyg_dir.mkdir(parents=True, exist_ok=True)
            tech_dir.mkdir(parents=True, exist_ok=True)
            (hyg_dir / "hyg.jsonl").write_text(
                "\n".join(
                    json.dumps(r, ensure_ascii=False)
                    for r in [
                        {"case_id": "h1", "context": "", "target": "强得可怕"},
                        {"case_id": "h2", "context": "把东西", "target": "放好"},
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            (tech_dir / "tech.jsonl").write_text(
                "\n".join(
                    json.dumps(r, ensure_ascii=False)
                    for r in [
                        {"case_id": "t1", "context": "", "target": "应用程序"},
                        {"case_id": "t2", "context": "Gateway API 目前不", "target": "支持配置"},
                        {"case_id": "t3", "context": "", "target": "明天有重要的会议"},
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            lm_excl = BenchmarkExclusionFilter.from_root(
                root,
                min_span_han=6,
                strict_4char_dir_markers=("candidate-hygiene-v1",),
            )
            # candidate-hygiene-v1 >=4 Han spans still blocked
            self.assertTrue(lm_excl.matches_line("这个模型强得可怕啊"))
            self.assertTrue(lm_excl.matches_line("请你把东西放好再走"))
            # 6+ Han spans & context+target from legacy suites still blocked
            self.assertTrue(lm_excl.matches_line("她说目前不支持配置此项"))
            self.assertTrue(lm_excl.matches_line("提醒明天有重要的会议召开"))
            # Exact standalone 4-char target blocked, while healthy tech lines containing it are preserved
            self.assertTrue(lm_excl.matches_line("应用程序"))
            self.assertFalse(lm_excl.matches_line("可以通过配置文件重启应用程序"))

    def test_strong_profanity_regex_demotes_standalone_vulgar_without_harming_compounds(self) -> None:
        self.assertIn("屄", SINGLE_VULGAR_CHARS)
        for vulgar in ("我日", "我操", "日你", "傻逼", "煞笔", "操你", "操你妈", "日你妈", "喂屎", "婊子"):
            self.assertIsNotNone(STRONG_PROFANITY_RE.search(vulgar), f"{vulgar} must match STRONG_PROFANITY_RE")
        for benign in ("我日常", "我日记", "我操作", "我操心", "今日你", "拉屎", "卧槽", "工作"):
            self.assertIsNone(STRONG_PROFANITY_RE.search(benign), f"{benign} must NOT match STRONG_PROFANITY_RE")

    def test_benchmark_exclusion_catches_punctuated_spans_and_expected_fields(self) -> None:
        import gzip
        import json
        import tempfile

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            bench_dir = root / "cnime-research" / "benchmarks" / "phase2-single-char-tail-v1"
            bench_dir.mkdir(parents=True, exist_ok=True)
            rows = [
                {"case_id": "p1", "context": "", "target": "这都不能组成词"},
                {"case_id": "p2", "context": "", "expect_any_candidate": ["按这个方案改吧", "按这个方案改改吧"]},
                {"case_id": "p3", "context": "", "expected_top1": "费了好多时间"},
                {"case_id": "p4", "context": "", "expected_top3": ["如果需要新开会话"]},
            ]
            (bench_dir / "probe.jsonl").write_text(
                "\n".join(json.dumps(r, ensure_ascii=False) for r in rows) + "\n",
                encoding="utf-8",
            )
            gz_path = root / "lccc_valid.jsonl.gz"
            with gzip.open(gz_path, "wt", encoding="utf-8") as fz:
                fz.write(json.dumps(["今 天 天 气 真 不 错 啊 哈 哈", "好 的"], ensure_ascii=False) + "\n")

            excl = BenchmarkExclusionFilter.from_root(root, extra_paths=[gz_path])
            self.assertEqual(excl.files_loaded, 2)
            # Punctuated versions MUST NOT bypass Han-stripped matching
            self.assertTrue(excl.matches_line("我觉得，这，都不能组成词！"))
            self.assertTrue(excl.matches_line("大家按这个方案，改吧。"))
            self.assertTrue(excl.matches_line("最近排查费了、好多时间"))
            self.assertTrue(excl.matches_line("如果，需要新开会话，请点击这里"))
            self.assertTrue(excl.matches_line("今天天气真不错啊哈哈！"))
            # Unrelated modern sentences stay allowed
            self.assertFalse(excl.matches_line("我们今天下午讨论分布式缓存架构设计。"))


if __name__ == "__main__":
    unittest.main()
