from __future__ import annotations

import csv
import collections
import struct
import tempfile
import unittest
from pathlib import Path

from cnime_train.external_lexicon import (
    EXTERNAL_RUNTIME_WEIGHT_CAP,
    SCEL_PINYIN_OFFSET,
    SCEL_TERMS_OFFSET,
    WANXIANG_SOURCES,
    build_external_overlay,
    load_base_syllable_inventory,
    rime_rows,
    scel_rows,
    sha256_file,
    strip_tones,
)


def create_scel(path: Path, rows: list[tuple[str, list[str], int]]) -> None:
    syllables = sorted({syllable for _, reading, _ in rows for syllable in reading})
    indexes = {syllable: index for index, syllable in enumerate(syllables)}
    payload = bytearray(SCEL_PINYIN_OFFSET)
    payload[:12] = b"\x40\x15\x00\x00\x44\x43\x53\x01\x01\x00\x00\x00"
    struct.pack_into("<I", payload, 0x120, len(rows))
    payload += struct.pack("<I", len(syllables))
    for syllable, index in indexes.items():
        encoded = syllable.encode("utf-16le")
        payload += struct.pack("<HH", index, len(encoded)) + encoded
    payload += bytes(SCEL_TERMS_OFFSET - len(payload))
    for term, reading, score in rows:
        encoded_term = term.encode("utf-16le")
        ids = [indexes[syllable] for syllable in reading]
        extension = struct.pack("<H", score) + bytes(8)
        payload += struct.pack("<HH", 1, len(ids) * 2)
        payload += struct.pack("<" + "H" * len(ids), *ids)
        payload += struct.pack("<H", len(encoded_term)) + encoded_term
        payload += struct.pack("<H", len(extension)) + extension
    path.write_bytes(payload)


class ExternalLexiconTests(unittest.TestCase):
    def test_strips_tones_and_preserves_umlaut_as_v(self) -> None:
        self.assertEqual(strip_tones("nǚ lǜ shéi"), "nv lv shei")

    def test_reads_bounded_scel_rows(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "source.scel"
            create_scel(path, [("请改造", ["qing", "gai", "zao"], 321)])
            rows = list(scel_rows(path))
            self.assertEqual(rows[0].term, "请改造")
            self.assertEqual(rows[0].pinyin, "qing gai zao")
            self.assertGreater(rows[0].weight, 0.0)

    def test_missing_wanxiang_weight_uses_source_floor_and_all_weights_are_capped(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "source.dict.yaml"
            path.write_text(
                "---\n...\n方向的\tfang xiang de\n芳香的\tfang xiang de\t999999999\n",
                encoding="utf-8",
            )
            stats: collections.Counter[str] = collections.Counter()
            source = WANXIANG_SOURCES[0]
            rows = list(
                rime_rows(
                    path,
                    source,
                    {"fang", "xiang", "de"},
                    stats,
                )
            )

            self.assertEqual(rows[0].weight, source.weight_base)
            self.assertEqual(stats["missing_weight_rows"], 1)
            self.assertLessEqual(rows[1].weight, EXTERNAL_RUNTIME_WEIGHT_CAP)

    def test_builds_global_deduped_overlay(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            base = root / "base"
            base.mkdir()
            base_source = base / "rime_ice.dict.yaml"
            base_source.write_text(
                "---\n...\n"
                "鱼\tyu\t100\n虾\txia\t100\n蟹\txie\t100\n"
                "请\tqing\t100\n改\tgai\t100\n造\tzao\t100\n"
                "训\txun\t100\n练\tlian\t100\n模\tmo\t100\n型\txing\t100\n"
                "昂\tang\t100\n嗯\ten\t100\n",
                encoding="utf-8",
            )
            allowed, inventory = load_base_syllable_inventory(base_source)
            self.assertEqual(inventory["syllables"], len(allowed))
            self.assertNotIn("ng", allowed)
            wanxiang = root / "wanxiang"
            dictionaries = wanxiang / "dicts"
            dictionaries.mkdir(parents=True)
            for source in WANXIANG_SOURCES:
                if source.name == "shici":
                    term, reading = "昂嗯", "áng ng"
                elif source.name == "jichu":
                    term, reading = "鱼虾蟹", "yú xiā xiè"
                else:
                    term, reading = "训练模型", "xùn liàn mó xíng"
                (dictionaries / f"{source.name}.dict.yaml").write_text(
                    f"---\n...\n{term}\t{reading}\t100\n",
                    encoding="utf-8",
                )

            sogou = root / "sogou"
            sogou.mkdir()
            scel = sogou / "official.scel"
            create_scel(
                scel,
                [
                    ("鱼虾蟹", ["yu", "xia", "xie"], 999),
                    ("请改造", ["qing", "gai", "zao"], 500),
                    ("昂嗯", ["ang", "ng"], 500),
                ],
            )
            lock = root / "sources.tsv"
            with lock.open("w", encoding="utf-8", newline="") as sink:
                writer = csv.DictWriter(
                    sink,
                    fieldnames=[
                        "source_id",
                        "name",
                        "updated_at",
                        "sha256",
                        "local_file",
                    ],
                    delimiter="\t",
                )
                writer.writeheader()
                writer.writerow(
                    {
                        "source_id": "sogou:test",
                        "name": "test",
                        "updated_at": "2026-01-01T00:00:00+08:00",
                        "sha256": sha256_file(scel).lower(),
                        "local_file": scel.name,
                    }
                )
            output = root / "output"
            manifest = build_external_overlay(
                base_source, wanxiang, sogou, lock, output
            )
            text = (output / "external.tsv").read_text(encoding="utf-8")
            self.assertIn("runtime_role=recall-only", text.splitlines()[1])
            self.assertIn("请改造\tqing gai zao\t", text)
            self.assertEqual(text.count("鱼虾蟹\tyu xia xie\t"), 1)
            self.assertNotIn("\tang ng\t", text)
            self.assertGreater(manifest["totals"]["duplicate_rows"], 0)
            rejected = sum(
                int(source.get("parse", {}).get("rejected_nonstandard_syllable", 0))
                for source in manifest["sources"]
            )
            self.assertEqual(rejected, 2)


if __name__ == "__main__":
    unittest.main()
