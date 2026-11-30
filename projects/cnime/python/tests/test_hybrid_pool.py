from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from cnime_train.hybrid_pool import load_hybrid_rows


class HybridPoolTests(unittest.TestCase):
    def test_loads_only_requested_adopted_candidate_rows(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "rows.jsonl"
            rows = [
                {
                    "schema": "cnime-hybrid-beam-candidates-v1",
                    "case_id": f"case-{index}",
                    "candidates": [],
                }
                for index in range(2)
            ]
            path.write_text(
                "".join(
                    json.dumps(row, ensure_ascii=False) + "\n"
                    for row in rows
                ),
                encoding="utf-8",
            )
            loaded = load_hybrid_rows(path, case_ids={"case-1"})
            self.assertEqual(set(loaded), {"case-1"})


if __name__ == "__main__":
    unittest.main()
