import importlib.util
from pathlib import Path
import unittest
import numpy as np


def load_script(name):
    path = Path(__file__).resolve().parents[2] / "scripts" / name
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class LanguageExperimentTests(unittest.TestCase):
    def fixture(self):
        raw = "houxuanzi"
        source = {"case_id":"case", "raw_pinyin":raw, "target":"候选子"}
        request = {"baseline_index":0, "candidates":[
            {"text":"候选字", "base_score":10000.0, "base_log_score":10.0, "score_kind":"LexiconFrequency", "correction_cost":0},
            {"text":"候选子", "base_score":9.0, "base_log_score":9.0, "score_kind":"DecoderLogScore", "correction_cost":0},
        ]}
        predictions = {"case":{"primary":[{"text":"候选字", "consumed_input_bytes":len(raw)}]}}
        features = {"case":(np.array([-100.0, 0.0]), np.array([False, False]))}
        return source, request, predictions, features

    def test_direct_anchor_guard_and_actual_log_units(self):
        module = load_script("evaluate-character-language.py")
        source, request, predictions, features = self.fixture()
        common = dict(sources=[source], requests={"case":request}, predictions=predictions, features=features,
                      weight=1.0, margin=1.0, normalization="sum", minimum_chars=3, observed_log_scores=True)
        metrics, details = module.evaluate(**common, protect_direct_baseline=True)
        self.assertFalse(details[0]["changed"])
        metrics, details = module.evaluate(**common, protect_direct_baseline=False)
        self.assertEqual(metrics["improved"], 1)
        self.assertEqual(details[0]["selected"], "候选子")

    def test_missing_recall_keeps_the_original_denominator(self):
        module = load_script("evaluate-character-language.py")
        source, request, predictions, features = self.fixture()
        absent = {**source, "case_id":"missing"}
        predictions["missing"] = {"primary":[]}
        metrics, details = module.evaluate([source, absent], {"case":request}, predictions, features,
                                           weight=1.0, margin=1.0, normalization="sum", minimum_chars=3,
                                           observed_log_scores=True)
        self.assertEqual((metrics["cases"], metrics["rankable"], metrics["improved"]), (2, 1, 1))
        self.assertEqual(metrics["net_gain_fraction"], 0.5)
        self.assertFalse(details[1]["changed"])

    def test_partial_primary_is_not_replaced_with_a_fabricated_baseline(self):
        module = load_script("evaluate-character-language.py")
        source, request, predictions, features = self.fixture()
        request["baseline_index"] = -1
        predictions["case"]["primary"] = [{"text":"候选", "consumed_input_bytes":7}]
        _, details = module.evaluate([source], {"case":request}, predictions, features,
                                     weight=1.0, margin=1.0, normalization="sum", minimum_chars=3,
                                     observed_log_scores=True)
        self.assertFalse(details[0]["changed"])
        self.assertEqual(details[0]["selected"], "候选")

    def test_model_scores_do_not_use_the_expected_target(self):
        module = load_script("evaluate-character-language.py")
        source, request, predictions, features = self.fixture()
        selected = []
        for target in ("候选字", "候选子", "不存在的目标"):
            _, details = module.evaluate([{**source, "target":target}], {"case":request}, predictions, features,
                                         weight=1.0, margin=1.0, normalization="sum", minimum_chars=3,
                                         observed_log_scores=True)
            selected.append(details[0]["selected"])
        self.assertEqual(selected, ["候选子"] * 3)

    def test_sentence_split_is_deterministic_and_length_sampling_is_bounded(self):
        module = load_script("prepare-language-ranking-experiment.py")
        self.assertEqual(module.split_for("这是一个普通输入"), module.split_for("这是一个普通输入"))
        for minimum, maximum in ((3, 6), (7, 14)):
            span = module.candidate_span(["这是", "一个", "普通", "输入", "示例", "文本"], bytes(32), minimum, maximum)
            self.assertIsNotNone(span)
            self.assertLessEqual(len(span[1]), maximum)
            self.assertGreaterEqual(len(span[1]), minimum)


if __name__ == "__main__":
    unittest.main()
