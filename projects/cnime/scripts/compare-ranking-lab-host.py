"""Compare a repaired Host with frozen real IPC results without changing labels or policy."""
import argparse
import importlib.util
import json
from pathlib import Path
import sys
from ranking_lab_recovery import finish_phase

SPEC = importlib.util.spec_from_file_location("ranking_lab", Path(__file__).with_name("run-ranking-lab.py"))
lab = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = lab
SPEC.loader.exec_module(lab)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline-run", type=Path, required=True)
    parser.add_argument("--host", type=Path, required=True)
    parser.add_argument("--engine", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--split", choices=("validation", "test", "diagnostic"), action="append")
    parser.add_argument("--phase-timeout", type=int, default=1800)
    parser.add_argument("--existing-replay", type=Path, help="Aggregate preserved measurements without replaying any input")
    parser.add_argument("--baseline-predictions", type=Path, help="Use a specific previous measured Host on exactly the same frozen cases")
    args = parser.parse_args()
    if args.baseline_predictions and len(args.split or ("diagnostic", "test")) != 1:
        parser.error("an explicit baseline file requires exactly one split")
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=False)
    args.host, args.engine = args.host.resolve(), args.engine.resolve()
    probe = lab.ROOT / "target/release/cnime-decode-ipc-probe.exe"
    baseline = args.baseline_run.resolve()
    manifest = json.loads((baseline / "reviewed/manifest.json").read_text(encoding="utf-8"))
    identities = {name: {"path": str(path), "sha256": lab.digest(path)} for name, path in
                  (("host", args.host), ("engine", args.engine), ("probe", probe))}
    if args.existing_replay:
        args.existing_replay = args.existing_replay.resolve()
        if json.loads((args.existing_replay / "runtime.json").read_text(encoding="utf-8")) != identities:
            raise ValueError("preserved replay runtime differs from aggregation runtime")
    lab.write_json(args.out / "runtime.json", identities)
    comparisons = {}
    for split in args.split or ("diagnostic", "test"):
        print("replay=" + split, flush=True)
        cases_path = baseline / "reviewed" / (split + ".jsonl")
        if lab.digest(cases_path) != manifest["outputs"][split]:
            raise ValueError("sealed case identity changed")
        before_path = baseline / split / "recovery/predictions.jsonl"
        if not before_path.exists():
            before_path = baseline / split / "predictions.jsonl"
        if args.baseline_predictions:
            before_path = args.baseline_predictions.resolve()
        before_rows = lab.read_rows(before_path)
        before = {row["case_id"]: row for row in before_rows}
        if len(before_rows) != len(before) or set(before) != {row["case_id"] for row in lab.read_rows(cases_path)}:
            raise ValueError("baseline must contain exactly the same frozen case identities")
        if args.existing_replay:
            phase = args.existing_replay / split
            if (phase / "recovery/measurement.json").exists():
                phase = phase / "recovery"
            measurement = json.loads((phase / "measurement.json").read_text(encoding="utf-8"))
            recorded = lab.read_rows(phase / "predictions.jsonl")
            after = {row["case_id"]: row for row in recorded}
            if len(recorded) != len(after) or set(after) - {row["case_id"] for row in lab.read_rows(cases_path)}:
                raise ValueError("preserved replay contains duplicate or foreign case IDs")
        else:
            after, measurement = lab.replay(cases_path, args.out / split, args.host, probe, args.engine, args.phase_timeout)
            if not measurement["complete"]:
                after, measurement = finish_phase(lab, cases_path, args.out / split, args.host, probe, args.engine, 300)
        cases = lab.read_rows(cases_path)
        metrics, changes = {}, []
        for variant in ("original", "empty-context", "repeated-key"):
            subset = [case for case in cases if case["variant"] == variant]
            old_metrics, _ = lab.score(subset, before)
            new_metrics, _ = lab.score(subset, after)
            improved = harmed = 0
            for case in subset:
                old, new = before.get(case["case_id"], {}), after.get(case["case_id"], {})
                a = lab.full_rank(old.get("primary", []), case["target"], case["raw_pinyin"])
                b = lab.full_rank(new.get("primary", []), case["target"], case["raw_pinyin"])
                improved += a != 1 and b == 1
                harmed += a == 1 and b != 1
                if old.get("primary") != new.get("primary") or case.get("domain") == "reported":
                    changes.append({"case_id": case["case_id"], "target": case["target"], "raw_pinyin": case["raw_pinyin"],
                                    "context": case["context"], "variant": variant, "before_rank": a, "after_rank": b,
                                    "before": old.get("primary", [])[:5], "after": new.get("primary", [])[:5],
                                    "before_status": old.get("status"), "after_status": new.get("status")})
            metrics[variant] = {"before": old_metrics, "after": new_metrics, "improved": improved, "harmed": harmed}
        comparisons[split] = {"metrics": metrics, "measurement": measurement, "cases_sha256": lab.digest(cases_path),
                              "baseline_predictions_sha256": lab.digest(before_path)}
        lab.write_rows(args.out / (split + "-changes.jsonl"), changes)
        print(json.dumps({"split": split, "metrics": {key: {"cases": value["after"]["cases"], "improved": value["improved"],
                         "harmed": value["harmed"]} for key, value in metrics.items()}}, ensure_ascii=False), flush=True)
    if any(lab.digest(value["path"]) != value["sha256"] for value in identities.values()):
        raise ValueError("runtime changed during comparison")
    lab.write_json(args.out / "comparison.json", {"schema": "cnime-repaired-host-comparison-v1", "comparisons": comparisons,
                   "runtime": identities, "labels_changed": False, "new_independent_test": False,
                   "scope": "Regression replay after a code repair, not an independent model generalization claim."})


if __name__ == "__main__":
    main()
