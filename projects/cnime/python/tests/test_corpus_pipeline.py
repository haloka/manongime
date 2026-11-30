from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path


PROJECT_ROOT = Path(__file__).resolve().parents[2]


def load_script(name: str):
    path = PROJECT_ROOT / "scripts" / f"{name}.py"
    module_name = f"cnime_test_{name.replace('-', '_')}"
    spec = importlib.util.spec_from_file_location(module_name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[module_name] = module
    spec.loader.exec_module(module)
    return module


AUDIT = load_script("audit-corpus")
PREPARE = load_script("prepare-corpus")
TOKENIZE = load_script("tokenize-corpus")


class CorpusPipelineTests(unittest.TestCase):
    def file_audit(self, path: str, content: bytes):
        return AUDIT.FileAudit(
            path=path,
            bytes=len(content),
            sha256=__import__("hashlib").sha256(content).hexdigest(),
            encoding="utf-8",
            decode_status="ok",
            characters=len(content),
            cjk_characters=0,
            cjk_ratio=0.0,
            lines=1,
            nonempty_lines=1,
            blank_line_ratio=0.0,
            median_line_length=1.0,
            p95_line_length=1,
            max_line_length=1,
            chapter_heading_lines=0,
            url_lines=0,
            html_lines=0,
            boilerplate_lines=0,
            control_characters=0,
            private_use_characters=0,
            mojibake_markers=0,
            repeated_nonempty_lines=0,
            repeated_nonempty_line_ratio=0.0,
            substantive_lines=0,
            repeated_substantive_lines=0,
            repeated_substantive_line_ratio=0.0,
            candidate_training_lines=1,
            candidate_training_characters=1,
            technical_status="pass",
            technical_reasons="none",
        )

    def test_source_content_id_is_order_independent_and_content_addressed(self) -> None:
        first = self.file_audit("a.txt", b"a")
        second = self.file_audit("b.txt", b"b")
        expected = AUDIT.source_content_id([first, second])
        self.assertEqual(expected, AUDIT.source_content_id([second, first]))
        changed = self.file_audit("b.txt", b"changed")
        self.assertNotEqual(expected, AUDIT.source_content_id([first, changed]))

    def test_frozen_seed_keeps_existing_group_assignments(self) -> None:
        groups = {f"author:{index:03d}": 10 for index in range(100)}
        initial = PREPARE.fixed_split_assignments(groups, PREPARE.DEFAULT_SPLIT_SEED)
        expanded = PREPARE.fixed_split_assignments(
            {**groups, "author:新增作者": 10}, PREPARE.DEFAULT_SPLIT_SEED
        )
        for group in groups:
            self.assertEqual(initial[group], expanded[group])

    def test_holdout_sources_win_cross_split_deduplication_order(self) -> None:
        rows = [
            {"path": "train 作者：甲.txt"},
            {"path": "test 作者：乙.txt"},
            {"path": "validation 作者：丙.txt"},
        ]
        assignments = {
            "author:甲": "train",
            "author:乙": "test",
            "author:丙": "validation",
        }
        ordered = PREPARE.source_processing_order(rows, assignments)
        self.assertEqual(
            [row["path"] for row in ordered],
            ["validation 作者：丙.txt", "test 作者：乙.txt", "train 作者：甲.txt"],
        )

    def test_tokenized_content_id_changes_with_tokenizer_recipe(self) -> None:
        reports = {
            split: {"sha256": __import__("hashlib").sha256(split.encode()).hexdigest()}
            for split in ("train", "validation", "test")
        }
        prepared_id = "A" * 64
        baseline = TOKENIZE.tokenized_content_id(
            prepared_id, "0.42.1", False, reports
        )
        self.assertNotEqual(
            baseline,
            TOKENIZE.tokenized_content_id(prepared_id, "0.42.1", True, reports),
        )
        self.assertNotEqual(
            baseline,
            TOKENIZE.tokenized_content_id(prepared_id, "0.43.0", False, reports),
        )
        self.assertNotEqual(
            baseline,
            TOKENIZE.tokenized_content_id(
                prepared_id, "0.42.1", False, reports, "B" * 64
            ),
        )


if __name__ == "__main__":
    unittest.main()
