"""Rebuild dataset artifacts from immutable replay logs, retaining failed cases in the audit."""
import argparse
import collections
import hashlib
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.runtime_dataset import observed_case, attach_primary_baseline


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--replay", type=Path, required=True)
    parser.add_argument("--host", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    sources = [json.loads(line) for line in (args.replay / "cases.jsonl").open(encoding="utf-8")]
    predictions = {row["case_id"]: row for row in
                   (json.loads(line) for line in (args.replay / "predictions.jsonl").open(encoding="utf-8"))}
    if len(predictions) != len(sources):
        raise ValueError("replay is incomplete; unrun cases must not become failures")
    if args.host.stat().st_mtime > (args.replay / "cases.jsonl").stat().st_mtime:
        raise ValueError("Host changed after replay began; supply the captured original Host")
    records = {}
    for line in (args.replay / "host.stdout.log").open(encoding="utf-8"):
        if not line.startswith('{"'):
            continue
        row = json.loads(line)
        if row.get("schema") == "cnime-runtime-training-paths-v1":
            index = row["context_id"] - 1
            if 0 <= index < len(sources) and row["raw_pinyin"] == sources[index]["raw_pinyin"]:
                records[index] = row
    args.out.mkdir(parents=True, exist_ok=False)
    counts = collections.Counter()
    primary_outside = 0
    with (args.out / "training.jsonl").open("x", encoding="utf-8") as output, (args.out / "audit.jsonl").open("x", encoding="utf-8") as audit_out:
        for index, source in enumerate(sources):
            case, audit = observed_case(source, records.get(index))
            prediction = predictions[source["case_id"]]
            if prediction["status"] == "unsupported_input":
                audit["status"] = "unsupported_input"
                case = None
            elif prediction["status"] != "ready":
                audit["status"] = "decode_unavailable"
                case = None
            counts[(source["split"], audit["status"])] += 1
            primary = prediction.get("primary", [])
            audit["primary_target_rank"] = next((i + 1 for i, row in enumerate(primary)
                if row["text"] == source["target"] and row["consumed_input_bytes"] == len(source["raw_pinyin"])), 0)
            audit["deadline_exceeded"] = prediction.get("deadline_exceeded", True)
            audit["incremental_deadline_steps"] = prediction.get("incremental_deadline_steps", 0)
            audit_out.write(json.dumps(audit, ensure_ascii=False) + "\n")
            if case is not None:
                attach_primary_baseline(case, prediction)
                primary_outside += case["baseline_index"] < 0
                output.write(json.dumps(case, ensure_ascii=False) + "\n")
    manifest = {"schema":"cnime-runtime-dataset-manifest-v1", "sampled_cases":len(sources),
        "host_sha256":hashlib.sha256(args.host.read_bytes()).hexdigest(),
        "replay_cases_sha256":hashlib.sha256((args.replay / "cases.jsonl").read_bytes()).hexdigest(),
        "raw_trace_sha256":hashlib.sha256((args.replay / "host.stdout.log").read_bytes()).hexdigest(),
        "replay_directory":str(args.replay.resolve()), "measurement_complete":True,
        "counts":{f"{split}:{status}":count for (split,status),count in counts.items()},
        "primary_outside_model_pool":primary_outside,"baseline_scope":"actual-primary-ipc",
        "missing_candidates_injected":False,"full_ime_acceptance_passed":False}
    (args.out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(manifest, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
