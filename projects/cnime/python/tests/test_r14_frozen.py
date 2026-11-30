from __future__ import annotations

import gzip
import json
import tempfile
import unittest
from pathlib import Path

from cnime_train.r14_frozen import (
    _case_row,
    _jsonl_texts,
    _r12_families,
)


class R14FrozenTests(unittest.TestCase):
    def test_case_row_is_a_product_runtime_frozen_case(self) -> None:
        row = _case_row(
            identity="document:3",
            domain="bank-query",
            family="finance",
            tokens=["公司", "账户", "风险", "管理", "流程"],
            position=2,
        )
        self.assertEqual(
            row["schema"], "cnime-nextword-r14-rust-batch-case-v1"
        )
        self.assertEqual(row["split"], "r14-frozen")
        self.assertEqual(row["context_tokens"], ["公司", "账户"])
        self.assertEqual(
            row["gold"], {"two": "风险管理", "three": "风险管理流程"}
        )

    def test_jsonl_adapter_is_stable_for_plain_and_gzip(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            plain = root / "source.jsonl"
            compressed = root / "source.jsonl.gz"
            payload = (
                json.dumps(
                    {"question": "如何办理", "answer": ["第一步", "第二步"]},
                    ensure_ascii=False,
                )
                + "\n"
            )
            plain.write_text(payload, encoding="utf-8")
            with gzip.open(compressed, "wt", encoding="utf-8") as sink:
                sink.write(payload)
            expected = [
                ("0:question:0", "如何办理"),
                ("0:answer:0", "第一步"),
                ("0:answer:1", "第二步"),
            ]
            self.assertEqual(
                list(
                    _jsonl_texts(
                        plain,
                        ("question", "answer"),
                        compressed=False,
                    )
                ),
                expected,
            )
            self.assertEqual(
                list(
                    _jsonl_texts(
                        compressed,
                        ("question", "answer"),
                        compressed=True,
                    )
                ),
                expected,
            )

    def test_r12_boundary_reads_manifest_not_case_payload(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "seal.manifest.json"
            path.write_text(
                json.dumps(
                    {
                        "schema": "cnime-nextword-r12-total-frozen-seal-v1",
                        "sources": [
                            {"source_family": "family-a"},
                            {"source_family": "family-b"},
                        ],
                    }
                ),
                encoding="utf-8",
            )
            self.assertEqual(
                _r12_families(path), {"family-a", "family-b"}
            )


if __name__ == "__main__":
    unittest.main()
