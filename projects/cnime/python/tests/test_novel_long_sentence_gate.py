import importlib.util
from pathlib import Path
import unittest

PATH = Path(__file__).resolve().parents[2] / "scripts" / "novel-long-sentence-gate.py"
SPEC = importlib.util.spec_from_file_location("novel_long_sentence_gate", PATH)
gate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gate)


class NovelLongSentenceGateTests(unittest.TestCase):
    def case(self, index=0):
        return {"case_id": str(index), "target": "甲乙丙丁戊己庚", "raw_pinyin": "jiayibingdingwujigeng", "length_group": "7-10"}

    def row(self, index=0):
        case = self.case(index)
        return {"case_id": str(index), "status": "ready", "deadline_exceeded": False,
                "primary": [{"text": case["target"], "consumed_input_bytes": len(case["raw_pinyin"])}]}

    def test_missing_timeouts_and_unsupported_stay_in_denominator(self):
        rows = [self.row(0), {**self.row(1), "deadline_exceeded": True},
                {"case_id": "2", "status": "unsupported_input"}]
        report = gate.summarize([self.case(i) for i in range(4)], rows)
        self.assertEqual(report["primary_top3"], 0.25)
        self.assertEqual(report["counts"]["primary_content_at_3"], 2)

    def test_partial_positions_are_not_removed_before_top3(self):
        row = self.row()
        row["primary"] = [{"text": "甲", "consumed_input_bytes": 3}] * 3 + row["primary"]
        report = gate.summarize([self.case()], [row])
        self.assertEqual(report["primary_top3"], 0)
        self.assertEqual(report["counts"]["primary_content_at_64"], 1)

    def test_full_text_requires_full_input_consumption(self):
        row = self.row()
        row["primary"][0]["consumed_input_bytes"] = 3
        self.assertEqual(gate.summarize([self.case()], [row])["primary_top3"], 0)

    def test_gate_requires_2000_cases_and_1900_hits(self):
        cases = [self.case(i) for i in range(2000)]
        rows = [self.row(i) for i in range(1900)]
        self.assertEqual(gate.summarize(cases, rows)["status"], "passed")
        self.assertEqual(gate.summarize(cases, rows[:-1])["status"], "failed")
        self.assertEqual(gate.summarize(cases[:1999], rows)["status"], "failed")

    def test_comparison_column_cannot_pass_primary_gate(self):
        row = self.row()
        row["reranked"] = row.pop("primary")
        report = gate.summarize([self.case()], [row])
        self.assertEqual(report["primary_top3"], 0)
        self.assertEqual(report["counts"]["reranked_usable_at_3"], 1)

    def test_duplicate_or_unmatched_predictions_are_rejected(self):
        with self.assertRaises(ValueError):
            gate.summarize([self.case()], [self.row(), self.row()])
        with self.assertRaises(ValueError):
            gate.summarize([self.case()], [self.row(2)])


if __name__ == "__main__":
    unittest.main()
