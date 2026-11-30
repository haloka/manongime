import io
import json
import tarfile
import tempfile
import unittest
from pathlib import Path

from cnime_train.r5_frozen import iter_archive_texts, sha256_file
from cnime_train.r9_frozen import (
    GATE_SCHEMA,
    authorize_frozen_read,
    cross_domain_fingerprint,
    verify_seal,
)


class R9FrozenTest(unittest.TestCase):
    def test_tar_tsv_adapter_reads_locked_text_column(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            archive_path = Path(raw) / "fixture.tar.gz"
            payload = "第一条查询\tlabel-a\n第二条查询\tlabel-b\n".encode()
            with tarfile.open(archive_path, "w:gz") as archive:
                info = tarfile.TarInfo("dataset/dev.txt")
                info.size = len(payload)
                archive.addfile(info, io.BytesIO(payload))
            rows = list(
                iter_archive_texts(
                    archive_path,
                    {
                        "source_id": "fixture",
                        "adapter": "tar-tsv-field",
                        "member": "dataset/dev.txt",
                        "text_column": 0,
                        "delimiter": "\t",
                    },
                )
            )
            self.assertEqual(
                [text for _, text in rows], ["第一条查询", "第二条查询"]
            )

    def test_fingerprint_is_cross_domain(self) -> None:
        left = {
            "domain": "bank-query",
            "context": "怎么",
            "gold": {"one": "办理", "two": "办理业务"},
        }
        right = dict(left, domain="medical-query")
        self.assertEqual(
            cross_domain_fingerprint(left), cross_domain_fingerprint(right)
        )

    def test_unlock_requires_scoped_bank_retrieval(self) -> None:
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
                        "schema": "cnime-nextword-r9-frozen-seal-v1",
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
            gate_path = root / "gate.json"
            gate = {
                "schema": GATE_SCHEMA,
                "frozen_manifest_sha256": sha256_file(manifest),
                "validation_gates_passed": True,
                "teacher_gates_passed": True,
                "resource_gates_passed": True,
                "configuration_locked": True,
                "generation_configuration_locked": True,
                "frozen_used_for_selection": False,
                "source_family_independent": True,
                "bank_specific_retrieval_scoped": False,
                "prior_frozen_opens": 0,
            }
            gate_path.write_text(json.dumps(gate), encoding="utf-8")
            with self.assertRaises(PermissionError):
                authorize_frozen_read(manifest, gate_path)
            gate["bank_specific_retrieval_scoped"] = True
            gate_path.write_text(json.dumps(gate), encoding="utf-8")
            self.assertEqual(
                authorize_frozen_read(manifest, gate_path)["access_state"],
                "sealed",
            )


if __name__ == "__main__":
    unittest.main()
