#!/usr/bin/env python3
from __future__ import annotations

import argparse
import csv
import json
import subprocess
import sys
import time
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parents[1]
PYTHON_ROOT = PROJECT_ROOT / "python"
if str(PYTHON_ROOT) not in sys.path:
    sys.path.insert(0, str(PYTHON_ROOT))

from cnime_train.rime_horizontal import (  # noqa: E402
    ActionBuffer,
    candidate_fingerprint,
    character_accuracy,
    percentile,
    read_keystroke_cases,
    sha256_file,
    write_json,
)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Replay CNIME frozen keystroke cases through an external librime schema."
    )
    parser.add_argument("--schema-compare", type=Path, required=True)
    parser.add_argument("--vendor", required=True)
    parser.add_argument("--vendor-dir", type=Path)
    parser.add_argument("--vendor-revision")
    parser.add_argument("--schema-id", default="wanxiang")
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--round", type=int, default=1)
    parser.add_argument("--candidate-width", type=int, default=5)
    parser.add_argument("--warmup-cases", type=int, default=12)
    parser.add_argument("--rime-library", type=Path)
    return parser.parse_args()


def git_revision(path: Path) -> str:
    result = subprocess.run(
        [
            "git",
            "-c",
            f"safe.directory={path.as_posix()}",
            "-C",
            str(path),
            "rev-parse",
            "HEAD",
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    return result.stdout.strip() if result.returncode == 0 else "unknown"


def tree_bytes(root: Path, *, include_build: bool) -> int:
    total = 0
    for path in root.rglob("*"):
        if not path.is_file():
            continue
        relative = path.relative_to(root)
        if any(part == ".git" or part.endswith(".userdb") for part in relative.parts):
            continue
        in_build = "build" in relative.parts
        if in_build != include_build:
            continue
        total += path.stat().st_size
    return total


def main() -> None:
    args = parse_args()
    if args.round <= 0:
        raise SystemExit("--round must be positive")
    if not 1 <= args.candidate_width <= 64:
        raise SystemExit("--candidate-width must be in [1,64]")

    schema_compare = args.schema_compare.resolve()
    external_src = schema_compare / "src"
    if not (external_src / "rime_schema_compare").is_dir():
        raise SystemExit(f"invalid rime-schema-compare checkout: {schema_compare}")
    sys.path.insert(0, str(external_src))

    from rime_schema_compare.benchmark_env import prepare_vendor_for_benchmark
    from rime_schema_compare.call_librime import RimeDllWrapper
    from rime_schema_compare.config import (
        DEFAULT_VENDORS,
        resolve_rime_dll,
        shared_data_dir,
    )

    vendors = {vendor.key: vendor for vendor in DEFAULT_VENDORS}
    vendor = vendors.get(args.vendor)
    if args.vendor_dir:
        user_dir = args.vendor_dir.resolve()
        schema_id = args.schema_id
    elif vendor:
        user_dir = vendor.data_dir(schema_compare).resolve()
        schema_id = vendor.schema_id
    else:
        raise SystemExit(
            f"unknown vendor {args.vendor!r}; provide --vendor-dir and --schema-id"
        )
    if not user_dir.is_dir():
        raise SystemExit(f"vendor directory is missing: {user_dir}")

    cases_path = args.cases.resolve()
    cases = read_keystroke_cases(cases_path)
    if any(case.split != "test" for case in cases):
        raise SystemExit("horizontal evaluation accepts frozen test cases only")

    preparation = prepare_vendor_for_benchmark(user_dir, schema_id)
    dll_path = resolve_rime_dll(
        str(args.rime_library.resolve()) if args.rime_library else None
    )
    dll_sha256 = sha256_file(dll_path)

    rime = RimeDllWrapper(dll_path=str(dll_path))
    session_id = 0
    candidate_rows: list[tuple[str, int, int, str]] = []
    snapshot_rows: list[dict[str, object]] = []
    final_pairs: list[tuple[str, str]] = []
    final_records: list[dict[str, object]] = []
    latencies: list[int] = []
    initialize_started = time.perf_counter()
    initialize_seconds = 0.0
    try:
        rime.initialize(
            app_name="cnime.rime.horizontal",
            shared_data_dir=str(shared_data_dir(schema_compare)),
            user_data_dir=str(user_dir),
        )
        initialize_seconds = time.perf_counter() - initialize_started
        session_id = rime.create_session()
        if not session_id or not rime.select_schema(session_id, schema_id):
            raise RuntimeError(f"could not select Rime schema {schema_id}")

        warmup = cases[: min(args.warmup_cases, len(cases))]
        for case in warmup:
            buffer = ActionBuffer()
            for action in case.actions:
                composition = buffer.apply(action)
            if composition:
                rime.feed_input(session_id, composition)
                rime.get_context(session_id)

        for case in cases:
            buffer = ActionBuffer()
            final_candidates: list[str] = []
            for step, action in enumerate(case.actions, 1):
                composition = buffer.apply(action)
                started = time.perf_counter_ns()
                ok = bool(composition) and rime.feed_input(session_id, composition)
                context = rime.get_context(session_id) if ok else None
                latency_us = max(1, (time.perf_counter_ns() - started) // 1000)
                latencies.append(latency_us)
                candidates = []
                if context:
                    for row in context.get("candidates") or []:
                        candidate = str(row.get("text") or "").strip()
                        if candidate and candidate not in candidates:
                            candidates.append(candidate)
                        if len(candidates) >= args.candidate_width:
                            break
                if step == len(case.actions):
                    final_candidates = candidates
                if candidates:
                    for rank, candidate in enumerate(candidates, 1):
                        candidate_rows.append((case.case_id, step, rank, candidate))
                        snapshot_rows.append(
                            {
                                "case_id": case.case_id,
                                "step": step,
                                "composition": composition,
                                "latency_us": latency_us,
                                "rank": rank,
                                "candidate": candidate,
                            }
                        )
                else:
                    candidate_rows.append((case.case_id, step, 0, ""))
                    snapshot_rows.append(
                        {
                            "case_id": case.case_id,
                            "step": step,
                            "composition": composition,
                            "latency_us": latency_us,
                            "rank": 0,
                            "candidate": "",
                        }
                    )
            prediction = final_candidates[0] if final_candidates else ""
            final_pairs.append((case.target_text, prediction))
            rank = (
                final_candidates.index(case.target_text) + 1
                if case.target_text in final_candidates
                else None
            )
            final_records.append(
                {
                    "case_id": case.case_id,
                    "domain": case.domain,
                    "input_mode": case.input_mode,
                    "composition": buffer.text,
                    "gold": case.target_text,
                    "prediction": prediction,
                    "rank": rank,
                    "candidates": final_candidates,
                }
            )
    finally:
        if session_id:
            rime.destroy_session(session_id)
        rime.finalize()

    args.out.mkdir(parents=True, exist_ok=True)
    snapshots_path = args.out / "snapshots.tsv"
    with snapshots_path.open("w", encoding="utf-8", newline="") as output:
        writer = csv.DictWriter(
            output,
            delimiter="\t",
            lineterminator="\n",
            fieldnames=(
                "case_id",
                "step",
                "composition",
                "latency_us",
                "rank",
                "candidate",
            ),
        )
        writer.writeheader()
        writer.writerows(snapshot_rows)

    final_path = args.out / "final-candidates.tsv"
    with final_path.open("w", encoding="utf-8", newline="") as output:
        writer = csv.DictWriter(
            output,
            delimiter="\t",
            lineterminator="\n",
            fieldnames=(
                "case_id",
                "domain",
                "input_mode",
                "composition",
                "gold",
                "prediction",
                "rank",
                "candidates",
            ),
        )
        writer.writeheader()
        for row in final_records:
            writer.writerow(
                {
                    **row,
                    "rank": row["rank"] or "",
                    "candidates": "|".join(row["candidates"]),
                }
            )

    exact = sum(gold == prediction for gold, prediction in final_pairs)
    manifest = {
        "schema": "cnime-rime-keystroke-adapter-v1",
        "vendor": args.vendor,
        "schema_id": schema_id,
        "round": args.round,
        "cases": len(cases),
        "candidate_width": args.candidate_width,
        "warmup_cases": len(warmup),
        "learning_enabled": False,
        "cloud_enabled": False,
        "network_used_during_decode": False,
        "measurement_boundary": "in_process_python_ctypes_librime_set_input_and_get_context",
        "initialize_seconds": initialize_seconds,
        "source": {
            "schema_compare": str(schema_compare),
            "schema_compare_revision": git_revision(schema_compare.parent),
            "vendor_dir": str(user_dir),
            "vendor_revision": args.vendor_revision or git_revision(user_dir),
            "vendor_source_bytes": tree_bytes(user_dir, include_build=False),
            "vendor_compiled_bytes": tree_bytes(user_dir, include_build=True),
            "rime_library": str(dll_path),
            "rime_library_sha256": dll_sha256,
            "cases": str(cases_path),
            "cases_sha256": sha256_file(cases_path),
        },
        "preparation": preparation,
        "quality": {
            "sentence_exact": exact / len(cases),
            "character_accuracy": character_accuracy(final_pairs),
        },
        "latency_us": {
            "p50": percentile(latencies, 0.50),
            "p95": percentile(latencies, 0.95),
            "p99": percentile(latencies, 0.99),
        },
        "candidate_fingerprint_sha256": candidate_fingerprint(candidate_rows),
        "outputs": {
            "snapshots": str(snapshots_path.resolve()),
            "snapshots_sha256": sha256_file(snapshots_path),
            "final_candidates": str(final_path.resolve()),
            "final_candidates_sha256": sha256_file(final_path),
        },
    }
    write_json(args.out / "adapter-manifest.json", manifest)
    print(json.dumps(manifest, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
