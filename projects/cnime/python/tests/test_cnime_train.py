from __future__ import annotations

import json
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from unittest import mock

import torch

from cnime_train.data import Collator, build_vocabularies, load_cases, tensor_inputs
from cnime_train.model import ModelConfig, Ranker
from cnime_train.benchmark import percentile, prepare_cases
from cnime_train.structured_v2 import (
    StructuredCandidate,
    StructuredCase,
    StructuredCollator,
    StructuredModelConfig,
    StructuredRanker,
    StructuredResidualRankerV3,
    build_structured_ranker,
    build_vocab as build_structured_vocab,
    load_structured_cases,
    tensor_inputs as structured_tensor_inputs,
    validate_case as validate_structured_case,
)
from cnime_train.structured_calibration import (
    SelectiveRecord,
    evaluate_selective_gate,
    fit_selective_gate,
)
from cnime_train.train_structured_v2 import structured_training_objective
from cnime_train.export_structured_v2 import main as export_structured_main
from cnime_train.train import training_objective, warm_start_model


class TrainingToolTests(unittest.TestCase):
    def write_dataset(self, root: Path) -> Path:
        path = root / "ranking.jsonl"
        cases = [
            {
                "case_id": "a",
                "split": "train",
                "domain": "tech",
                "source_group": "train.txt",
                "context": "系统使用",
                "pinyin": "xian jin",
                "target": "先进",
                "candidates": [
                    {
                        "term": "先进",
                        "stable_id": "1",
                        "base_weight": 300,
                        "ngram_scores": [0.1, 0.2, 0.3, 0.4, 0.5],
                        "token_count": 2,
                    },
                    {"term": "现金", "stable_id": "2", "base_weight": 200},
                ],
            },
            {
                "case_id": "b",
                "split": "test",
                "domain": "finance",
                "source_group": "test.txt",
                "context": "柜台提取",
                "pinyin": "xian jin",
                "target": "现金",
                "candidates": [
                    {"term": "先进", "stable_id": "1", "base_weight": 300},
                    {"term": "现金", "stable_id": "2", "base_weight": 200},
                ],
            },
        ]
        path.write_text(
            "".join(json.dumps(case, ensure_ascii=False) + "\n" for case in cases),
            encoding="utf-8",
        )
        return path

    def test_gru_and_transformer_forward_shapes(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-train-test-") as value:
            data = self.write_dataset(Path(value))
            cases = load_cases(data)
            vocabularies = build_vocabularies(cases)
            collator = Collator(vocabularies, 64, 16, 8, 16)
            batch = collator(cases)
            for architecture in ["gru", "transformer"]:
                config = ModelConfig(
                    architecture=architecture,
                    char_vocab_size=len(vocabularies.chars),
                    pinyin_vocab_size=len(vocabularies.pinyin),
                    embedding_dim=16,
                    hidden_dim=32,
                    layers=2,
                    heads=4,
                    dropout=0.0,
                )
                scores = Ranker(config)(*tensor_inputs(batch))
                self.assertEqual(tuple(scores.shape), (2, 2))
                self.assertTrue(torch.isfinite(scores).all())
            privileged = Collator(vocabularies, 64, 16, 8, 16, 9)(cases)
            privileged_config = ModelConfig(
                architecture="gru",
                char_vocab_size=len(vocabularies.chars),
                pinyin_vocab_size=len(vocabularies.pinyin),
                embedding_dim=16,
                hidden_dim=32,
                layers=1,
                dropout=0.0,
                base_feature_dim=9,
            )
            privileged_scores = Ranker(privileged_config)(
                *tensor_inputs(privileged)
            )
            self.assertEqual(tuple(privileged_scores.shape), (2, 2))
            self.assertEqual(tuple(privileged["base_features"].shape), (2, 2, 9))
            self.assertAlmostEqual(
                float(privileged["base_features"][0, 0, 7]), 2.0 / 3.0
            )
            self.assertAlmostEqual(
                float(privileged["base_features"][0, 0, 8]), 2.0 / 8.0
            )

    def test_empty_context_uses_bos(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-train-test-") as value:
            data = self.write_dataset(Path(value))
            cases = load_cases(data)
            empty = cases[0].__class__(**{**cases[0].__dict__, "context": ""})
            vocabularies = build_vocabularies([empty])
            batch = Collator(vocabularies, 64, 16, 8, 16)([empty])
            self.assertEqual(int(batch["context_lengths"][0]), 1)
            self.assertEqual(int(batch["context_ids"][0, 0]), 2)

    def test_distillation_objective_uses_bounded_teacher_logits(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-train-test-") as value:
            cases = load_cases(self.write_dataset(Path(value)))
            vocabularies = build_vocabularies(cases)
            batch = Collator(vocabularies, 64, 16, 8, 16)(cases)
            batch["teacher_scores"] = torch.tensor([[5.0, 0.0], [0.0, 5.0]])
            scores = torch.zeros((2, 2), requires_grad=True)

            loss, distilled = training_objective(
                scores,
                batch,
                torch.nn.CrossEntropyLoss(),
                hard_weight=0.3,
                temperature=2.0,
            )

            self.assertTrue(torch.isfinite(loss))
            self.assertEqual(distilled, 2)
            loss.backward()
            self.assertIsNotNone(scores.grad)

    def test_partial_teacher_scores_are_rejected(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-train-test-") as value:
            data = self.write_dataset(Path(value))
            rows = [
                json.loads(line)
                for line in data.read_text(encoding="utf-8").splitlines()
            ]
            rows[0]["candidates"][0]["teacher_score"] = 1.0
            data.write_text(
                "".join(
                    json.dumps(row, ensure_ascii=False) + "\n" for row in rows
                ),
                encoding="utf-8",
            )

            with self.assertRaisesRegex(ValueError, "cover every candidate or none"):
                load_cases(data)

            for candidate in rows[0]["candidates"]:
                candidate["teacher_score"] = 1.0
            data.write_text(
                "".join(
                    json.dumps(row, ensure_ascii=False) + "\n" for row in rows
                ),
                encoding="utf-8",
            )
            with self.assertRaisesRegex(ValueError, "cover all cases or none"):
                load_cases(data)

    def test_warm_start_expands_privileged_features_without_changing_scores(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-train-test-") as value:
            root = Path(value)
            cases = load_cases(self.write_dataset(root))
            vocabularies = build_vocabularies(cases)
            shared = {
                "architecture": "gru",
                "char_vocab_size": len(vocabularies.chars),
                "pinyin_vocab_size": len(vocabularies.pinyin),
                "embedding_dim": 16,
                "hidden_dim": 32,
                "layers": 1,
                "dropout": 0.0,
            }
            source_config = ModelConfig(**shared, base_feature_dim=2)
            source_model = Ranker(source_config).eval()
            source_dir = root / "source"
            source_dir.mkdir()
            (source_dir / "config.json").write_text(
                json.dumps(source_config.to_dict()), encoding="utf-8"
            )
            (source_dir / "vocab.json").write_text(
                json.dumps(vocabularies.to_dict(), ensure_ascii=False),
                encoding="utf-8",
            )
            torch.save(source_model.state_dict(), source_dir / "model.pt")
            target_model = Ranker(
                ModelConfig(**shared, base_feature_dim=9)
            ).eval()
            report = warm_start_model(
                target_model, source_dir, vocabularies.to_dict()
            )
            base_batch = Collator(vocabularies, 64, 16, 8, 16, 2)(cases)
            privileged_batch = Collator(vocabularies, 64, 16, 8, 16, 9)(cases)

            with torch.no_grad():
                source_scores = source_model(*tensor_inputs(base_batch))
                target_scores = target_model(*tensor_inputs(privileged_batch))

            self.assertTrue(torch.allclose(source_scores, target_scores, atol=1e-6))
            self.assertEqual(report["source_base_feature_dim"], 2)
            self.assertEqual(report["target_base_feature_dim"], 9)

    def test_benchmark_percentile_and_numpy_inputs(self) -> None:
        self.assertEqual(percentile([1.0, 2.0, 100.0], 0.95), 100.0)
        with tempfile.TemporaryDirectory(prefix="cnime-train-test-") as value:
            root = Path(value)
            data = self.write_dataset(root)
            cases = load_cases(data)
            vocabularies = build_vocabularies(cases)
            (root / "config.json").write_text(
                json.dumps(
                    ModelConfig(
                        architecture="gru",
                        char_vocab_size=len(vocabularies.chars),
                        pinyin_vocab_size=len(vocabularies.pinyin),
                        embedding_dim=16,
                        hidden_dim=32,
                    ).to_dict()
                ),
                encoding="utf-8",
            )
            (root / "vocab.json").write_text(
                json.dumps(vocabularies.to_dict(), ensure_ascii=False), encoding="utf-8"
            )
            prepared = prepare_cases(root, data)
            self.assertEqual(len(prepared), 1)
            self.assertEqual(prepared[0].feeds["candidate_ids"].shape, (1, 2, 2))
            self.assertEqual(len(prepare_cases(root, data, max_cases=1)), 1)
            with self.assertRaisesRegex(ValueError, "max-cases"):
                prepare_cases(root, data, max_cases=-1)

    def test_structured_v2_scores_word_boundaries_and_candidate_list(self) -> None:
        def candidate(stable_id: str, text: str, boundaries: tuple[bool, ...], rank: int):
            return StructuredCandidate(
                stable_id=stable_id,
                text=text,
                normalized_pinyin="qing xi shuo",
                word_boundary_after=boundaries,
                base_score=3.0 - rank,
                generation_rank=rank,
                decoder_rank=rank,
                product_rank=rank,
                consumed_input_bytes=10,
                lexical_covered_syllables=3,
                total_syllables=3,
                term_count=2,
                correction_kind="none",
                correction_cost=0,
                correction_count=0,
            )

        cases = [
            StructuredCase(
                case_id="structured-train",
                split="train",
                source_group="document-a",
                source_class="local-private",
                context="请结合文章上下文判断候选",
                raw_pinyin="qingxishuo",
                target_stable_id="1",
                candidates=(
                    candidate("1", "请细说", (True, False, True), 1),
                    candidate("2", "清晰说", (False, True, True), 2),
                ),
            )
        ]
        vocab = build_structured_vocab(cases)
        filtered = replace(cases[0], candidates=(
            replace(cases[0].candidates[0], generation_rank=2),
            replace(cases[0].candidates[1], generation_rank=4),
        ))
        validate_structured_case(filtered, Path("filtered-case"), 1)
        with self.assertRaises(ValueError):
            validate_structured_case(replace(filtered, candidates=tuple(reversed(filtered.candidates))), Path("filtered-case"), 1)
        config = StructuredModelConfig(
            char_vocab_size=len(vocab.chars),
            pinyin_vocab_size=len(vocab.pinyin),
            embedding_dim=16,
            hidden_dim=32,
            layers=1,
            heads=4,
            dropout=0.0,
        )
        batch = StructuredCollator(vocab, config)(cases)
        model = StructuredRanker(config).eval()
        with torch.no_grad():
            scores = model(*structured_tensor_inputs(batch))
        self.assertEqual(tuple(scores.shape), (1, 2))
        self.assertEqual(
            batch["word_boundary_after"][0, 0].tolist(),
            [True, False, True],
        )
        self.assertTrue(torch.isfinite(scores).all())

    def test_structured_residual_v3_preserves_sequence_and_runtime_contract(self) -> None:
        def candidate(stable_id: str, text: str, rank: int):
            return StructuredCandidate(
                stable_id=stable_id,
                text=text,
                normalized_pinyin="li ba",
                word_boundary_after=(False, True),
                base_score=4.0 - rank,
                generation_rank=rank,
                decoder_rank=rank,
                product_rank=rank,
                consumed_input_bytes=4,
                lexical_covered_syllables=2,
                total_syllables=2,
                term_count=1,
                correction_kind="none",
                correction_cost=0,
                correction_count=0,
            )

        cases = [
            StructuredCase(
                case_id="residual-train",
                split="train",
                source_group="document-v3",
                source_class="local-private",
                context="多长在乡间",
                raw_pinyin="liba",
                target_stable_id="2",
                candidates=(
                    candidate("1", "里吧", 1),
                    candidate("2", "篱笆", 2),
                ),
            )
        ]
        vocab = build_structured_vocab(cases)
        config = StructuredModelConfig(
            char_vocab_size=len(vocab.chars),
            pinyin_vocab_size=len(vocab.pinyin),
            embedding_dim=16,
            hidden_dim=32,
            layers=1,
            heads=4,
            dropout=0.0,
            architecture="transformer-residual-v3",
        )
        batch = StructuredCollator(vocab, config)(cases)
        model = build_structured_ranker(config).eval()
        self.assertIsInstance(model, StructuredResidualRankerV3)
        with torch.no_grad():
            scores = model(*structured_tensor_inputs(batch))
        self.assertEqual(tuple(scores.shape), (1, 2))
        self.assertTrue(torch.isfinite(scores).all())

    def test_structured_config_keeps_installed_v2_files_compatible(self) -> None:
        value = StructuredModelConfig(
            char_vocab_size=3,
            pinyin_vocab_size=3,
        ).to_dict()
        value.pop("selective_gate_threshold")
        config = StructuredModelConfig.from_dict(value)
        self.assertEqual(config.architecture, "transformer")
        self.assertEqual(config.selective_gate_threshold, 0.0)

    def test_structured_preservation_loss_penalizes_overriding_correct_baseline(self) -> None:
        scores = torch.tensor([[0.0, 1.0], [0.0, 1.0]], requires_grad=True)
        targets = torch.tensor([0, 1])
        plain = structured_training_objective(scores, targets, 0.0, 0.25)
        preserved = structured_training_objective(scores, targets, 1.0, 0.25)
        self.assertGreater(float(preserved), float(plain))
        preserved.backward()
        self.assertIsNotNone(scores.grad)

    def test_selective_gate_uses_validation_margin_without_test_labels(self) -> None:
        records = [
            SelectiveRecord(2, 1, 1, 1.2),
            SelectiveRecord(1, 2, 1, 0.2),
            SelectiveRecord(2, 1, 1, 0.8),
            SelectiveRecord(1, 2, 1, 0.1),
        ]
        fitted = fit_selective_gate(records)
        self.assertEqual(fitted["threshold"], 0.8)
        self.assertEqual(fitted["net_correct_change"], 2)
        applied = evaluate_selective_gate(records, float(fitted["threshold"]))
        self.assertEqual(applied["improved"], 2)
        self.assertEqual(applied["harmed"], 0)

    def test_structured_v2_exports_a_verified_int8_onnx_model(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-structured-export-") as value:
            root = Path(value)
            data = root / "structured.jsonl"
            rows = []
            for index, split in enumerate(("train", "validation", "test"), 1):
                rows.append(
                    {
                        "schema": "cnime-structured-rank-case-v2",
                        "case_id": f"case-{index}",
                        "split": split,
                        "source_group": f"document-{index}",
                        "source_class": "local-private",
                        "context": "请结合文章上下文判断候选",
                        "raw_pinyin": "qingxishuo",
                        "target_stable_id": "1",
                        "candidates": [
                            {
                                "stable_id": "1",
                                "text": "请细说",
                                "normalized_pinyin": "qing xi shuo",
                                "word_boundary_after": [True, False, True],
                                "base_score": 3.0,
                                "generation_rank": 1,
                                "decoder_rank": 1,
                                "product_rank": 1,
                                "consumed_input_bytes": 10,
                                "lexical_covered_syllables": 3,
                                "total_syllables": 3,
                                "term_count": 2,
                                "correction_kind": "none",
                                "correction_cost": 0,
                                "correction_count": 0,
                            },
                            {
                                "stable_id": "2",
                                "text": "清晰说",
                                "normalized_pinyin": "qing xi shuo",
                                "word_boundary_after": [False, True, True],
                                "base_score": 2.0,
                                "generation_rank": 2,
                                "decoder_rank": 2,
                                "product_rank": 2,
                                "consumed_input_bytes": 10,
                                "lexical_covered_syllables": 3,
                                "total_syllables": 3,
                                "term_count": 2,
                                "correction_kind": "none",
                                "correction_cost": 0,
                                "correction_count": 0,
                            },
                        ],
                    }
                )
                if split == "test":
                    rows[-1]["candidates"].append(
                        {
                            "stable_id": "3",
                            "text": "轻细说",
                            "normalized_pinyin": "qing xi shuo",
                            "word_boundary_after": [True, False, True],
                            "base_score": 1.0,
                            "generation_rank": 3,
                            "decoder_rank": 3,
                            "product_rank": 3,
                            "consumed_input_bytes": 10,
                            "lexical_covered_syllables": 3,
                            "total_syllables": 3,
                            "term_count": 2,
                            "correction_kind": "none",
                            "correction_cost": 0,
                            "correction_count": 0,
                        }
                    )
            data.write_text(
                "".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows),
                encoding="utf-8",
            )
            cases = load_structured_cases(data)
            vocab = build_structured_vocab(cases)
            for architecture in ("transformer", "transformer-residual-v3"):
                config = StructuredModelConfig(
                    char_vocab_size=len(vocab.chars),
                    pinyin_vocab_size=len(vocab.pinyin),
                    embedding_dim=8,
                    hidden_dim=16,
                    layers=1,
                    heads=4,
                    dropout=0.0,
                    architecture=architecture,
                )
                model_dir = root / architecture
                model_dir.mkdir()
                torch.save(
                    build_structured_ranker(config).state_dict(), model_dir / "model.pt"
                )
                (model_dir / "config.json").write_text(
                    json.dumps(config.to_dict()), encoding="utf-8"
                )
                (model_dir / "vocab.json").write_text(
                    json.dumps(vocab.to_dict(), ensure_ascii=False), encoding="utf-8"
                )
                output = model_dir / "model.int8.onnx"
                with mock.patch(
                    "sys.argv",
                    [
                        "export_structured_v2",
                        "--model-dir",
                        str(model_dir),
                        "--data",
                        str(data),
                        "--out",
                        str(output),
                    ],
                ):
                    export_structured_main()
                report = json.loads(output.with_suffix(".export.json").read_text())
                self.assertEqual(report["quantization"], "dynamic-int8-per-tensor")
                self.assertTrue(report["top1_equal"])
                self.assertTrue(output.exists())


if __name__ == "__main__":
    unittest.main()
