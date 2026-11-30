#!/usr/bin/env python3
"""Generate locked aligned baseline/hybrid candidates on validation."""

from __future__ import annotations

import argparse
import hashlib
import json
import platform
import sys
import time
from pathlib import Path

import torch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import load_gold, sha256_file, stable_hash
from cnime_train.r6_aligned import AlignedCandidateGenerator


def write_json(path: Path, value: dict[str, object]) -> None:
    path.write_text(
        json.dumps(value, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--vocab", type=Path, required=True)
    parser.add_argument("--causal-index", type=Path, required=True)
    parser.add_argument("--fivegram-model", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--maximum-cases", type=int, default=64)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--threads", type=int, default=12)
    parser.add_argument(
        "--device", choices=("auto", "cpu", "cuda"), default="auto"
    )
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    if min(args.maximum_cases, args.batch_size, args.threads) <= 0:
        parser.error("aligned generation bounds must be positive")
    cases = sorted(
        load_gold(args.cases),
        key=lambda case: (
            stable_hash(str(case["case_id"])),
            str(case["case_id"]),
        ),
    )[: args.maximum_cases]
    if {str(case["split"]) for case in cases} != {"validation"}:
        parser.error("aligned preflight accepts validation only")
    device = (
        "cuda"
        if args.device == "auto" and torch.cuda.is_available()
        else args.device
    )
    if device == "auto":
        device = "cpu"
    if device == "cuda" and not torch.cuda.is_available():
        parser.error("CUDA aligned generation requested but unavailable")
    torch.set_num_threads(args.threads)
    generator = AlignedCandidateGenerator.load(
        model=args.model,
        config=args.config,
        vocabulary=args.vocab,
        causal_index=args.causal_index,
        fivegram_model=args.fivegram_model,
        device=device,
    )
    args.out.mkdir(parents=True)
    output = args.out / "cases.jsonl"
    digest = hashlib.sha256()
    started = time.perf_counter()
    rows = 0
    with output.open("w", encoding="utf-8", newline="\n") as sink:
        for start in range(0, len(cases), args.batch_size):
            generated = generator.generate_batch(
                cases[start : start + args.batch_size]
            )
            for row in generated:
                encoded = (
                    json.dumps(
                        row,
                        ensure_ascii=False,
                        separators=(",", ":"),
                    )
                    + "\n"
                )
                sink.write(encoded)
                digest.update(encoded.encode())
                rows += 1
            print(f"aligned-validation={rows}/{len(cases)}", flush=True)
    elapsed = time.perf_counter() - started
    manifest = {
        "schema": "cnime-nextword-r6-aligned-generation-v1",
        "milestone": "M0.8/Q1.5-R6-04",
        "split": "validation",
        "configuration_locked": True,
        "test_read": False,
        "r5_frozen_read": False,
        "r6_frozen_read": False,
        "cases": rows,
        "batch_size": args.batch_size,
        "device": device,
        "device_name": (
            torch.cuda.get_device_name(0) if device == "cuda" else None
        ),
        "runtime": {
            "python": platform.python_version(),
            "torch": torch.__version__,
            "torch_cuda": torch.version.cuda,
            "cuda_available": torch.cuda.is_available(),
        },
        "elapsed_seconds": elapsed,
        "cases_per_second": rows / max(elapsed, 1e-9),
        "candidate_config": generator.config(),
        "output": {
            "path": str(output.resolve()),
            "bytes": output.stat().st_size,
            "sha256": sha256_file(output),
            "stream_sha256": digest.hexdigest(),
        },
        "inputs": {
            name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
            for name, path in (
                ("model", args.model),
                ("config", args.config),
                ("vocab", args.vocab),
                ("causal_index", args.causal_index),
                ("cases", args.cases),
            )
        },
        "fivegram_model": str(args.fivegram_model.resolve()),
    }
    write_json(args.out / "manifest.json", manifest)
    print(json.dumps(manifest, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
