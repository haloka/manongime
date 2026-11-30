"""Small isolated regression for reported ordinary compositions; never runs the novel batch."""
import argparse
import hashlib
import json
import subprocess
import time
import uuid
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--host", type=Path, default=Path("target/release/ime-host-windows.exe"))
    parser.add_argument("--probe", type=Path, default=Path("target/release/cnime-decode-ipc-probe.exe"))
    parser.add_argument("--engine", type=Path, default=Path("C:/Program Files/MaNongIme/engine-current.json"))
    parser.add_argument("--incremental", action="store_true")
    parser.add_argument("--trace", action="store_true")
    parser.add_argument("--disable-transitions", action="store_true")
    parser.add_argument("--syntax-frame", type=Path)
    parser.add_argument("--general-batch", action="store_true")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    cases = [json.loads(line) for line in args.cases.read_text(encoding="utf-8").splitlines()]
    maximum = 1000 if args.general_batch else 32
    if args.general_batch and any(case.get("source_kind") != "general-corpus" for case in cases):
        raise ValueError("general batch requires declared general-corpus inputs")
    if not 1 <= len(cases) <= maximum:
        raise ValueError("focused gate accepts 1-32 cases only")
    scope = "ordinary-" + uuid.uuid4().hex
    import os
    env = dict(os.environ)
    if args.disable_transitions:
        env["CNIME_TEST_SENTENCE_TRANSITIONS_OFF"] = "1"
    if args.trace:
        env.update({"CNIME_TRACE_DECODE":"1", "CNIME_TRACE_BOUNDARIES":"1", "CNIME_TRACE_RECALL_LEDGER":"1"})
    with (args.out / "host.stdout.log").open("x") as stdout, (args.out / "host.stderr.log").open("x") as stderr:
        experimental = ["--syntax-frame-experiment", str(args.syntax_frame.resolve())] if args.syntax_frame else []
        host = subprocess.Popen([str(args.host.resolve()), "--persistent", "true", "--test-endpoint-scope", scope,
            "--engine-current", str(args.engine.resolve()), "--user-data-store", str((args.out / "empty-user.dpapi").resolve()),
            "--accept-timeout-ms", "20000", "--io-timeout-ms", "1000", *experimental], stdout=stdout, stderr=stderr, env=env,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        try:
            for _ in range(300):
                if host.poll() is not None:
                    raise RuntimeError("isolated host exited")
                if "ready pipe=" in (args.out / "host.stdout.log").read_text(encoding="utf-8", errors="replace"):
                    break
                time.sleep(0.05)
            else:
                raise TimeoutError("isolated host not ready")
            result = subprocess.run([str(args.probe.resolve()), "--test-endpoint-scope", scope,
                "--batch-cases", str(args.cases.resolve()), "--batch-out", str((args.out / "predictions.jsonl").resolve()),
                "--context-preview", "true", "--incremental", str(args.incremental).lower()],
                capture_output=True, timeout=180, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            (args.out / "probe.stderr.log").write_bytes(result.stderr)
            if result.returncode:
                raise RuntimeError(f"probe failed: {result.stderr.decode('utf-8', errors='replace')}")
            predictions = [json.loads(line) for line in (args.out / "predictions.jsonl").read_text(encoding="utf-8").splitlines()]
            by_id = {row["case_id"]:row for row in predictions}
            checks = []
            for case in cases:
                row = by_id.get(case["case_id"], {})
                primary = row.get("primary", [])
                rank = next((i+1 for i,c in enumerate(primary) if c["text"] == case["target"] and c["consumed_input_bytes"] == len(case["raw_pinyin"])), None)
                first = primary[0]["text"] if primary else ""
                passed = row.get("status") == "ready" and rank is not None and rank <= case.get("maximum_rank",3)
                passed = passed and not any(bad in first for bad in case.get("forbidden_top1_fragments",[]))
                complete = [c["text"] for c in primary if c["consumed_input_bytes"] == len(case["raw_pinyin"])]
                forbidden_complete = [text for text in case.get("forbidden_complete",[]) if text in complete]
                # Complete candidates moved after the homepage stay selectable by paging (docs/105).
                homepage = [c["text"] for c in primary[:case.get("homepage_size",5)] if c["consumed_input_bytes"] == len(case["raw_pinyin"])]
                forbidden_homepage = [text for text in case.get("forbidden_homepage_complete",[]) if text in homepage]
                missing_partial = [expected for expected in case.get("required_partial",[]) if not any(
                    c["text"] == expected["text"] and c["consumed_input_bytes"] == expected["consumed_input_bytes"]
                    and c["consumed_input_bytes"] < len(case["raw_pinyin"])
                    and ("maximum_rank" not in expected or i+1 <= expected["maximum_rank"])
                    for i,c in enumerate(primary))]
                missing_complete = [text for text in case.get("required_complete",[]) if text not in complete]
                complete_count_ok = len(complete) <= case.get("maximum_complete", len(complete))
                resolution_ok = "expected_resolution" not in case or row.get("resolution") == case["expected_resolution"]
                passed = passed and not forbidden_complete and not forbidden_homepage and not missing_partial and not missing_complete and complete_count_ok and resolution_ok
                checks.append({"case_id":case["case_id"], "target":case["target"], "rank":rank,"top1":first,
                    "top3":[c["text"] for c in primary[:3]],"passed":passed,"engine_elapsed_us":row.get("engine_elapsed_us"),
                    "complete_candidates":complete,"forbidden_complete":forbidden_complete,"forbidden_homepage_complete":forbidden_homepage,"missing_partial":missing_partial,
                    "missing_complete":missing_complete,"complete_count_ok":complete_count_ok,
                    "resolution":row.get("resolution"),"resolution_ok":resolution_ok,
                    "deadline_exceeded":row.get("deadline_exceeded"), "incremental_deadline_steps":row.get("incremental_deadline_steps",0),
                    "incremental_deadlines":row.get("incremental_deadlines",[])})
            candidate_passed = all(c["passed"] for c in checks)
            latency_passed = not args.trace and all(c["engine_elapsed_us"] is not None and c["deadline_exceeded"] is False and c["incremental_deadline_steps"] == 0 for c in checks)
            report = {"schema":"cnime-ordinary-composition-gate-v2",
                "status":"passed" if candidate_passed and latency_passed else "failed",
                "candidate_status":"passed" if candidate_passed else "failed",
                "latency_status":"diagnostic_only" if args.trace else "passed" if latency_passed else "failed", "cases":checks,
                "case_count":len(cases), "measurement_complete":len(predictions) == len(cases) and len(by_id) == len(cases),
                "cases_sha256":hashlib.sha256(args.cases.read_bytes()).hexdigest(),
                "engine_manifest_sha256":hashlib.sha256(args.engine.read_bytes()).hexdigest(),
                "input_mode":"incremental" if args.incremental else "full-input", "trace_enabled":args.trace,
                "host_sha256":hashlib.sha256(args.host.read_bytes()).hexdigest(),
                "syntax_frame_sha256":hashlib.sha256(args.syntax_frame.read_bytes()).hexdigest() if args.syntax_frame else None,
                "system_installation_modified":False,"latency_note":"Timings are reported separately; tracing runs are diagnostic, not latency acceptance."}
            (args.out / "result.json").write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding="utf-8")
            print(json.dumps(report,ensure_ascii=False),flush=True)
            # A diagnostic report is not a passing gate. Callers must receive failure for
            # content misses, exceeded budgets, or trace-only timing measurements.
            return 0 if report["status"] == "passed" else 1
        finally:
            try:
                subprocess.run([str(args.host.resolve()), "--shutdown-existing", "true", "--test-endpoint-scope",scope,
                    "--accept-timeout-ms","3000","--io-timeout-ms","1000"],capture_output=True,timeout=8,
                    creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
                host.wait(timeout=8)
            except subprocess.TimeoutExpired:
                host.kill()
                host.wait()


if __name__ == "__main__":
    raise SystemExit(main())
