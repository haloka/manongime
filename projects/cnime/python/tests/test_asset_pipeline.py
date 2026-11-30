from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from cnime_train.asset_pipeline import (
    import_asset,
    initialize_layout,
    promote_asset,
    verify_asset,
)


class AssetPipelineTests(unittest.TestCase):
    def test_import_is_content_addressed_and_idempotent(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "data"
            source = Path(temporary) / "source.txt"
            source.write_text("训练材料\n", encoding="utf-8")
            initialize_layout(root)
            first = import_asset(
                root,
                kind="source",
                asset_id="example-corpus",
                version="v1",
                inputs=[source],
                metadata={"release_eligible": False},
            )
            manifest = (
                root
                / "sources"
                / "example-corpus"
                / str(first["content_id"])
                / "manifest.json"
            )
            second = import_asset(
                root,
                kind="source",
                asset_id="example-corpus",
                version="v1",
                inputs=[source],
                metadata={"release_eligible": False},
            )
            self.assertEqual(first["content_id"], second["content_id"])
            self.assertEqual(
                verify_asset(manifest)["content_id"], first["content_id"]
            )

    def test_release_channel_rejects_research_only_asset(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "data"
            source = Path(temporary) / "model.bin"
            source.write_bytes(b"model")
            asset = import_asset(
                root,
                kind="model",
                asset_id="ranker",
                version="v1",
                inputs=[source],
                metadata={"release_eligible": False},
            )
            manifest = (
                root
                / "models"
                / "ranker"
                / str(asset["content_id"])
                / "manifest.json"
            )
            with self.assertRaises(PermissionError):
                promote_asset(
                    root,
                    channel="current",
                    manifest_path=manifest,
                )
            pointer = promote_asset(
                root,
                channel="local-research",
                manifest_path=manifest,
                allow_research_only=True,
            )
            self.assertFalse(pointer["release_eligible"])

    def test_import_tree_preserves_relative_paths(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            source = Path(temporary) / "source"
            (source / "nested").mkdir(parents=True)
            (source / "root.txt").write_text("root", encoding="utf-8")
            (source / "nested" / "child.txt").write_text(
                "child", encoding="utf-8"
            )
            root = Path(temporary) / "registry"
            inputs = sorted(
                path for path in source.rglob("*") if path.is_file()
            )
            manifest = import_asset(
                root,
                kind="model",
                asset_id="tree",
                version="v1",
                inputs=inputs,
                input_root=source,
            )
            asset = (
                root
                / "models"
                / "tree"
                / str(manifest["content_id"])
            )
            self.assertEqual(
                (asset / "files" / "root.txt").read_text(encoding="utf-8"),
                "root",
            )
            self.assertEqual(
                (
                    asset / "files" / "nested" / "child.txt"
                ).read_text(encoding="utf-8"),
                "child",
            )
            verify_asset(asset / "manifest.json")


if __name__ == "__main__":
    unittest.main()
