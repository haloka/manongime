import json
import tempfile
import unittest
from pathlib import Path

from cnime_train.r5_frozen import sha256_file
from cnime_train.r8_frozen import (
    GATE_SCHEMA,
    authorize_frozen_read,
    verify_seal,
)


class R8FrozenTest(unittest.TestCase):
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
                        "schema": "cnime-nextword-r8-frozen-seal-v1",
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
