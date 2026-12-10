import importlib.util
from pathlib import Path
import tempfile
import unittest

PATH = Path(__file__).resolve().parents[2] / "scripts/run-ranking-lab.py"
SPEC = importlib.util.spec_from_file_location("ranking_lab", PATH)
lab = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(lab)


def candidate(text, consumed=13, score=0.0):
    return {"text": text, "consumed_input_bytes": consumed, "score": score}


class RankingLabTests(unittest.TestCase):
    def test_empty_optional_stratum_is_zero_cases_and_cannot_qualify(self):
        metrics, details = lab.score([], {}, {"kind": "baseline"})
        self.assertEqual(metrics["cases"], 0)
        self.assertEqual(details, [])
        self.assertFalse(lab.quality_ok(metrics))

    def fixture(self):
        case = {"case_id": "mooncake", "family_id": "mooncake", "raw_pinyin": "laichiyuebing",
                "target": "来吃月饼", "context": "", "split": "validation", "variant": "original", "domain": "dialogue"}
        size = len(case["raw_pinyin"])
        row = {"case_id": case["case_id"], "status": "ready", "deadline_exceeded": False,
               "incremental_deadline_steps": 0, "roundtrip_us": 3000, "context_wait_us": 2000, "context_status": "ready",
               "primary": [candidate("来迟月饼", size)], "reranked": [],
               "context": [candidate("来吃月饼", size, 1.0), candidate("来迟月饼", size, -1.0)]}
        return case, row

    def test_missing_kept_in_denominator_and_wire_rank_preserves_partials(self):
        case, row = self.fixture()
        row["primary"] = [candidate("来", 3), candidate("来吃月饼", len(case["raw_pinyin"]))]
        metrics, _ = lab.score([case, {**case, "case_id": "missing"}], {case["case_id"]: row})
        self.assertEqual(metrics["cases"], 2)
        self.assertEqual(metrics["missing"], 1)
        self.assertEqual(metrics["primary_top1"], 0)
        self.assertEqual(metrics["primary_top3"], 1)

    def test_preview_is_proposal_only_and_full_consumption_required(self):
        case, row = self.fixture()
        policy = {"kind": "selective-context", "margin": 1.0}
        self.assertEqual(lab.proposed_candidates(case, row, policy)[0]["text"], case["target"])
        self.assertEqual(row["primary"][0]["text"], "来迟月饼")
        row["context"][0]["consumed_input_bytes"] -= 1
        self.assertEqual(lab.proposed_candidates(case, row, policy), row["primary"])

    def test_late_intermediate_step_blocks_promotion_even_when_final_is_fast(self):
        case, row = self.fixture()
        row["incremental_deadline_steps"] = 1
        metrics, _ = lab.score([case], {case["case_id"]: row}, {"kind": "selective-context", "margin": 1.0})
        self.assertEqual(metrics["proposed_top1"], 0)
        self.assertEqual(metrics["context_top1"], 1)
        self.assertEqual(metrics["context_timely_top1"], 0)

    def test_absent_model_anchor_and_late_preview_fall_back(self):
        case, row = self.fixture()
        policy = {"kind": "selective-context", "margin": 1.0}
        row["context_wait_us"] = 45000
        self.assertEqual(lab.proposed_candidates(case, row, policy), row["primary"])
        row["context_wait_us"] = 1000
        row["context"] = row["context"][:1]
        self.assertEqual(lab.proposed_candidates(case, row, policy), row["primary"])

    def test_test_labels_cannot_select_parameters(self):
        case, row = self.fixture()
        with self.assertRaisesRegex(ValueError, "never read test"):
            lab.select_policy([{**case, "split": "test"}], {case["case_id"]: row})

    def test_cross_split_family_or_sentence_is_rejected(self):
        case, _ = self.fixture()
        with self.assertRaisesRegex(ValueError, "crosses splits"):
            lab.validate_cases([case, {**case, "case_id": "second", "split": "test"}])
        with self.assertRaisesRegex(ValueError, "crosses splits"):
            lab.validate_cases([{**case, "sentence_sha256": "same"},
                                {**case, "family_id": "other", "case_id": "second", "split": "test", "sentence_sha256": "same"}])

    def test_variant_retains_original_typo_and_never_changes_split(self):
        source = {"case_id": "typo", "raw_pinyin": "wodaochuyyifen", "target": "我导出一份", "context": "报表", "split": "test"}
        rows = lab.variants([source])
        self.assertEqual(rows[0]["raw_pinyin"], source["raw_pinyin"])
        self.assertEqual(len(rows), 2)
        self.assertTrue(all(row["split"] == "test" and row["family_id"] == "typo" for row in rows))

    def test_one_good_example_cannot_qualify_and_errors_count_as_harm(self):
        case, row = self.fixture()
        self.assertFalse(lab.select_policy([case], {case["case_id"]: row})["validation_passed"])
        row["primary"] = [candidate(case["target"], len(case["raw_pinyin"]))]
        row["context"][0]["text"] = "来迟月饼"
        metrics, _ = lab.score([case], {case["case_id"]: row})
        self.assertEqual(metrics["context_harmed"], 1)

    def prepared_fixture(self, directory):
        out = Path(directory)
        (out / "frozen").mkdir()
        (out / "pronunciation").mkdir()
        source = {"case_id": "original-typo", "target": "来吃月饼", "raw_pinyin": "laichiyuebbing",
                  "raw_input_protected": True, "context": "", "split": "diagnostic"}
        source_path = out / "frozen/source-cases.jsonl"
        lab.write_rows(source_path, [source])
        lab.write_json(out / "frozen/manifest.json", {"source_cases_sha256": lab.digest(source_path)})
        proposal = {**source, "label_identity": "source-bound-id", "dictionary_pinyin": ["lai", "chi", "yue", "bing"],
                    "pronunciation_status": "needs-review"}
        proposals_path = out / "pronunciation/proposals.jsonl"
        lab.write_rows(proposals_path, [proposal])
        lab.write_json(out / "pronunciation/manifest.json", {"source_sha256": lab.digest(source_path),
                                                            "proposals_sha256": lab.digest(proposals_path)})
        return out, source

    def test_unreviewed_disagreement_cannot_enter_replay(self):
        with tempfile.TemporaryDirectory() as directory:
            out, _ = self.prepared_fixture(directory)
            self.assertIsNone(lab.seal_pronunciations(out, None))
            self.assertFalse((out / "reviewed").exists())

    def test_review_preserves_user_typo_and_rejects_wrong_source_decision(self):
        with tempfile.TemporaryDirectory() as directory:
            out, source = self.prepared_fixture(directory)
            decision = {"case_id": source["case_id"], "label_identity": "different-source",
                        "pinyin": "lai chi yue bing", "reason": "来吃月饼的日常读音"}
            path = out / "bad.jsonl"
            lab.write_rows(path, [decision])
            with self.assertRaisesRegex(ValueError, "matching source"):
                lab.seal_pronunciations(out, path)
            path = out / "good.jsonl"
            lab.write_rows(path, [{**decision, "label_identity": "source-bound-id"}])
            reviewed = lab.seal_pronunciations(out, path)
            rows = lab.read_rows(reviewed / "diagnostic.jsonl")
            self.assertEqual(rows[0]["raw_pinyin"], source["raw_pinyin"])
            self.assertEqual(rows[0]["canonical_pinyin"], "laichiyuebing")

    def test_existing_decode_output_forbids_relabeling(self):
        with tempfile.TemporaryDirectory() as directory:
            out, _ = self.prepared_fixture(directory)
            (out / "validation").mkdir()
            with self.assertRaisesRegex(ValueError, "after decoding"):
                lab.seal_pronunciations(out, None)

    def test_recovery_preserves_failed_case_and_only_runs_successors(self):
        spec = importlib.util.spec_from_file_location("ranking_lab_recovery", PATH.with_name("ranking_lab_recovery.py"))
        recovery = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(recovery)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            phase = root / "validation"
            phase.mkdir()
            cases = [{"case_id": str(index)} for index in range(5)]
            cases_path = root / "cases.jsonl"
            lab.write_rows(cases_path, cases)
            lab.write_rows(phase / "predictions.jsonl", [{"case_id": "0", "status": "ready"}])
            original = lab.digest(phase / "predictions.jsonl")
            lab.write_json(phase / "measurement.json", {"complete": False, "observed": 1})
            seen = []
            saved_replay = lab.replay
            def fake_replay(path, *_args):
                batch = lab.read_rows(path)
                seen.extend(row["case_id"] for row in batch)
                return {row["case_id"]: {**row, "status": "ready"} for row in batch}, {"complete": True}
            lab.replay = fake_replay
            try:
                rows, metadata = recovery.finish_phase(lab, cases_path, phase, root, root, root, 30)
            finally:
                lab.replay = saved_replay
            self.assertEqual(seen, ["2", "3", "4"])
            self.assertEqual(rows["1"]["status"], "probe_error")
            self.assertEqual(lab.digest(phase / "predictions.jsonl"), original)
            self.assertTrue(metadata["complete"])
            self.assertEqual(metadata["failed_attempts"], 1)


if __name__ == "__main__":
    unittest.main()
