"""Replay a fixed source sample in an isolated Host and retain actual model request features."""
from __future__ import annotations

import argparse
import collections
import hashlib
import heapq
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.runtime_dataset import observed_case, attach_primary_baseline


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--host", type=Path, default=Path("target/release/ime-host-windows.exe"))
    parser.add_argument("--probe", type=Path, default=Path("target/release/cnime-decode-ipc-probe.exe"))
    parser.add_argument("--engine", type=Path, default=Path("C:/Program Files/MaNongIme/engine-current.json"))
    parser.add_argument("--train-limit", type=int, default=2000)
    parser.add_argument("--validation-limit", type=int, default=500)
    parser.add_argument("--test-limit", type=int, default=500)
    parser.add_argument("--allow-empty-splits", action="store_true")
    parser.add_argument("--syntax-frame", type=Path)
    args = parser.parse_args()
    limits = {"train": args.train_limit, "validation": args.validation_limit, "test": args.test_limit}
    if any(value <= 0 for value in limits.values()):
        raise ValueError("each fixed split needs a positive sample size")
    pools = {split: [] for split in limits}
    source_hash = hashlib.sha256()
    source_counts = collections.Counter()
    book_splits = {}
    private_rows_without_book_provenance = 0
    for index, line in enumerate(args.source.open("rb")):
        source_hash.update(line)
        item = json.loads(line)
        split = item["split"]
        source_counts[split] += 1
        target = item.get("target")
        if target is None:
            target = next(candidate["text"] for candidate in item["candidates"]
                          if candidate["stable_id"] == item["target_stable_id"])
        source = {key: item[key] for key in ("case_id", "split", "source_group", "source_class", "context")}
        source["raw_pinyin"] = item.get("raw_pinyin") or "".join(item["pinyin"].split())
        for optional in ("source_kind", "pinyin", "label_status"):
            if optional in item:
                source[optional] = item[optional]
        if item.get("book_id"):
            source["book_id"] = item["book_id"]
            prior_split = book_splits.setdefault(item["book_id"], split)
            if prior_split != split:
                raise ValueError("a source book crosses dataset splits")
        elif item["source_class"] == "local-private" and item.get("source_kind") != "general-corpus":
            private_rows_without_book_provenance += 1
        source["target"] = target
        priority = int.from_bytes(hashlib.sha256(("runtime-paths-20260914|" + item["case_id"]).encode()).digest(), "big")
        entry = (-priority, index, source)
        if len(pools[split]) < limits[split]:
            heapq.heappush(pools[split], entry)
        elif entry > pools[split][0]:
            heapq.heapreplace(pools[split], entry)
    selected = [item[2] for split in ("train", "validation", "test") for item in sorted(pools[split], reverse=True)]
    args.out.mkdir(parents=True, exist_ok=False)
    host_hash = hashlib.sha256(args.host.read_bytes()).hexdigest()
    engine_hash = hashlib.sha256(args.engine.read_bytes()).hexdigest()
    cases_path = args.out / "cases.jsonl"
    cases_path.write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in selected), encoding="utf-8")
    scope = "runtime-training-" + uuid.uuid4().hex
    env = dict(os.environ)
    env["CNIME_TRACE_STRUCTURED_DATASET"] = "1"
    trace_inputs = args.out / "trace-inputs.json"
    trace_inputs.write_text(json.dumps([row["raw_pinyin"] for row in selected]), encoding="utf-8")
    env["CNIME_TRACE_STRUCTURED_CASES"] = str(trace_inputs.resolve())
    stdout_path, stderr_path = args.out / "host.stdout.log", args.out / "host.stderr.log"
    print(f"replaying fixed sample: {len(selected)} cases", flush=True)
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    with stdout_path.open("x", encoding="utf-8") as stdout, stderr_path.open("x", encoding="utf-8") as stderr:
        experimental = ["--syntax-frame-experiment", str(args.syntax_frame.resolve())] if args.syntax_frame else []
        host = subprocess.Popen([str(args.host.resolve()), "--persistent", "true", "--test-endpoint-scope", scope,
            "--engine-current", str(args.engine.resolve()), "--user-data-store", str((args.out / "empty-user.dpapi").resolve()),
            "--accept-timeout-ms", "20000", "--io-timeout-ms", "1000", *experimental], env=env, stdout=stdout, stderr=stderr, creationflags=flags)
        try:
            for _ in range(300):
                if host.poll() is not None:
                    raise RuntimeError("isolated dataset Host exited")
                if "ready pipe=" in stdout_path.read_text(encoding="utf-8", errors="replace"):
                    break
                time.sleep(0.05)
            else:
                raise TimeoutError("dataset Host did not become ready")
            time.sleep(1)
            result = subprocess.run([str(args.probe.resolve()), "--test-endpoint-scope", scope,
                "--batch-cases", str(cases_path.resolve()), "--batch-out", str((args.out / "predictions.jsonl").resolve()),
                "--context-preview", "false", "--incremental", "true"], capture_output=True, timeout=1800, creationflags=flags)
            (args.out / "probe.stderr.log").write_bytes(result.stderr)
            if result.returncode:
                raise RuntimeError(f"dataset replay failed: {result.stderr.decode('utf-8', errors='replace')}")
        finally:
            try:
                subprocess.run([str(args.host.resolve()), "--shutdown-existing", "true", "--test-endpoint-scope", scope,
                    "--accept-timeout-ms", "3000", "--io-timeout-ms", "1000"], capture_output=True, timeout=8, creationflags=flags)
                host.wait(timeout=8)
            except subprocess.TimeoutExpired:
                host.kill()
                host.wait()
    if host_hash != hashlib.sha256(args.host.read_bytes()).hexdigest() or engine_hash != hashlib.sha256(args.engine.read_bytes()).hexdigest():
        raise ValueError("Host or engine changed during replay")
    predictions = {row["case_id"]: row for row in (json.loads(line)
        for line in (args.out / "predictions.jsonl").open(encoding="utf-8"))}
    if len(predictions) != len(selected) or set(predictions) != {row["case_id"] for row in selected}:
        raise ValueError("replay is incomplete; unrun cases must not become measured failures")
    records = {}
    for line in stdout_path.open(encoding="utf-8"):
        if not line.startswith('{"'):
            continue
        row = json.loads(line)
        if row.get("schema") != "cnime-runtime-training-paths-v1":
            continue
        case_index = row["context_id"] - 1
        if 0 <= case_index < len(selected) and row["raw_pinyin"] == selected[case_index]["raw_pinyin"]:
            records[case_index] = row
    counts = collections.Counter()
    with (args.out / "training.jsonl").open("x", encoding="utf-8") as output, (args.out / "audit.jsonl").open("x", encoding="utf-8") as audit_out:
        for index, source in enumerate(selected):
            case, audit = observed_case(source, records.get(index))
            prediction = predictions[source["case_id"]]
            if prediction["status"] == "unsupported_input":
                audit["status"] = "unsupported_input"
                case = None
            elif prediction["status"] != "ready":
                audit["status"] = "decode_unavailable"
                case = None
            audit["deadline_exceeded"] = prediction.get("deadline_exceeded", True)
            audit["incremental_deadline_steps"] = prediction.get("incremental_deadline_steps", 0)
            counts[(source["split"], audit["status"])] += 1
            audit_out.write(json.dumps(audit, ensure_ascii=False) + "\n")
            if case is not None:
                attach_primary_baseline(case, prediction)
                output.write(json.dumps(case, ensure_ascii=False) + "\n")
    manifest = {"schema": "cnime-runtime-dataset-manifest-v1", "source": str(args.source.resolve()),
                "source_sha256": source_hash.hexdigest(), "source_counts": dict(source_counts),
                "sampled_before_decoding": True, "sampled_cases": len(selected),
                "host_sha256": host_hash,
                "syntax_frame_sha256":hashlib.sha256(args.syntax_frame.read_bytes()).hexdigest() if args.syntax_frame else None,
                "engine_manifest_sha256": engine_hash,
                "baseline_scope": "actual-primary-ipc",
                "counts": {f"{split}:{status}": count for (split, status), count in counts.items()},
                "missing_candidates_injected": False, "system_installation_modified": False,
                "private_rows_without_book_provenance": private_rows_without_book_provenance,
                "book_provenance_complete": private_rows_without_book_provenance == 0,
                "full_ime_acceptance_passed": False,
                "measurement_complete": len(selected) == sum(counts.values())}
    (args.out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(manifest, ensure_ascii=False), flush=True)
    if any(counts[(split, "rankable")] == 0 for split in limits if not args.allow_empty_splits or source_counts[split] > 0):
        raise RuntimeError("a split contains no genuine rankable model requests")


if __name__ == "__main__":
    main()
