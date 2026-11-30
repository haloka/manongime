from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from cnime_train.compact_phrase_index import (
    CompactPhraseIndex,
    export_compact_phrase_index,
    key_hash,
    pack_candidate,
    unpack_candidate,
)
from cnime_train.compact_span_pools import build_compact_span_pools


class CompactPhraseIndexTests(unittest.TestCase):
    def test_candidate_word_round_trip(self) -> None:
        packed = pack_candidate((1 << 24) - 1, 3, 63)
        self.assertEqual(
            unpack_candidate(packed),
            ((1 << 24) - 1, 3, 63),
        )

    def test_key_hash_is_section_and_boundary_sensitive(self) -> None:
        self.assertNotEqual(key_hash(1, ["ab"]), key_hash(2, ["ab"]))
        self.assertNotEqual(key_hash(1, ["a", "b"]), key_hash(1, ["ab"]))

    def test_export_and_mmap_query_preserve_order_span_and_score(self) -> None:
        index = {
            "schema": "cnime-phrase-index-v5",
            "word": {
                1: {
                    ("训练",): [
                        ("模型", 9, 1),
                        ("训练吗", 3, 2),
                    ]
                },
                2: {},
                3: {},
                4: {},
            },
            "char": {4: {}, 8: {}, 16: {}},
            "domain": {"general": [("你好", 2, 1)]},
            "global": [("的", 10, 1)],
            "chain": {2: {}, 3: {}},
            "bridge": {2: {}, 3: {}},
            "multi_direct": {
                "训练": [
                    ("训练吗", 8, 2),
                    ("训练模型", 7, 2),
                    ("训练模型吗", 6, 3),
                ]
            },
            "multi_context": {
                2: {
                    ("开始", "训练"): [
                        ("训练吗", 5, 2),
                        ("训练模型吗", 4, 3),
                    ]
                }
            },
            "domain_direct": {
                ("bank-query", "训练"): [
                    ("训练方法", 6, 2),
                    ("训练模型吗", 4, 3),
                ]
            },
            "domain_context2": {
                ("bank-query", "开始", "训练"): [
                    ("训练方法", 5, 2),
                    ("训练模型吗", 3, 3),
                ]
            },
        }
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "source.bin"
            source.write_bytes(b"fixture")
            output = root / "compact.bin"
            fixture = root / "fixture.jsonl"
            manifest = root / "manifest.json"
            report = export_compact_phrase_index(
                index,
                source_index_path=source,
                output_path=output,
                fixture_path=fixture,
                manifest_path=manifest,
                direct_limit=1,
                context_limit=1,
                fixture_queries=32,
                milestone="fixture-r7",
            )
            self.assertTrue(report["size_gate_passed"])
            self.assertEqual(report["milestone"], "fixture-r7")
            self.assertGreater(report["bucket_count"], 0)
            self.assertTrue(json.loads(manifest.read_text())["mmap_layout"])
            with CompactPhraseIndex(output) as compact:
                word = compact.query(1, ["训练"])
                direct_two = compact.query(14, ["训练"])
                direct_three = compact.query(15, ["训练"])
                context_two = compact.query(16, ["开始", "训练"])
                domain_direct_two = compact.query(
                    30, ["bank-query", "训练"]
                )
                domain_context_two = compact.query(
                    32, ["bank-query", "开始", "训练"]
                )
                pools = build_compact_span_pools(
                    compact,
                    {
                        "domain": "bank-query",
                        "context_tokens": ["开始", "训练"],
                    },
                )
                pooled_two = [value.term for value in pools.two]
                pooled_three = [value.term for value in pools.three]

            self.assertEqual(
                [(value.term, value.span) for value in word],
                [("模型", 1), ("训练吗", 2)],
            )
            self.assertEqual(
                [value.term for value in direct_two],
                ["训练吗"],
            )
            self.assertEqual(
                [value.term for value in direct_three],
                ["训练模型吗"],
            )
            self.assertEqual(
                [value.term for value in context_two],
                ["训练吗"],
            )
            self.assertEqual(
                [value.term for value in domain_direct_two],
                ["训练方法"],
            )
            self.assertEqual(
                [value.term for value in domain_context_two],
                ["训练方法"],
            )
            self.assertIn("训练方法", pooled_two)
            self.assertIn("训练模型吗", pooled_three)
            self.assertEqual(word[0].score_q, 63)


if __name__ == "__main__":
    unittest.main()
