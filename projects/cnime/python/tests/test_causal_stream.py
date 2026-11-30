from __future__ import annotations

import json
import struct
import tempfile
import unittest
from pathlib import Path

from cnime_train.causal_stream import (
    BOS_ID,
    DISTILLATION_MAGIC,
    EOS_ID,
    CausalCorpus,
    DistillationCorpus,
    build_causal_index,
)


class CausalStreamTests(unittest.TestCase):
    def write_fixture(self, root: Path) -> tuple[Path, Path]:
        encoded = root / "train.tokens.bin"
        sentences = [
            [BOS_ID, 3, 4, 5, EOS_ID],
            [BOS_ID, 3, 0, EOS_ID],
            [BOS_ID, 6, EOS_ID],
        ]
        with encoded.open("wb") as sink:
            sink.write(b"CNIMETK1")
            sink.write(struct.pack("<I", 1))
            for sentence in sentences:
                sink.write(struct.pack("<I", len(sentence)))
                sink.write(struct.pack(f"<{len(sentence)}I", *sentence))
        stage = root / "stage.json"
        stage.write_text(
            json.dumps(
                {
                    "splits": {
                        "train": {
                            "sentences": 3,
                            "sources": [
                                {"domain": "conversation", "lines": 2},
                                {"domain": "office", "lines": 1},
                            ],
                        }
                    }
                }
            ),
            encoding="utf-8",
        )
        return encoded, stage

    def test_index_audits_boundaries_oov_and_domains(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-causal-") as value:
            encoded, stage = self.write_fixture(Path(value))
            index = build_causal_index(
                encoded, stage, block_sentences=1
            )

        self.assertFalse(index["heldout_used_for_training"])
        self.assertEqual(index["block_count"], 3)
        self.assertEqual(index["counts"]["sentences"], 3)
        self.assertEqual(index["counts"]["training_positions"], 6)
        self.assertEqual(
            index["counts"]["eligible"], {"one": 6, "two": 3, "three": 1}
        )
        self.assertEqual(
            index["counts"]["oov_targets"], {"one": 1, "two": 1, "three": 0}
        )
        self.assertEqual(index["domains"]["conversation"]["sentences"], 2)
        self.assertEqual(index["domains"]["office"]["sentences"], 1)

    def test_stream_visits_every_position_and_keeps_sequence_targets(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-causal-") as value:
            root = Path(value)
            encoded, stage = self.write_fixture(root)
            index = build_causal_index(encoded, stage, block_sentences=2)
            index_path = root / "causal-index.json"
            index_path.write_text(json.dumps(index), encoding="utf-8")
            corpus = CausalCorpus(index_path)
            examples = list(
                corpus.iter_examples(epoch=1, seed=7, max_context=2)
            )

        self.assertEqual(len(examples), 6)
        by_position = {
            (example.sentence_index, example.position): example
            for example in examples
        }
        self.assertEqual(by_position[(0, 0)].context, (BOS_ID,))
        self.assertEqual(by_position[(0, 0)].targets, (3, 4, 5))
        self.assertEqual(by_position[(0, 2)].context, (3, 4))
        self.assertEqual(by_position[(0, 2)].targets, (5,))

    def test_rejects_non_train_index(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-causal-") as value:
            encoded, stage = self.write_fixture(Path(value))
            with self.assertRaisesRegex(ValueError, "only be built from train"):
                build_causal_index(encoded, stage, split="validation")

    def test_distillation_sidecar_uses_causal_block_offsets(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cnime-causal-") as value:
            root = Path(value)
            encoded, stage = self.write_fixture(root)
            index = build_causal_index(encoded, stage, block_sentences=1)
            index_path = root / "causal-index.json"
            index_path.write_text(json.dumps(index), encoding="utf-8")
            causal = CausalCorpus(index_path)
            sidecar = root / "train.distill.bin"
            top_k = 2
            record_bytes = 4 + top_k * 6
            sentence_lengths = [3, 2, 1]
            with sidecar.open("wb") as sink:
                sink.write(DISTILLATION_MAGIC)
                sink.write(
                    struct.pack(
                        "<IIIIQQ",
                        1,
                        top_k,
                        5,
                        record_bytes,
                        3,
                        sum(sentence_lengths),
                    )
                )
                for length in sentence_lengths:
                    sink.write(struct.pack("<I", length))
                    for _ in range(length):
                        sink.write(struct.pack("<HH", 2, 0))
                        sink.write(struct.pack("<IH", 3, 40000))
                        sink.write(struct.pack("<IH", 4, 25535))
            distillation = DistillationCorpus(sidecar, causal)
            block = causal.index["blocks"][1]
            sentences = list(distillation.iter_block_sentences(block))
            ids, probabilities = sentences[0].record(0)

        self.assertEqual(distillation.top_k, 2)
        self.assertEqual(sentences[0].sentence_index, 1)
        self.assertEqual(ids, (3, 4))
        self.assertAlmostEqual(sum(probabilities), 1.0)


if __name__ == "__main__":
    unittest.main()
