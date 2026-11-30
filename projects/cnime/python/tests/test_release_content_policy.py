from __future__ import annotations

import hashlib
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from cnime_train.release_content_policy import (
    check_release,
    normalize_fragment,
)


class ReleaseContentPolicyTests(unittest.TestCase):
    def _fixture(
        self,
        root: Path,
        *,
        release_text: str,
        source_text: str,
    ) -> tuple[Path, Path, Path, Path, Path]:
        install = root / "install"
        install.mkdir()
        (install / "note.json").write_text(
            json.dumps({"note": release_text}, ensure_ascii=False),
            encoding="utf-8",
        )

        source_asset = root / "source"
        files = source_asset / "files"
        files.mkdir(parents=True)
        source_file = files / "source.txt"
        source_file.write_text(source_text, encoding="utf-8")
        source_digest = hashlib.sha256(source_file.read_bytes()).hexdigest()
        source_manifest = source_asset / "manifest.json"
        source_manifest.write_text(
            json.dumps(
                {
                    "schema": "cnime-data-asset-v1",
                    "content_id": "fixture-source",
                    "files": [
                        {
                            "path": "files/source.txt",
                            "bytes": source_file.stat().st_size,
                            "sha256": source_digest,
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )

        policy = root / "policy.json"
        policy.write_text(
            json.dumps(
                {
                    "schema": "cnime-restricted-training-output-policy-v1",
                    "restricted_derivatives": {
                        "allowed_artifact_classes": [
                            "quantized-parameters",
                            "aggregate-metrics",
                        ],
                        "conditional_artifact_classes": [
                            "compiled-lexicon",
                            "text-bearing-phrase-index",
                        ],
                    },
                    "attestation_required_globs": [],
                    "source_excerpt": {
                        "minimum_normalized_characters": 8,
                        "minimum_cjk_characters": 6
                    },
                }
            ),
            encoding="utf-8",
        )
        attestation = root / "attestation.json"
        attestation.write_text(
            json.dumps(
                {
                    "schema": "cnime-release-content-attestation-v1",
                    "policy_sha256": hashlib.sha256(
                        policy.read_bytes()
                    ).hexdigest(),
                    "artifacts": [],
                }
            ),
            encoding="utf-8",
        )
        entities = root / "entities.tsv"
        entities.write_text(
            "sha256\tnormalized_length\tkind\treview_status\n",
            encoding="utf-8",
        )
        return install, source_manifest, policy, attestation, entities

    def test_normalization_removes_layout_without_emitting_source_text(self) -> None:
        self.assertEqual(normalize_fragment(" 训练，吗？ A-1 "), "训练吗a1")

    def test_exact_source_excerpt_blocks_and_report_contains_hashes_only(self) -> None:
        restricted = "这是不可进入最终程序的连续正文片段"
        with tempfile.TemporaryDirectory() as temporary:
            paths = self._fixture(
                Path(temporary),
                release_text=restricted,
                source_text=f"章节开头：{restricted}。章节结尾",
            )
            report = check_release(
                install_root=paths[0],
                restricted_source_manifest=paths[1],
                policy_path=paths[2],
                attestation_path=paths[3],
                entity_hash_path=paths[4],
            )
            self.assertEqual(report["status"], "blocked")
            self.assertTrue(report["excerpt_matches"])
            self.assertNotIn(
                restricted,
                json.dumps(report, ensure_ascii=False),
            )
            self.assertFalse(report["source_text_written_to_evidence"])

    def test_unrelated_release_text_passes(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            paths = self._fixture(
                Path(temporary),
                release_text="候选框皮肤资源清单",
                source_text="另一个完全不同的受限训练材料段落",
            )
            report = check_release(
                install_root=paths[0],
                restricted_source_manifest=paths[1],
                policy_path=paths[2],
                attestation_path=paths[3],
                entity_hash_path=paths[4],
            )
            self.assertEqual(report["status"], "passed")

    def test_restricted_quantized_parameters_require_known_magic(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            paths = self._fixture(
                root,
                release_text="普通配置",
                source_text="受限材料",
            )
            model = paths[0] / "composition-ranker.ftrl"
            model.write_bytes(b"CNIMEFTR" + b"\0" * 32)
            policy_value = json.loads(paths[2].read_text())
            policy_value["attestation_required_globs"] = ["*.ftrl"]
            paths[2].write_text(json.dumps(policy_value), encoding="utf-8")
            attestation_value = {
                "schema": "cnime-release-content-attestation-v1",
                "policy_sha256": hashlib.sha256(
                    paths[2].read_bytes()
                ).hexdigest(),
                "artifacts": [
                    {
                        "path": "composition-ranker.ftrl",
                        "sha256": hashlib.sha256(model.read_bytes()).hexdigest(),
                        "artifact_class": "quantized-parameters",
                        "restricted_source_lineage": True,
                        "expected_magic": "CNIMEFTR",
                    }
                ],
            }
            paths[3].write_text(
                json.dumps(attestation_value),
                encoding="utf-8",
            )
            report = check_release(
                install_root=paths[0],
                restricted_source_manifest=paths[1],
                policy_path=paths[2],
                attestation_path=paths[3],
                entity_hash_path=paths[4],
            )
            self.assertEqual(report["status"], "passed")
            self.assertEqual(
                report["release"]["restricted_quantized_artifacts"],
                1,
            )
            self.assertEqual(
                report["release"]["restricted_text_bearing_artifacts"],
                0,
            )

    def test_processed_restricted_lexicon_is_allowed_with_filter_attestation(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            paths = self._fixture(
                root,
                release_text="普通配置",
                source_text="受限材料",
            )
            lexicon = paths[0] / "system.lexicon"
            lexicon.write_bytes(b"CNIMELX2" + b"\0" * 32)
            policy_value = json.loads(paths[2].read_text())
            policy_value["restricted_derivatives"]["allowed_artifact_classes"].append(
                "compiled-lexicon"
            )
            policy_value["restricted_derivatives"][
                "allowed_text_bearing_artifact_classes"
            ] = ["compiled-lexicon"]
            policy_value["restricted_derivatives"][
                "conditional_artifact_classes"
            ].remove("compiled-lexicon")
            policy_value["attestation_required_globs"] = ["system.lexicon"]
            paths[2].write_text(json.dumps(policy_value), encoding="utf-8")
            attestation_value = {
                "schema": "cnime-release-content-attestation-v1",
                "policy_sha256": hashlib.sha256(paths[2].read_bytes()).hexdigest(),
                "artifacts": [
                    {
                        "path": "system.lexicon",
                        "sha256": hashlib.sha256(lexicon.read_bytes()).hexdigest(),
                        "artifact_class": "compiled-lexicon",
                        "restricted_source_lineage": True,
                        "expected_magic": ["CNIMELX2", "CNIMELX3"],
                        "processed_derivative": True,
                        "content_filter_applied": True,
                        "entity_filter_applied": True,
                    }
                ],
            }
            paths[3].write_text(json.dumps(attestation_value), encoding="utf-8")
            with patch(
                "cnime_train.release_content_policy.iter_compiled_lexicon_terms",
                side_effect=lambda _: iter(()),
            ):
                report = check_release(
                    install_root=paths[0],
                    restricted_source_manifest=paths[1],
                    policy_path=paths[2],
                    attestation_path=paths[3],
                    entity_hash_path=paths[4],
                )
            self.assertEqual(report["status"], "passed")
            self.assertEqual(
                report["release"]["restricted_text_bearing_artifacts"],
                1,
            )

            attestation_value["artifacts"][0]["content_filter_applied"] = False
            paths[3].write_text(json.dumps(attestation_value), encoding="utf-8")
            with patch(
                "cnime_train.release_content_policy.iter_compiled_lexicon_terms",
                side_effect=lambda _: iter(()),
            ):
                report = check_release(
                    install_root=paths[0],
                    restricted_source_manifest=paths[1],
                    policy_path=paths[2],
                    attestation_path=paths[3],
                    entity_hash_path=paths[4],
                )
            self.assertEqual(report["status"], "blocked")

    def test_rebuilt_lexicon_uses_exact_source_manifest_identity(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            paths = self._fixture(
                root,
                release_text="普通配置",
                source_text="受限材料",
            )
            lexicon = paths[0] / "system.lexicon"
            lexicon.write_bytes(b"CNIMELX2" + b"\0" * 32)
            policy_value = json.loads(paths[2].read_text())
            policy_value["restricted_derivatives"]["allowed_artifact_classes"].append(
                "compiled-lexicon"
            )
            policy_value["restricted_derivatives"][
                "allowed_text_bearing_artifact_classes"
            ] = ["compiled-lexicon"]
            policy_value["restricted_derivatives"][
                "conditional_artifact_classes"
            ].remove("compiled-lexicon")
            policy_value["attestation_required_globs"] = ["system.lexicon"]
            paths[2].write_text(json.dumps(policy_value), encoding="utf-8")
            attestation_value = {
                "schema": "cnime-release-content-attestation-v1",
                "policy_sha256": hashlib.sha256(paths[2].read_bytes()).hexdigest(),
                "artifacts": [
                    {
                        "path": "system.lexicon",
                        "sha256": "0" * 64,
                        "artifact_class": "compiled-lexicon",
                        "restricted_source_lineage": True,
                        "expected_magic": "CNIMELX2",
                        "processed_derivative": True,
                        "content_filter_applied": True,
                        "entity_filter_applied": True,
                    }
                ],
            }
            paths[3].write_text(json.dumps(attestation_value), encoding="utf-8")
            source_identity = {
                "schema": "cnime-lex-xl-source-v1",
                "policy": {"raw_source_excerpt_embedded": False},
                "output": {
                    "file": "system.lexicon",
                    "bytes": lexicon.stat().st_size,
                    "sha256": hashlib.sha256(lexicon.read_bytes()).hexdigest(),
                },
            }
            identity_path = paths[0] / "lexicon-source-manifest.json"
            identity_path.write_text(json.dumps(source_identity), encoding="utf-8")
            with patch(
                "cnime_train.release_content_policy.iter_compiled_lexicon_terms",
                side_effect=lambda _: iter(()),
            ):
                report = check_release(
                    install_root=paths[0],
                    restricted_source_manifest=paths[1],
                    policy_path=paths[2],
                    attestation_path=paths[3],
                    entity_hash_path=paths[4],
                )
            self.assertEqual(report["status"], "passed")
            self.assertEqual(len(report["lineage_identity_bindings"]), 1)
            self.assertEqual(
                report["lineage_identity_bindings"][0]["artifact_sha256"],
                source_identity["output"]["sha256"],
            )

            source_identity["output"]["bytes"] += 1
            identity_path.write_text(json.dumps(source_identity), encoding="utf-8")
            with patch(
                "cnime_train.release_content_policy.iter_compiled_lexicon_terms",
                side_effect=lambda _: iter(()),
            ):
                report = check_release(
                    install_root=paths[0],
                    restricted_source_manifest=paths[1],
                    policy_path=paths[2],
                    attestation_path=paths[3],
                    entity_hash_path=paths[4],
                )
            self.assertEqual(report["status"], "blocked")
            self.assertTrue(
                any(
                    "lineage identity is invalid" in error
                    for error in report["errors"]
                )
            )

    def test_entity_hash_blocks_without_putting_surface_in_report(self) -> None:
        restricted_entity = "虚构甲人物"
        with tempfile.TemporaryDirectory() as temporary:
            paths = self._fixture(
                Path(temporary),
                release_text=f"候选包含{restricted_entity}",
                source_text="受限材料但不含该词面",
            )
            normalized = normalize_fragment(restricted_entity)
            digest = hashlib.sha256(normalized.encode("utf-8")).hexdigest()
            paths[4].write_text(
                "sha256\tnormalized_length\tkind\treview_status\n"
                f"{digest}\t{len(normalized)}\tcharacter\tapproved\n",
                encoding="utf-8",
            )
            report = check_release(
                install_root=paths[0],
                restricted_source_manifest=paths[1],
                policy_path=paths[2],
                attestation_path=paths[3],
                entity_hash_path=paths[4],
            )
            rendered = json.dumps(report, ensure_ascii=False)
            self.assertEqual(report["status"], "blocked")
            self.assertTrue(report["entity_matches"])
            self.assertNotIn(restricted_entity, rendered)


if __name__ == "__main__":
    unittest.main()
