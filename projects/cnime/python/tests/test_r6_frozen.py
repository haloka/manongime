import json
import tempfile
import unittest
from pathlib import Path

from cnime_train.r5_frozen import sha256_file
from cnime_train.r6_frozen import (
    GATE_SCHEMA,
    authorize_frozen_read,
    load_r5_exclusions,
    semantic_fingerprint,
    verify_seal,
)


class R6FrozenTest(unittest.TestCase):
    def test_r5_exclusion_is_hash_locked_and_semantic(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            source_lock = root / "r5.lock.json"
            source_lock.write_text("{}\n", encoding="utf-8")
            row = {
                "split": "r5-frozen",
                "domain": "conversation",
                "context": "今天 我们",
                "gold": {"one": "继续", "two": "继续训练", "three": None},
            }
            cases = root / "r5.jsonl"
            cases.write_text(
                json.dumps(row, ensure_ascii=False) + "\n",
                encoding="utf-8",
            )
            manifest = root / "r5.manifest.json"
            manifest.write_text(
                json.dumps(
                    {
                        "schema": "cnime-nextword-r5-frozen-seal-v1",
                        "source_lock": {"path": str(source_lock)},
                        "cases": {
                            "path": str(cases),
                            "sha256": sha256_file(cases),
                            "count": 1,
                        },
                    }
                ),
                encoding="utf-8",
            )
            lock = {
                "r5_exclusion": {
                    "seal_manifest_sha256": sha256_file(manifest),
                    "cases_sha256": sha256_file(cases),
                    "source_lock_sha256": sha256_file(source_lock),
                }
            }
            blocked = load_r5_exclusions(lock, manifest)
            self.assertEqual(blocked, {semantic_fingerprint(row)})

    def test_aligned_unlock_requires_generation_lock(self) -> None:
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
                        "schema": "cnime-nextword-r6-frozen-seal-v1",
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
            value = {
                "schema": GATE_SCHEMA,
                "frozen_manifest_sha256": sha256_file(manifest),
                "validation_gates_passed": True,
                "resource_gates_passed": True,
                "configuration_locked": True,
                "generation_configuration_locked": False,
                "frozen_used_for_selection": False,
                "prior_frozen_opens": 0,
            }
            gate.write_text(json.dumps(value), encoding="utf-8")
            with self.assertRaises(PermissionError):
                authorize_frozen_read(manifest, gate)
            value["generation_configuration_locked"] = True
            gate.write_text(json.dumps(value), encoding="utf-8")
            self.assertEqual(
                authorize_frozen_read(manifest, gate)["access_state"],
                "sealed",
            )


if __name__ == "__main__":
    unittest.main()
