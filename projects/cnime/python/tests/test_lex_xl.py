from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from cnime_train.lex_xl import build_layers


class LexXlLayerTests(unittest.TestCase):
    def create_source(self, root: Path, *, unknown: bool = False) -> Path:
        dictionaries = root / "cn_dicts"
        dictionaries.mkdir(parents=True)
        main = root / "rime_ice.dict.yaml"
        main.write_text(
            "---\nimport_tables:\n"
            "  - cn_dicts/8105\n"
            "  - cn_dicts/base\n"
            "  - cn_dicts/ext\n"
            "  - cn_dicts/others\n"
            "  - cn_dicts/tencent\n"
            "...\n本地\tben di\t7\n",
            encoding="utf-8",
        )
        (dictionaries / "8105.dict.yaml").write_text(
            "---\n...\n庆\tqing\t100\n庆\tqiang\t1\n改\tgai\t100\n造\tzao\t100\n",
            encoding="utf-8",
        )
        (dictionaries / "base.dict.yaml").write_text(
            "---\n...\n请\tqing\t200\n请改\tqing gai\t9\n",
            encoding="utf-8",
        )
        (dictionaries / "ext.dict.yaml").write_text(
            "---\n...\n改造\tgai zao\t50\n",
            encoding="utf-8",
        )
        (dictionaries / "others.dict.yaml").write_text(
            "---\n...\n庆改造\n",
            encoding="utf-8",
        )
        tail_term = "未知" if unknown else "庆改造"
        (dictionaries / "tencent.dict.yaml").write_text(
            f"---\n...\n{tail_term}\t100\n",
            encoding="utf-8",
        )
        return main

    def test_builds_deterministic_layers_and_recovers_tail(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = self.create_source(root / "source")
            overlay = root / "product.tsv"
            overlay.write_text(
                "term\tpinyin\tweight\n请改造\tqing gai zao\t1000\n",
                encoding="utf-8",
            )
            external = root / "external.tsv"
            external.write_text(
                "term\tpinyin\tweight\n训练模型\txun lian mo xing\t700\n",
                encoding="utf-8",
            )
            first = root / "first"
            second = root / "second"
            manifest = build_layers(
                source,
                first,
                domain_overlays=[overlay],
                external_overlays=[external],
                tail_weight_scale=0.85,
            )
            second_manifest = build_layers(
                source,
                second,
                domain_overlays=[overlay],
                external_overlays=[external],
                tail_weight_scale=0.85,
            )

            self.assertIn("庆改造\tqing gai zao\t85\n", (first / "tail.tsv").read_text(encoding="utf-8"))
            self.assertIn("庆改造\tqing gai zao\t100\n", (first / "general.tsv").read_text(encoding="utf-8"))
            self.assertIn("请改造\tqing gai zao\t1000\n", (first / "domain.tsv").read_text(encoding="utf-8"))
            self.assertIn("训练模型\txun lian mo xing\t700\n", (first / "external.tsv").read_text(encoding="utf-8"))
            self.assertEqual(manifest["totals"]["recovered_rows"], 2)
            self.assertEqual(manifest["single_character_readings"]["ambiguous_characters"], 1)
            self.assertEqual(manifest, second_manifest)
            for name in (
                "core.tsv",
                "general.tsv",
                "tail.tsv",
                "external.tsv",
                "domain.tsv",
            ):
                self.assertEqual((first / name).read_bytes(), (second / name).read_bytes())

    def test_unknown_character_is_fail_closed_and_leaves_no_output(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = self.create_source(root / "source", unknown=True)
            output = root / "result"
            with self.assertRaisesRegex(ValueError, "cannot derive pinyin"):
                build_layers(source, output)
            self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
