import pickle
import tempfile
import unittest
from pathlib import Path

from cnime_train.compact_phrase_index import section_specs
from cnime_train.r5_longtail import load_longtail_overlay


class R5LongtailTest(unittest.TestCase):
    def test_tail_sections_are_separate_from_head_ranks(self) -> None:
        index = {
            "word": {1: {}, 2: {}, 3: {}, 4: {}},
            "char": {4: {}, 8: {}, 16: {}},
            "domain": {},
            "global": [],
            "chain": {2: {}, 3: {}},
            "bridge": {2: {}, 3: {}},
            "multi_direct": {},
            "multi_context": {},
            "longtail_direct": {"在": [("训练模型", 1, 2)]},
            "longtail_context": {
                2: {("可以", "在"): [("训练模型", 1, 2)]}
            },
        }
        specs = {spec.section_id: spec.name for spec in section_specs(index)}
        self.assertEqual(specs[22], "direct_multi2_tail")
        self.assertEqual(specs[24], "context2_multi2_tail")

    def test_overlay_loader_rejects_wrong_schema(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            path = Path(raw) / "overlay.bin"
            with path.open("wb") as sink:
                pickle.dump({"schema": "wrong"}, sink)
            with self.assertRaises(ValueError):
                load_longtail_overlay(path)


if __name__ == "__main__":
    unittest.main()
