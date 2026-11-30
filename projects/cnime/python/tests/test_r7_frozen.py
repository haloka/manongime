import json
import tempfile
import unittest
from pathlib import Path

import pyarrow as pa
import pyarrow.parquet as pq

from cnime_train.r5_frozen import sample_source_cases, sha256_file
from cnime_train.r7_frozen import (
    GATE_SCHEMA,
    authorize_frozen_read,
    verify_seal,
)


class R7FrozenTest(unittest.TestCase):
    def test_parquet_source_sampling_is_deterministic(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            path = Path(raw) / "source.parquet"
            pq.write_table(
                pa.table(
                    {
                        "sentence1": [
                            "今天天气很好我们继续训练模型",
                            "这个输入法应该准确预测后面的短语",
                        ],
                        "sentence2": [
                            "浏览器地址栏需要稳定显示候选窗口",
                            "新的冻结集合不能参与模型选择",
                        ],
                    }
                ),
                path,
            )
            source = {
                "source_id": "fixture",
                "domain": "public-query",
                "adapter": "parquet-fields",
                "fields": ["sentence1", "sentence2"],
            }
            first = sample_source_cases(
                path,
                source,
                seed="r7-test",
                maximum_cases=8,
                minimum_context_tokens=1,
            )
            second = sample_source_cases(
                path,
                source,
                seed="r7-test",
                maximum_cases=8,
                minimum_context_tokens=1,
            )
            self.assertEqual(first, second)
            self.assertEqual(len(first), 8)
            self.assertTrue(
                all(row["domain"] == "public-query" for row in first)
            )

    def test_unlock_requires_independent_source_gate(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            cases = root / "cases.jsonl"
            cases.write_text("{}\n", encoding="utf-8")
            source_lock = root / "source.lock.json"
            source_lock.write_text("{}\n", encoding="utf-8")
            manifest = root / "manifest.json"
            manifest.write_text(
                json.dumps(
                    {
                        "schema": "cnime-nextword-r7-frozen-seal-v1",
                        "access_state": "sealed",
                        "different_source_family": True,
                        "source_lock": {
                            "path": str(source_lock),
                            "sha256": sha256_file(source_lock),
                        },
                        "cases": {
                            "path": str(cases),
                            "sha256": sha256_file(cases),
                        },
                    }
                ),
                encoding="utf-8",
            )
            verify_seal(manifest)
            gate = root / "gate.json"
            value = {
                "schema": GATE_SCHEMA,
                "frozen_manifest_sha256": sha256_file(manifest),
                "validation_gates_passed": True,
                "resource_gates_passed": True,
                "configuration_locked": True,
                "generation_configuration_locked": True,
                "frozen_used_for_selection": False,
                "source_family_independent": False,
                "prior_frozen_opens": 0,
            }
            gate.write_text(json.dumps(value), encoding="utf-8")
            with self.assertRaises(PermissionError):
                authorize_frozen_read(manifest, gate)
            value["source_family_independent"] = True
            gate.write_text(json.dumps(value), encoding="utf-8")
            self.assertEqual(
                authorize_frozen_read(manifest, gate)["access_state"],
                "sealed",
            )


if __name__ == "__main__":
    unittest.main()
