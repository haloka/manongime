#!/usr/bin/env python3
"""Benchmark the offline hybrid generator and enforce resource evidence gates."""

from __future__ import annotations

import argparse
import ctypes
import json
import statistics
import sys
import time
from pathlib import Path

import torch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.autoregressive_retrieval import (
    CausalAutoregressiveRetriever,
    HybridAutoregressiveRetriever,
)
from cnime_train.fivegram import FiveGramModel
from cnime_train.phrase_retrieval import load_gold


class ProcessMemoryCounters(ctypes.Structure):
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
    ]


def working_set_bytes() -> int:
    counters = ProcessMemoryCounters()
    counters.cb = ctypes.sizeof(counters)
    get_current_process = ctypes.windll.kernel32.GetCurrentProcess
    get_current_process.restype = ctypes.c_void_p
    get_memory_info = ctypes.windll.psapi.GetProcessMemoryInfo
    get_memory_info.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(ProcessMemoryCounters),
        ctypes.c_ulong,
    ]
    get_memory_info.restype = ctypes.c_int
    if not get_memory_info(get_current_process(), ctypes.byref(counters), counters.cb):
        raise OSError("GetProcessMemoryInfo failed")
    return int(counters.WorkingSetSize)


def percentile(values: list[float], fraction: float) -> float:
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, int(len(ordered) * fraction)))
    return ordered[index]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--vocab", type=Path, required=True)
    parser.add_argument("--causal-index", type=Path, required=True)
    parser.add_argument("--fivegram-model", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--queries", type=int, default=200)
    parser.add_argument("--warmup-queries", type=int, default=20)
    parser.add_argument("--first-width", type=int, default=48)
    parser.add_argument("--beam-width", type=int, default=16)
    parser.add_argument("--branch-width", type=int, default=16)
    parser.add_argument("--source-width", type=int, default=32)
    parser.add_argument("--neural-weight", type=float, default=0.55)
    parser.add_argument("--fivegram-weight", type=float, default=0.45)
    parser.add_argument("--overlap-bonus", type=float, default=0.1)
    parser.add_argument("--order-weight", type=float, default=1.5)
    args = parser.parse_args()
    if (
        min(
            args.queries,
            args.warmup_queries,
            args.first_width,
            args.beam_width,
            args.branch_width,
            args.source_width,
        )
        <= 0
    ):
        parser.error("positive benchmark bounds are required")
    if (
        not 0.0 <= args.neural_weight <= 1.0
        or not 0.0 <= args.fivegram_weight <= 1.0
        or args.neural_weight + args.fivegram_weight <= 0.0
        or not 0.0 <= args.overlap_bonus <= 1.0
        or args.order_weight <= 0.0
    ):
        parser.error("invalid hybrid benchmark weights")
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    torch.set_num_threads(1)
    before = working_set_bytes()
    load_started = time.perf_counter()
    neural = CausalAutoregressiveRetriever.load(
        args.model,
        args.config,
        args.vocab,
        args.causal_index,
        device="cpu",
    )
    fivegram = FiveGramModel.load(args.fivegram_model, order_weight=args.order_weight)
    hybrid = HybridAutoregressiveRetriever(
        neural,
        fivegram,
        neural_weight=args.neural_weight,
        fivegram_weight=args.fivegram_weight,
        overlap_bonus=args.overlap_bonus,
    )
    cases = load_gold(args.cases)[: args.queries]
    load_seconds = time.perf_counter() - load_started
    after_load = working_set_bytes()

    def query(case: dict[str, object]) -> float:
        started = time.perf_counter_ns()
        hybrid.generate_batch(
            [case["context_tokens"]],  # type: ignore[list-item]
            [str(case["domain"])],
            first_width=args.first_width,
            beam_width=args.beam_width,
            branch_width=args.branch_width,
            source_width=args.source_width,
        )
        return (time.perf_counter_ns() - started) / 1_000_000

    for case in cases[: min(args.warmup_queries, len(cases))]:
        query(case)
    started = time.perf_counter()
    latencies = [query(case) for case in cases]
    elapsed = time.perf_counter() - started
    after_queries = working_set_bytes()
    model_assets = [
        args.model,
        args.config,
        args.vocab,
        args.causal_index,
        args.fivegram_model / "model.json",
        *sorted(args.fivegram_model.glob("order-*.bin")),
    ]
    artifact_bytes = sum(path.stat().st_size for path in model_assets)
    active_delta = max(after_load, after_queries) - before
    p95 = percentile(latencies, 0.95)
    p99 = percentile(latencies, 0.99)
    report = {
        "schema": "cnime-nextword-hybrid-benchmark-v1",
        "platform": "Windows",
        "device": "cpu",
        "threads": 1,
        "queries": len(cases),
        "warmup_queries": min(args.warmup_queries, len(cases)),
        "load_seconds": load_seconds,
        "generation": {
            "first_width": args.first_width,
            "beam_width": args.beam_width,
            "branch_width": args.branch_width,
            "source_width": args.source_width,
            "neural_weight": args.neural_weight,
            "fivegram_weight": args.fivegram_weight,
            "overlap_bonus": args.overlap_bonus,
            "order_weight": args.order_weight,
        },
        "latency_ms": {
            "median": statistics.median(latencies),
            "p95": p95,
            "p99": p99,
            "maximum": max(latencies),
        },
        "throughput_queries_per_second": len(cases) / max(elapsed, 1e-9),
        "working_set_bytes": {
            "before_load": before,
            "after_load": after_load,
            "after_queries": after_queries,
            "active_delta": active_delta,
        },
        "artifact_bytes": artifact_bytes,
        "gates": {
            "artifact_preferred_100_mib": artifact_bytes <= 100 * 1024**2,
            "artifact_hard_160_mib": artifact_bytes <= 160 * 1024**2,
            "active_memory_320_mib": active_delta <= 320 * 1024**2,
            "single_thread_p95_60_ms": p95 <= 60.0,
            "drop_deadline_100_ms": p99 <= 100.0,
        },
        "scope": (
            "offline Python/PyTorch prototype; training sidecar excluded; "
            "no product IPC or host interaction"
        ),
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
