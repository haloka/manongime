import json
import tempfile
import unittest
from pathlib import Path
from zipfile import ZipFile

from cnime_train.r5_frozen import (
    GATE_SCHEMA,
    authorize_frozen_read,
    sample_source_cases,
    sha256_file,
    verify_seal,
)


class R5FrozenTest(unittest.TestCase):
    def test_jsonl_source_sampling_is_deterministic(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            archive = root / "source.zip"
            with ZipFile(archive, "w") as sink:
                sink.writestr(
                    "train.json",
                    "\n".join(
                        json.dumps(
                            {"sentence": f"今天我们继续完成第{index}项训练任务"},
                            ensure_ascii=False,
                        )
                        for index in range(20)
                    ),
                )
            source = {
                "source_id": "fixture",
                "domain": "public-current",
                "adapter": "jsonl-fields",
                "fields": ["sentence"],
            }
            first = sample_source_cases(
                archive,
                source,
                seed="fixed",
                maximum_cases=5,
                minimum_context_tokens=1,
            )
            second = sample_source_cases(
                archive,
                source,
                seed="fixed",
                maximum_cases=5,
                minimum_context_tokens=1,
            )
            self.assertEqual(first, second)
            self.assertEqual(len(first), 5)
            self.assertTrue(all(row["split"] == "r5-frozen" for row in first))

    def test_unlock_requires_both_gates_and_locked_configuration(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            cases = root / "cases.sealed.jsonl"
            cases.write_text("{}\n", encoding="utf-8")
            source_lock = root / "source-lock.json"
            source_lock.write_text("{}\n", encoding="utf-8")
            manifest = root / "seal.manifest.json"
            manifest.write_text(
                json.dumps(
                    {
                        "schema": "cnime-nextword-r5-frozen-seal-v1",
                        "access_state": "sealed",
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
            gate.write_text(
                json.dumps(
                    {
                        "schema": GATE_SCHEMA,
                        "frozen_manifest_sha256": sha256_file(manifest),
                        "validation_gates_passed": True,
                        "resource_gates_passed": False,
                        "configuration_locked": True,
                        "frozen_used_for_selection": False,
                        "prior_frozen_opens": 0,
                    }
                ),
                encoding="utf-8",
            )
            with self.assertRaises(PermissionError):
                authorize_frozen_read(manifest, gate)
            value = json.loads(gate.read_text(encoding="utf-8"))
            value["resource_gates_passed"] = True
            gate.write_text(json.dumps(value), encoding="utf-8")
            self.assertEqual(
                authorize_frozen_read(manifest, gate)["access_state"],
                "sealed",
            )


if __name__ == "__main__":
    unittest.main()
