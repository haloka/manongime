"""Continue only unmeasured rows; preserve the first failed case and every original file."""
import json


def finish_phase(lab, cases_path, phase, host, probe, engine, timeout):
    cases = lab.read_rows(cases_path)
    initial = json.loads((phase / "measurement.json").read_text(encoding="utf-8"))
    rows = lab.read_rows(phase / "predictions.jsonl") if (phase / "predictions.jsonl").exists() else []
    if initial["complete"]:
        return {row["case_id"]: row for row in rows}, initial
    recovery = phase / "recovery"
    recovery.mkdir()
    expected = [case["case_id"] for case in cases]
    if [row["case_id"] for row in rows] != expected[:len(rows)]:
        raise ValueError("recovery requires an exact observed prefix, not arbitrary missing rows")
    failures = []

    def record_failure(case, evidence):
        row = {"case_id": case["case_id"], "status": "probe_error", "primary": [], "reranked": [], "context": [],
               "failure_evidence": str(evidence), "candidate_response_received": False,
               "note": "The first unreturned case of an interrupted probe is retained as a failed attempt, never replaced with a successful retry."}
        rows.append(row)
        failures.append(row)

    # Keep the original interrupted case as a failure, then continue its successors.
    if len(rows) < len(cases):
        record_failure(cases[len(rows)], phase / "measurement.json")
    offset, batch_number, empty_batches = len(rows), 0, 0
    while offset < len(cases):
        batch_number += 1
        batch_cases = cases[offset:offset + 64]
        path = recovery / f"batch-{batch_number:03d}.jsonl"
        lab.write_rows(path, batch_cases)
        print(f"recovery measured={offset}/{len(cases)}", flush=True)
        received, measurement = lab.replay(path, recovery / f"batch-{batch_number:03d}", host, probe, engine, timeout)
        batch_rows = list(received.values())
        if [row["case_id"] for row in batch_rows] != [case["case_id"] for case in batch_cases[:len(batch_rows)]]:
            raise ValueError("recovery batch is not an observed prefix")
        rows += batch_rows
        offset += len(batch_rows)
        empty_batches = empty_batches + 1 if not batch_rows else 0
        if len(batch_rows) < len(batch_cases):
            record_failure(cases[offset], recovery / f"batch-{batch_number:03d}/measurement.json")
            offset += 1
        if empty_batches >= 3:
            break
    lab.write_rows(recovery / "predictions.jsonl", rows)
    metadata = {"complete": len(rows) == len(cases), "cases": len(cases), "accounted_for": len(rows),
                "candidate_responses": len(rows) - len(failures), "failed_attempts": len(failures),
                "missing": len(cases) - len(rows), "original_measurement": initial,
                "original_files_preserved": True, "failed_attempts_replaced_by_retries": False,
                "interpretation": "Complete means every case has a response or explicit failed-attempt record, not successful decoding."}
    lab.write_json(recovery / "measurement.json", metadata)
    return {row["case_id"]: row for row in rows}, metadata
