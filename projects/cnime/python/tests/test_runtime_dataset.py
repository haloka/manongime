import copy
import unittest
import importlib.util
from pathlib import Path
import sys

from cnime_train.runtime_dataset import observed_case, attach_primary_baseline


class RuntimeDatasetTests(unittest.TestCase):
    def fixture(self):
        source = {"case_id": "case", "split": "train", "source_group": "book-a",
                  "source_class": "local-private", "raw_pinyin": "laipanduanxia", "target": "来判断下"}
        candidate = {"stable_id": "1", "text": "来判断下", "normalized_pinyin": "lai pan duan xia",
                     "terms": ["来", "判断", "下"], "term_pinyin": ["lai", "pan duan", "xia"],
                     "word_boundary_after": [True, False, True, True], "base_score": 17.5,
                     "generation_rank": 1, "decoder_rank": 1, "product_rank": 1,
                     "consumed_input_bytes": 13, "lexical_covered_syllables": 2,
                     "total_syllables": 4, "term_count": 3, "correction_kind": "none",
                     "correction_cost": 0, "correction_count": 0}
        alternative = copy.deepcopy(candidate)
        alternative.update(stable_id="2", text="来判断西啊", normalized_pinyin="lai pan duan xi a",
                           terms=["来", "判断", "西", "啊"], term_pinyin=["lai", "pan duan", "xi", "a"],
                           word_boundary_after=[True, False, True, True, True], total_syllables=5,
                           term_count=4, generation_rank=3, decoder_rank=3)
        return source, {"schema": "cnime-runtime-training-paths-v1", "raw_pinyin": source["raw_pinyin"],
                        "context": "请你", "runtime_candidates": [candidate, alternative]}

    def test_real_boundaries_coverage_and_competing_reading_survive(self):
        source, runtime = self.fixture()
        case, audit = observed_case(source, runtime)
        self.assertEqual(audit["status"], "rankable")
        self.assertEqual(case["candidates"][0]["term_count"], 3)
        self.assertEqual(case["candidates"][0]["lexical_covered_syllables"], 2)
        self.assertEqual(case["candidates"][1]["normalized_pinyin"], "lai pan duan xi a")
        self.assertEqual(case["candidates"][1]["generation_rank"], 3)

    def test_missing_target_is_audited_without_injection(self):
        source, runtime = self.fixture()
        source["target"] = "来判断吓"
        case, audit = observed_case(source, runtime)
        self.assertIsNone(case)
        self.assertEqual(audit["status"], "target_not_recalled")
        self.assertEqual(len(runtime["runtime_candidates"]), 2)

    def test_score_units_are_preserved_and_invalid_units_rejected(self):
        source, runtime = self.fixture()
        runtime["runtime_candidates"][0].update(base_score=1000.0, base_log_score=14.907755, score_kind="LexiconFrequency")
        case, _ = observed_case(source, runtime)
        self.assertEqual(case["candidates"][0]["base_score"], 1000.0)
        self.assertEqual(case["candidates"][0]["base_log_score"], 14.907755)
        for bad in ["unknown", None]:
            runtime["runtime_candidates"][0]["score_kind"] = bad
            with self.assertRaisesRegex(ValueError, "base-score unit"):
                observed_case(source, runtime)

    def test_missing_and_invented_structure_is_rejected(self):
        for mutate in [lambda row: row.pop("terms"), lambda row: row.update(term_count=1),
                       lambda row: row.update(lexical_covered_syllables=5),
                       lambda row: row.update(word_boundary_after=[False, False, False, True])]:
            source, runtime = self.fixture()
            mutate(runtime["runtime_candidates"][0])
            with self.assertRaises(ValueError):
                observed_case(source, runtime)

    def test_unavailable_runtime_remains_in_the_audit_denominator(self):
        source, _ = self.fixture()
        case, audit = observed_case(source, None)
        self.assertIsNone(case)
        self.assertEqual(audit["status"], "runtime_record_missing")

    def test_completion_is_distinct_from_an_unrelated_cached_reading(self):
        source, runtime = self.fixture()
        source["raw_pinyin"] = runtime["raw_pinyin"] = "laipanduanxi"
        for row in runtime["runtime_candidates"]:
            row["consumed_input_bytes"] = len(source["raw_pinyin"])
        case, audit = observed_case(source, runtime)
        self.assertIsNotNone(case)
        self.assertEqual(audit["completion_candidates"], 2)
        source["raw_pinyin"] = runtime["raw_pinyin"] = "huang"
        for row in runtime["runtime_candidates"]:
            row["consumed_input_bytes"] = 5
        with self.assertRaisesRegex(ValueError, "does not consume"):
            observed_case(source, runtime)

    def test_legacy_builder_requires_real_paths_instead_of_flattening_candidates(self):
        path = Path(__file__).resolve().parents[2] / "scripts/build-structured-v2-training-dataset.py"
        spec = importlib.util.spec_from_file_location("cnime_runtime_dataset_builder_test", path)
        builder = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = builder
        spec.loader.exec_module(builder)
        source, runtime = self.fixture()
        legacy = {"case_id": "case", "pinyin": "lai pan duan xia", "target": source["target"],
                  "source_class": "licensed", "domain": "conversation", "candidates": []}
        with self.assertRaisesRegex(ValueError, "real runtime_path_record required"):
            builder.convert_case(legacy, "validation", path, 1)
        legacy["runtime_path_record"] = runtime
        converted = builder.convert_case(legacy, "validation", path, 1)
        self.assertEqual(converted["candidates"][0]["term_count"], 3)
        self.assertEqual(converted["candidates"][0]["word_boundary_after"], [True, False, True, True])

    def test_selective_calibration_compares_the_actual_primary_position(self):
        from cnime_train.structured_calibration import SelectiveRecord, evaluate_selective_gate
        record = SelectiveRecord(2, 1, 0, 0.8, baseline_index=1)
        result = evaluate_selective_gate([record], 0.7)
        self.assertEqual(result["improved"], 1)
        unavailable = SelectiveRecord(0, 1, 0, 0.8, baseline_index=-1, eligible=False)
        result = evaluate_selective_gate([unavailable], 0.7)
        self.assertEqual(result["accepted"], 0)
        self.assertEqual(result["mrr"], 0.0)

    def test_baseline_attachment_rejects_partial_and_missing_primary_choices(self):
        source, runtime = self.fixture()
        case, _ = observed_case(source, runtime)
        prediction = {"primary": [{"text": "来判断西啊", "consumed_input_bytes": 13},
                                  {"text": "来判断下", "consumed_input_bytes": 13}]}
        attach_primary_baseline(case, prediction)
        self.assertEqual((case["baseline_index"], case["baseline_target_rank"]), (1, 2))
        prediction["primary"][0]["consumed_input_bytes"] = 3
        prediction["primary"][1]["consumed_input_bytes"] = 3
        attach_primary_baseline(case, prediction)
        self.assertEqual((case["baseline_index"], case["baseline_target_rank"]), (-1, 0))

    def test_preservation_loss_protects_a_nonzero_primary_index(self):
        import torch
        from cnime_train.train_structured_v2 import structured_training_objective
        scores = torch.tensor([[1.0, 1.1, 1.2]], requires_grad=True)
        targets = torch.tensor([1])
        plain = structured_training_objective(scores, targets, 0.0, 0.25)
        protected = structured_training_objective(scores, targets, 0.75, 0.25, torch.tensor([1]))
        self.assertGreater(float(protected.detach()), float(plain.detach()))

    def test_quantized_evaluation_uses_the_same_actual_primary_baseline(self):
        import numpy as np
        from types import SimpleNamespace
        from unittest.mock import patch
        from cnime_train.export_structured_v2 import evaluate_quantized
        case = SimpleNamespace(candidates=[SimpleNamespace(stable_id="target"),
                                           SimpleNamespace(stable_id="primary")],
                               target_stable_id="target", baseline_index=1, baseline_target_rank=2)
        with patch("cnime_train.export_structured_v2.run_ort", return_value=np.array([[3.0, 1.0]])):
            result = evaluate_quantized(None, None, [case], 1, selective_threshold=0.75)
        self.assertEqual(result["baseline_top1"], 0.0)
        self.assertEqual(result["generation_baseline_top1"], 1.0)
        self.assertEqual(result["selective_gate"]["improved"], 1)


if __name__ == "__main__":
    unittest.main()
