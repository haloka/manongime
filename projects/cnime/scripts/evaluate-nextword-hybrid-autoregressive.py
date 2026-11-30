#!/usr/bin/env python3
"""Evaluate per-beam neural plus five-gram generation on a frozen split."""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
import time
from collections import Counter
from pathlib import Path

import torch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.autoregressive_retrieval import (
    CausalAutoregressiveRetriever,
    HybridAutoregressiveRetriever,
)
from cnime_train.fivegram import FiveGramModel
from cnime_train.phrase_retrieval import load_gold, sha256_file


def stable_score(case_id: str, seed: int) -> bytes:
    return hashlib.sha256(f"{seed}\0{case_id}".encode()).digest()


def write_json_atomic(path: Path, value: dict[str, object]) -> None:
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(
        json.dumps(value, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    temporary.replace(path)


def select_stratified(
    cases: list[dict[str, object]], maximum_cases: int, seed: int
) -> list[dict[str, object]]:
    if maximum_cases <= 0 or maximum_cases >= len(cases):
        return cases
    groups: dict[str, list[dict[str, object]]] = {}
    for case in cases:
        groups.setdefault(str(case["domain"]), []).append(case)
    chosen: list[dict[str, object]] = []
    remaining: list[dict[str, object]] = []
    for _, values in sorted(groups.items()):
        values.sort(key=lambda case: stable_score(str(case["case_id"]), seed))
        quota = int(maximum_cases * len(values) / len(cases))
        chosen.extend(values[:quota])
        remaining.extend(values[quota:])
    remaining.sort(key=lambda case: stable_score(str(case["case_id"]), seed))
    chosen.extend(remaining[: maximum_cases - len(chosen)])
    chosen.sort(key=lambda case: str(case["case_id"]))
    return chosen


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--vocab", type=Path, required=True)
    parser.add_argument("--causal-index", type=Path, required=True)
    parser.add_argument("--fivegram-model", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--maximum-cases", type=int, default=2000)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--first-width", type=int, default=48)
    parser.add_argument("--beam-width", type=int, default=16)
    parser.add_argument("--branch-width", type=int, default=16)
    parser.add_argument("--source-width", type=int, default=32)
    parser.add_argument("--neural-weight", type=float, default=0.55)
    parser.add_argument("--fivegram-weight", type=float, default=0.45)
    parser.add_argument("--overlap-bonus", type=float, default=0.1)
    parser.add_argument("--order-weight", type=float, default=1.5)
    parser.add_argument("--threads", type=int, default=12)
    parser.add_argument("--device", choices=("auto", "cpu", "cuda"), default="auto")
    parser.add_argument("--seed", type=int, default=20260727)
    args = parser.parse_args()
    if (
        min(
            args.batch_size,
            args.first_width,
            args.beam_width,
            args.branch_width,
            args.source_width,
            args.threads,
        )
        <= 0
    ):
        parser.error("positive generation bounds are required")
    if args.maximum_cases < 0:
        parser.error("--maximum-cases cannot be negative")
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    torch.set_num_threads(args.threads)
    device = (
        "cuda" if args.device == "auto" and torch.cuda.is_available() else args.device
    )
    if device == "auto":
        device = "cpu"
    if device == "cuda" and not torch.cuda.is_available():
        parser.error("CUDA evaluation requested but CUDA is unavailable")
    cases = select_stratified(load_gold(args.cases), args.maximum_cases, args.seed)
    splits = {str(case["split"]) for case in cases}
    if len(splits) != 1:
        parser.error("candidate generation requires exactly one frozen split")
    split = next(iter(splits))
    neural = CausalAutoregressiveRetriever.load(
        args.model,
        args.config,
        args.vocab,
        args.causal_index,
        device=device,
    )
    fivegram = FiveGramModel.load(args.fivegram_model, order_weight=args.order_weight)
    hybrid = HybridAutoregressiveRetriever(
        neural,
        fivegram,
        neural_weight=args.neural_weight,
        fivegram_weight=args.fivegram_weight,
        overlap_bonus=args.overlap_bonus,
    )
    args.out.mkdir(parents=True)
    candidates_path = args.out / "candidates.jsonl"
    partial_candidates_path = args.out / "candidates.jsonl.partial"
    progress_path = args.out / "progress.json"
    counts = Counter()
    started = time.perf_counter()
    generation_seconds = 0.0
    with partial_candidates_path.open("w", encoding="utf-8", newline="\n") as sink:
        for start in range(0, len(cases), args.batch_size):
            batch = cases[start : start + args.batch_size]
            generation_started = time.perf_counter()
            generated = hybrid.generate_batch(
                [case["context_tokens"] for case in batch],  # type: ignore[list-item]
                [str(case["domain"]) for case in batch],
                first_width=args.first_width,
                beam_width=args.beam_width,
                branch_width=args.branch_width,
                source_width=args.source_width,
            )
            generation_seconds += time.perf_counter() - generation_started
            for case, candidates in zip(batch, generated):
                terms_by_span = {
                    span: {
                        candidate.term
                        for candidate in candidates
                        if candidate.span == span
                    }
                    for span in (1, 2, 3)
                }
                hits = {}
                for name, span in (("one", 1), ("two", 2), ("three", 3)):
                    target = case["gold"][name]  # type: ignore[index]
                    if target is None:
                        continue
                    hit = str(target) in terms_by_span[span]
                    counts[f"{name}_eligible"] += 1
                    counts[f"{name}_hit"] += int(hit)
                    hits[name] = hit
                row = {
                    "schema": "cnime-hybrid-beam-candidates-v1",
                    "case_id": case["case_id"],
                    "split": case["split"],
                    "domain": case["domain"],
                    "context": case["context"],
                    "gold": case["gold"],
                    "hits": hits,
                    "candidates": [candidate.to_dict() for candidate in candidates],
                }
                sink.write(
                    json.dumps(row, ensure_ascii=False, separators=(",", ":")) + "\n"
                )
            completed = min(start + len(batch), len(cases))
            elapsed = time.perf_counter() - started
            write_json_atomic(
                progress_path,
                {
                    "schema": "cnime-nextword-hybrid-progress-v1",
                    "complete": False,
                    "split": split,
                    "completed_cases": completed,
                    "total_cases": len(cases),
                    "completion": completed / len(cases),
                    "wall_seconds": elapsed,
                    "cases_per_second": completed / max(elapsed, 1e-9),
                },
            )
            print(f"hybrid={completed}/{len(cases)}", flush=True)
    wall_seconds = time.perf_counter() - started
    partial_candidates_path.replace(candidates_path)
    spans = {}
    for name in ("one", "two", "three"):
        eligible = counts[f"{name}_eligible"]
        hits = counts[f"{name}_hit"]
        spans[name] = {
            "eligible": eligible,
            "hits": hits,
            "recall": hits / eligible if eligible else 0.0,
        }
    metrics = {
        "schema": "cnime-nextword-hybrid-beam-evaluation-v1",
        "heldout_used_for_training": False,
        "cases": len(cases),
        "split": split,
        "spans": spans,
        "generation": {
            "fusion_stage": "inside-each-beam-expansion",
            "first_width": args.first_width,
            "beam_width": args.beam_width,
            "branch_width": args.branch_width,
            "source_width": args.source_width,
            "neural_weight": args.neural_weight,
            "fivegram_weight": args.fivegram_weight,
            "overlap_bonus": args.overlap_bonus,
            "order_weight": args.order_weight,
        },
        "runtime": {
            "seconds": generation_seconds,
            "wall_seconds": wall_seconds,
            "cases_per_second": len(cases) / max(generation_seconds, 1e-9),
            "device": device,
            "device_name": (
                torch.cuda.get_device_name(0) if device == "cuda" else None
            ),
        },
        "inputs": {
            "model": {
                "path": str(args.model.resolve()),
                "sha256": sha256_file(args.model),
            },
            "config": {
                "path": str(args.config.resolve()),
                "sha256": sha256_file(args.config),
            },
            "vocabulary": {
                "path": str(args.vocab.resolve()),
                "sha256": sha256_file(args.vocab),
            },
            "causal_index": {
                "path": str(args.causal_index.resolve()),
                "sha256": sha256_file(args.causal_index),
            },
            "fivegram_model": str(args.fivegram_model.resolve()),
            "cases": {
                "path": str(args.cases.resolve()),
                "sha256": sha256_file(args.cases),
            },
        },
        "candidates": {
            "path": str(candidates_path.resolve()),
            "bytes": candidates_path.stat().st_size,
            "sha256": sha256_file(candidates_path),
        },
    }
    (args.out / "metrics.json").write_text(
        json.dumps(metrics, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    write_json_atomic(
        progress_path,
        {
            "schema": "cnime-nextword-hybrid-progress-v1",
            "complete": True,
            "split": split,
            "completed_cases": len(cases),
            "total_cases": len(cases),
            "completion": 1.0,
            "wall_seconds": wall_seconds,
            "cases_per_second": len(cases) / max(wall_seconds, 1e-9),
        },
    )
    print(json.dumps(metrics, ensure_ascii=False), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
