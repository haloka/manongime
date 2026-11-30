from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import math
import os
import platform
import random
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import onnxruntime as ort


INPUT_NAMES = [
    "context_ids",
    "context_lengths",
    "pinyin_ids",
    "pinyin_lengths",
    "candidate_ids",
    "candidate_lengths",
    "base_features",
    "candidate_mask",
]


@dataclass(frozen=True)
class PreparedCase:
    case_id: str
    domain: str
    target_index: int
    candidate_terms: tuple[str, ...]
    feeds: dict[str, np.ndarray]


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Benchmark a CNIME ONNX ranker on Windows CPU")
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--model-dir", type=Path, required=True)
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--policy", type=Path)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--threads", type=int, default=2)
    parser.add_argument("--warmup", type=int, default=100)
    parser.add_argument("--iterations", type=int, default=1000)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--cold-runs", type=int, default=3)
    parser.add_argument(
        "--max-cases",
        type=int,
        default=0,
        help="bound decoded test fixtures; zero reads every test case",
    )
    parser.add_argument("--seed", type=int, default=20260722)
    parser.add_argument("--worker", action="store_true")
    return parser.parse_args()


def load_json(path: Path) -> dict[str, object]:
    return json.loads(path.read_text(encoding="utf-8"))


def prepare_cases(
    model_dir: Path, data: Path, max_cases: int = 0
) -> list[PreparedCase]:
    if max_cases < 0:
        raise ValueError("max-cases must be non-negative")
    config = load_json(model_dir / "config.json")
    vocab = load_json(model_dir / "vocab.json")
    chars = {str(key): int(value) for key, value in vocab["chars"].items()}
    pinyin_vocab = {str(key): int(value) for key, value in vocab["pinyin"].items()}
    unknown_char = chars["<unk>"]
    unknown_pinyin = pinyin_vocab["<unk>"]
    bos_char = chars["<bos>"]
    maximum_context = int(config["max_context"])
    maximum_pinyin = int(config["max_pinyin"])
    maximum_candidate_chars = int(config["max_candidate_chars"])
    maximum_candidates = int(config["max_candidates"])
    base_feature_dim = int(config.get("base_feature_dim", 2))
    raw_cases = []
    with data.open("r", encoding="utf-8") as handle:
        for raw_line in handle:
            if raw_line.strip():
                value = json.loads(raw_line)
                if value["split"] == "test":
                    raw_cases.append(value)
                    if max_cases and len(raw_cases) >= max_cases:
                        break
    if not raw_cases:
        with data.open("r", encoding="utf-8") as handle:
            for line in handle:
                if line.strip():
                    raw_cases.append(json.loads(line))
                    if max_cases and len(raw_cases) >= max_cases:
                        break
    prepared = []
    for case in raw_cases:
        candidates = case["candidates"][:maximum_candidates]
        terms = tuple(str(candidate["term"]) for candidate in candidates)
        if case["target"] not in terms:
            raise ValueError(f"case {case['case_id']}: target outside model candidate limit")
        context_values = list(str(case["context"]))[-maximum_context:] or ["<bos>"]
        context_ids = np.asarray(
            [[chars.get(value, unknown_char) if value != "<bos>" else bos_char for value in context_values]],
            dtype=np.int64,
        )
        pinyin_values = str(case["pinyin"]).split()[:maximum_pinyin] or ["<bos>"]
        pinyin_ids = np.asarray(
            [[pinyin_vocab.get(value, unknown_pinyin) for value in pinyin_values]],
            dtype=np.int64,
        )
        maximum_chars = max(
            1,
            min(
                maximum_candidate_chars,
                max(len(str(candidate["term"])) for candidate in candidates),
            ),
        )
        candidate_ids = np.zeros((1, len(candidates), maximum_chars), dtype=np.int64)
        candidate_lengths = np.ones((1, len(candidates)), dtype=np.int64)
        base_features = np.zeros(
            (1, len(candidates), base_feature_dim), dtype=np.float32
        )
        candidate_mask = np.ones((1, len(candidates)), dtype=np.bool_)
        for index, candidate in enumerate(candidates):
            values = list(str(candidate["term"]))[:maximum_candidate_chars] or ["<unk>"]
            candidate_lengths[0, index] = len(values)
            candidate_ids[0, index, : len(values)] = [
                chars.get(value, unknown_char) for value in values
            ]
            base_features[0, index, 0] = math.log1p(float(candidate["base_weight"]))
            base_features[0, index, 1] = 1.0 / (index + 1)
            if base_feature_dim == 9:
                base_features[0, index, 2:7] = np.asarray(
                    candidate.get("ngram_scores", [0.0] * 5), dtype=np.float32
                )
                base_features[0, index, 7] = (
                    int(candidate.get("token_count", 1)) / 3.0
                )
                base_features[0, index, 8] = (
                    len(values) / maximum_candidate_chars
                )
        feeds = dict(
            zip(
                INPUT_NAMES,
                [
                    context_ids,
                    np.asarray([len(context_values)], dtype=np.int64),
                    pinyin_ids,
                    np.asarray([len(pinyin_values)], dtype=np.int64),
                    candidate_ids,
                    candidate_lengths,
                    base_features,
                    candidate_mask,
                ],
            )
        )
        prepared.append(
            PreparedCase(
                case_id=str(case["case_id"]),
                domain=str(case["domain"]),
                target_index=terms.index(str(case["target"])),
                candidate_terms=terms,
                feeds=feeds,
            )
        )
    if not prepared:
        raise ValueError("benchmark dataset contains no cases")
    return prepared


def session_options(threads: int) -> ort.SessionOptions:
    options = ort.SessionOptions()
    options.intra_op_num_threads = threads
    options.inter_op_num_threads = 1
    options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return options


def create_session(model: Path, threads: int) -> ort.InferenceSession:
    return ort.InferenceSession(
        str(model),
        sess_options=session_options(threads),
        providers=["CPUExecutionProvider"],
    )


def worker(args: argparse.Namespace) -> None:
    cases = prepare_cases(args.model_dir, args.data, args.max_cases)
    before = process_memory()
    started = time.perf_counter_ns()
    session = create_session(args.model, args.threads)
    session_ms = (time.perf_counter_ns() - started) / 1_000_000.0
    first_started = time.perf_counter_ns()
    output = session.run(["scores"], cases[0].feeds)[0]
    first_ms = (time.perf_counter_ns() - first_started) / 1_000_000.0
    if output.shape != (1, len(cases[0].candidate_terms)) or not np.isfinite(output).all():
        raise RuntimeError("worker inference returned invalid scores")
    print(
        json.dumps(
            {
                "session_ms": session_ms,
                "first_inference_ms": first_ms,
                "memory_before": before,
                "memory_after": process_memory(),
            },
            ensure_ascii=False,
        )
    )


def benchmark(args: argparse.Namespace) -> dict[str, object]:
    if args.threads <= 0 or args.threads > 64:
        raise ValueError("threads must be between 1 and 64")
    if min(
        args.warmup,
        args.iterations,
        args.rounds,
        args.cold_runs,
        args.max_cases,
    ) < 0:
        raise ValueError("benchmark counts must be non-negative")
    if args.iterations == 0 or args.rounds == 0:
        raise ValueError("iterations and rounds must be positive")
    policy = read_policy(args.policy) if args.policy else default_policy()
    cases = prepare_cases(args.model_dir, args.data, args.max_cases)
    cold_runs = run_cold_workers(args)
    memory_before = process_memory()
    load_started = time.perf_counter_ns()
    session = create_session(args.model, args.threads)
    session_load_ms = (time.perf_counter_ns() - load_started) / 1_000_000.0
    memory_after_load = process_memory()
    for index in range(args.warmup):
        case = cases[index % len(cases)]
        output = session.run(["scores"], case.feeds)[0]
        validate_output(case, output)
    memory_after_warmup = process_memory()

    rng = random.Random(args.seed)
    latencies: list[float] = []
    raw_rows: list[tuple[int, int, str, str, float, bool, bool]] = []
    correct = 0
    requests = 0
    timed_out = 0
    process_cpu_started = time.process_time_ns()
    for round_index in range(args.rounds):
        order = list(range(len(cases)))
        rng.shuffle(order)
        for iteration in range(args.iterations):
            case = cases[order[iteration % len(order)]]
            started = time.perf_counter_ns()
            output = session.run(["scores"], case.feeds)[0]
            elapsed = (time.perf_counter_ns() - started) / 1_000_000.0
            predicted = validate_output(case, output)
            matched = predicted == case.target_index
            timeout = elapsed > policy["rerank_deadline_ms"]
            correct += int(matched)
            timed_out += int(timeout)
            requests += 1
            latencies.append(elapsed)
            raw_rows.append(
                (
                    round_index + 1,
                    iteration + 1,
                    case.case_id,
                    case.domain,
                    elapsed,
                    matched,
                    timeout,
                )
            )
    process_cpu_ms = (time.process_time_ns() - process_cpu_started) / 1_000_000.0
    memory_after_benchmark = process_memory()
    latency_p50 = percentile(latencies, 0.50)
    latency_p95 = percentile(latencies, 0.95)
    latency_p99 = percentile(latencies, 0.99)
    cold_process_values = [item["process_ms"] for item in cold_runs]
    cold_p95 = percentile(cold_process_values, 0.95) if cold_process_values else 0.0
    active_working_set = max(
        snapshot.get("working_set_bytes", 0)
        for snapshot in [memory_after_load, memory_after_warmup, memory_after_benchmark]
    )
    gates = {
        "threads": {
            "value": args.threads,
            "limit": policy["model_threads_max"],
            "pass": args.threads <= policy["model_threads_max"],
        },
        "model_file_mib": {
            "value": args.model.stat().st_size / 1024 / 1024,
            "limit": policy["base_model_file_mib_hard"],
            "pass": args.model.stat().st_size
            <= policy["base_model_file_mib_hard"] * 1024 * 1024,
        },
        "rerank_p95_ms": {
            "value": latency_p95,
            "limit": policy["rerank_p95_ms"],
            "pass": latency_p95 <= policy["rerank_p95_ms"],
        },
        "timeout_rate": {
            "value": timed_out / requests,
            "limit": 0.005,
            "pass": timed_out / requests < 0.005,
        },
        "python_harness_active_working_set_mib": {
            "value": active_working_set / 1024 / 1024,
            "limit": policy["model_host_active_mib_hard"],
            "pass": active_working_set
            <= policy["model_host_active_mib_hard"] * 1024 * 1024,
        },
        "python_process_cold_p95_ms": {
            "value": cold_p95,
            "limit": 1200.0,
            "pass": cold_p95 <= 1200.0 if cold_runs else None,
        },
    }
    success = all(item["pass"] is not False for item in gates.values())
    report = {
        "schema_version": 1,
        "success": success,
        "measurement_scope": (
            "Python ONNX Runtime CPU harness; valid for model screening only, "
            "not a substitute for the future Rust model host or Low/Target release machines."
        ),
        "model": {
            "path": str(args.model.resolve()),
            "bytes": args.model.stat().st_size,
            "sha256": sha256_file(args.model),
            "architecture": load_json(args.model_dir / "config.json")["architecture"],
        },
        "runtime": {
            "onnxruntime": ort.__version__,
            "providers": session.get_providers(),
            "threads": args.threads,
            "execution_mode": "sequential",
            "graph_optimization": "all",
        },
        "protocol": {
            "cases": len(cases),
            "warmup": args.warmup,
            "iterations_per_round": args.iterations,
            "rounds": args.rounds,
            "requests": requests,
            "cold_process_runs": args.cold_runs,
        },
        "latency_ms": {
            "p50": latency_p50,
            "p95": latency_p95,
            "p99": latency_p99,
            "max": max(latencies),
            "mean": sum(latencies) / len(latencies),
            "session_load": session_load_ms,
            "python_process_cold_p50": percentile(cold_process_values, 0.50)
            if cold_process_values
            else None,
            "python_process_cold_p95": cold_p95 if cold_process_values else None,
        },
        "correctness": {
            "finite_and_shape_valid": True,
            "fixture_top1": correct / requests,
            "matched": correct,
            "requests": requests,
            "timeout_count": timed_out,
            "timeout_rate": timed_out / requests,
        },
        "cpu": {
            "process_cpu_ms": process_cpu_ms,
            "cpu_ms_per_request": process_cpu_ms / requests,
        },
        "memory": {
            "before_session": memory_before,
            "after_session_load": memory_after_load,
            "after_warmup": memory_after_warmup,
            "after_benchmark": memory_after_benchmark,
        },
        "cold_runs": cold_runs,
        "hardware": hardware_snapshot(),
        "gates": gates,
        "unmeasured_release_requirements": [
            "Low and Target physical machines",
            "Rust model host process overhead",
            "TIP plus IPC end-to-end latency",
            "five-minute idle CPU",
            "24-hour soak and leak trend",
            "temperature and power mode",
        ],
    }
    if args.out is None:
        raise ValueError("--out is required outside worker mode")
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "model-benchmark.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    write_raw(args.out / "latencies.tsv", raw_rows)
    return report


def validate_output(case: PreparedCase, output: np.ndarray) -> int:
    expected_shape = (1, len(case.candidate_terms))
    if output.shape != expected_shape or not np.isfinite(output).all():
        raise RuntimeError(
            f"case {case.case_id}: invalid output shape/values {output.shape}, expected {expected_shape}"
        )
    return int(output.argmax(axis=1)[0])


def run_cold_workers(args: argparse.Namespace) -> list[dict[str, object]]:
    results = []
    for _ in range(args.cold_runs):
        command = [
            sys.executable,
            "-m",
            "cnime_train.benchmark",
            "--worker",
            "--model",
            str(args.model),
            "--model-dir",
            str(args.model_dir),
            "--data",
            str(args.data),
            "--threads",
            str(args.threads),
            "--max-cases",
            str(args.max_cases),
        ]
        started = time.perf_counter_ns()
        completed = subprocess.run(
            command,
            check=False,
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=30,
        )
        if completed.returncode != 0:
            raise RuntimeError(
                "cold worker failed with exit code "
                f"{completed.returncode}: {completed.stderr.strip()}"
            )
        process_ms = (time.perf_counter_ns() - started) / 1_000_000.0
        lines = [line for line in completed.stdout.splitlines() if line.strip()]
        if not lines:
            raise RuntimeError("cold worker returned no output")
        value = json.loads(lines[-1])
        value["process_ms"] = process_ms
        results.append(value)
    return results


def read_policy(path: Path) -> dict[str, float]:
    policy = default_policy()
    for raw_line in path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        key, separator, raw_value = line.partition("=")
        if not separator:
            raise ValueError(f"invalid policy line: {raw_line}")
        try:
            policy[key.strip()] = float(raw_value.strip())
        except ValueError as error:
            raise ValueError(f"invalid policy value: {raw_line}") from error
    return policy


def default_policy() -> dict[str, float]:
    return {
        "base_model_file_mib_hard": 160.0,
        "model_host_active_mib_hard": 320.0,
        "rerank_p95_ms": 30.0,
        "rerank_deadline_ms": 45.0,
        "model_threads_max": 2.0,
    }


def percentile(values: list[float], fraction: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    index = math.ceil((len(ordered) - 1) * fraction)
    return float(ordered[min(index, len(ordered) - 1)])


def process_memory() -> dict[str, int | None]:
    if os.name != "nt":
        return {
            "working_set_bytes": None,
            "peak_working_set_bytes": None,
            "private_bytes": None,
            "peak_pagefile_bytes": None,
        }

    class ProcessMemoryCountersEx(ctypes.Structure):
        _fields_ = [
            ("cb", ctypes.c_ulong),
            ("PageFaultCount", ctypes.c_ulong),
            ("PeakWorkingSetSize", ctypes.c_size_t),
            ("WorkingSetSize", ctypes.c_size_t),
            ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
            ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
            ("PagefileUsage", ctypes.c_size_t),
            ("PeakPagefileUsage", ctypes.c_size_t),
            ("PrivateUsage", ctypes.c_size_t),
        ]

    counters = ProcessMemoryCountersEx()
    counters.cb = ctypes.sizeof(counters)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    psapi = ctypes.WinDLL("psapi", use_last_error=True)
    kernel32.GetCurrentProcess.restype = ctypes.c_void_p
    psapi.GetProcessMemoryInfo.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(ProcessMemoryCountersEx),
        ctypes.c_ulong,
    ]
    psapi.GetProcessMemoryInfo.restype = ctypes.c_int
    handle = kernel32.GetCurrentProcess()
    success = psapi.GetProcessMemoryInfo(
        handle, ctypes.byref(counters), counters.cb
    )
    if not success:
        raise ctypes.WinError(ctypes.get_last_error())
    return {
        "working_set_bytes": int(counters.WorkingSetSize),
        "peak_working_set_bytes": int(counters.PeakWorkingSetSize),
        "private_bytes": int(counters.PrivateUsage),
        "peak_pagefile_bytes": int(counters.PeakPagefileUsage),
    }


def hardware_snapshot() -> dict[str, object]:
    total_memory = None
    available_memory = None
    if os.name == "nt":
        class MemoryStatusEx(ctypes.Structure):
            _fields_ = [
                ("dwLength", ctypes.c_ulong),
                ("dwMemoryLoad", ctypes.c_ulong),
                ("ullTotalPhys", ctypes.c_ulonglong),
                ("ullAvailPhys", ctypes.c_ulonglong),
                ("ullTotalPageFile", ctypes.c_ulonglong),
                ("ullAvailPageFile", ctypes.c_ulonglong),
                ("ullTotalVirtual", ctypes.c_ulonglong),
                ("ullAvailVirtual", ctypes.c_ulonglong),
                ("ullAvailExtendedVirtual", ctypes.c_ulonglong),
            ]

        status = MemoryStatusEx()
        status.dwLength = ctypes.sizeof(status)
        if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
            total_memory = int(status.ullTotalPhys)
            available_memory = int(status.ullAvailPhys)
    return {
        "platform": platform.platform(),
        "windows_version": platform.version(),
        "machine": platform.machine(),
        "processor": platform.processor(),
        "processor_identifier": os.environ.get("PROCESSOR_IDENTIFIER", ""),
        "logical_processors": os.cpu_count(),
        "total_physical_memory_bytes": total_memory,
        "available_physical_memory_bytes": available_memory,
        "python": sys.version.split()[0],
    }


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_raw(
    path: Path, rows: list[tuple[int, int, str, str, float, bool, bool]]
) -> None:
    with path.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write("round\titeration\tcase_id\tdomain\tlatency_ms\ttop1_match\ttimed_out\n")
        for round_index, iteration, case_id, domain, latency, matched, timeout in rows:
            handle.write(
                f"{round_index}\t{iteration}\t{case_id}\t{domain}\t{latency:.9f}\t"
                f"{str(matched).lower()}\t{str(timeout).lower()}\n"
            )


def main() -> None:
    args = parse_args()
    if args.worker:
        worker(args)
        return
    report = benchmark(args)
    print(
        "benchmarked",
        f"success={report['success']}",
        f"architecture={report['model']['architecture']}",
        f"requests={report['protocol']['requests']}",
        f"p50_ms={report['latency_ms']['p50']:.6f}",
        f"p95_ms={report['latency_ms']['p95']:.6f}",
        f"p99_ms={report['latency_ms']['p99']:.6f}",
        f"top1={report['correctness']['fixture_top1']:.4f}",
    )
    if not report["success"]:
        raise SystemExit(3)


if __name__ == "__main__":
    main()
