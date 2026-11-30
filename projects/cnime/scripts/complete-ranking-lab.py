"""Finish an interrupted lab without retuning its already sealed policy or rerunning its test."""
import argparse
import importlib.util
import json
from pathlib import Path
from ranking_lab_recovery import finish_phase

SCRIPT = Path(__file__).with_name("run-ranking-lab.py")
SPEC = importlib.util.spec_from_file_location("ranking_lab", SCRIPT)
lab = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(lab)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", type=Path, required=True)
    args = parser.parse_args()
    run = args.run.resolve()
    saved = json.loads((run / "runtime.json").read_text(encoding="utf-8"))
    for key in ("host", "probe", "engine"):
        if lab.digest(saved[key]["path"]) != saved[key]["sha256"]:
            raise ValueError("runtime changed since original measurement")
    report = json.loads((run / "report.json").read_text(encoding="utf-8"))
    selection_hash = lab.digest(run / "selection.json")
    manifest = json.loads((run / "reviewed/manifest.json").read_text(encoding="utf-8"))
    details = []
    for split in ("validation", "test", "diagnostic"):
        cases_path = run / "reviewed" / (split + ".jsonl")
        if lab.digest(cases_path) != manifest["outputs"][split]:
            raise ValueError("sealed labels changed")
        predictions, metadata = finish_phase(lab, cases_path, run / split, Path(saved["host"]["path"]),
            Path(saved["probe"]["path"]), Path(saved["engine"]["path"]), 300)
        report["measurements"][split] = metadata
        cases = lab.read_rows(cases_path)
        for variant in ("original", "empty-context", "repeated-key"):
            subset = [case for case in cases if case["variant"] == variant]
            metrics, rows = lab.score(subset, predictions, report["selection"]["selected"])
            report["scores"][split][variant] = metrics
            details += [{**row, "split": split, "variant": variant} for row in rows]
    if lab.digest(run / "selection.json") != selection_hash:
        raise ValueError("policy changed during continuation")
    report["measurement_complete"] = all(value["complete"] for value in report["measurements"].values())
    report["blockers"] = [item for item in report["blockers"] if item != "测量不完整" or not report["measurement_complete"]]
    report["blockers"].append("补测仅完成未测样本；原先封存的基线策略不重新选参")
    report["eligible_for_runtime_trial"] = False
    report["policy_retuned_after_test"] = False
    report["original_report_sha256"] = lab.digest(run / "report.json")
    out = run / "completed"
    out.mkdir()
    lab.write_json(out / "report.json", report)
    lab.write_rows(out / "case-review.jsonl", details)
    lab.write_rows(out / "failure-queue.jsonl", [row for row in details if row["category"] != "primary-correct" or not row["timely_primary"]])
    (out / "report.md").write_text(lab.markdown(report, details), encoding="utf-8")
    print(str(out / "report.md"), flush=True)


if __name__ == "__main__":
    main()
