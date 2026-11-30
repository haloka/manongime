from __future__ import annotations

import pickle
import tempfile
import unittest
from pathlib import Path

from cnime_train.r7_boundary import OVERLAY_SCHEMA, load_boundary_overlay


class R7BoundaryTest(unittest.TestCase):
    def test_loader_rejects_wrong_schema(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "overlay.bin"
            with path.open("wb") as sink:
                pickle.dump({"schema": "wrong"}, sink)
            with self.assertRaisesRegex(ValueError, "invalid R7"):
                load_boundary_overlay(path)

    def test_loader_accepts_boundary_overlay(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "overlay.bin"
            expected = {
                "schema": OVERLAY_SCHEMA,
                "association_direct": {"前": [("后来发现", 2, 3)]},
                "association_context": {},
            }
            with path.open("wb") as sink:
                pickle.dump(expected, sink)
            self.assertEqual(load_boundary_overlay(path), expected)


if __name__ == "__main__":
    unittest.main()
