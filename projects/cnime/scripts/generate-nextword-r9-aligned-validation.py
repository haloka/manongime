#!/usr/bin/env python3
"""Generate mapped or native aligned candidates for R9 BQ validation."""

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

from cnime_train.phrase_retrieval import sha256_file
from cnime_train.r6_aligned import AlignedCandidateGenerator


def read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def load_cases(path: Path) -> list[dict[str, object]]:
    rows = []
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            row = json.loads(raw)
            if row.get("split") != "r9-validation":
                raise ValueError(
                    f"{path}:{line_number}: invalid R9 validation split"
                )
            rows.append(row)
    if not rows:
        raise ValueError("R9 validation candidate input is empty")
    return rows


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r9/protocol.lock.json",
    )
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--mode", choices=("mapped", "native"), required=True)
    parser.add_argument("--adapter-metrics", type=Path)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--vocab", type=Path, required=True)
    parser.add_argument("--domain-manifest", type=Path, required=True)
    parser.add_argument("--fivegram-model", type=Path, required=True)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--threads", type=int, default=12)
    parser.add_argument("--progress-every", type=int, default=256)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    if min(args.batch_size, args.threads, args.progress_every) <= 0:
        parser.error("R9 generation bounds must be positive")
    if not torch.cuda.is_available():
        parser.error("R9 aligned generation requires CUDA")
    lock = read_json(args.protocol_lock)
    if (
        lock.get("schema")
        != "cnime-nextword-r9-bank-query-protocol-lock-v1"
    ):
        raise ValueError("invalid R9 protocol lock")
    baseline = lock["teacher_baseline"]
    if sha256_file(args.vocab) != baseline["vocabulary"]["sha256"]:
        raise ValueError("R9 aligned vocabulary changed")
    mapping = {}
    if args.mode == "mapped":
        for name, path in (
            ("model", args.model),
            ("config", args.config),
            ("domain_manifest", args.domain_manifest),
        ):
            if sha256_file(path) != baseline[name]["sha256"]:
                raise ValueError(f"R9 mapped {name} changed")
        mapping = {"bank-query": "office-governance"}
        adapter = None
    else:
        if args.adapter_metrics is None:
            parser.error("--adapter-metrics is required for native mode")
        adapter = read_json(args.adapter_metrics)
        if (
            adapter.get("schema")
            != "cnime-nextword-r9-domain-adapter-v1"
            or adapter.get("shared_and_prior_domain_parameter_parity")
            is not True
            or float(adapter["delta"]["recall_at_3"]) < 0.0
            or float(adapter["delta"]["recall_at_64"]) < 0.0
        ):
            raise ValueError("R9 native domain adapter did not pass its gate")
        for name, path in (
            ("model", args.model),
            ("config", args.config),
            ("domains", args.domain_manifest),
        ):
            if (
                sha256_file(path)
                != adapter["outputs"][name]["sha256"]
            ):
                raise ValueError(f"R9 native {name} changed")
    cases = load_cases(args.cases)
    torch.set_num_threads(args.threads)
    generator = AlignedCandidateGenerator.load(
        model=args.model,
        config=args.config,
        vocabulary=args.vocab,
        causal_index=args.domain_manifest,
        fivegram_model=args.fivegram_model,
        device="cuda",
    )
    generation_cases = []
    for case in cases:
        converted = dict(case)
        converted["domain"] = mapping.get(
            str(case["domain"]), str(case["domain"])
        )
        generation_cases.append(converted)
    args.out.mkdir(parents=True)
    output = args.out / "cases.jsonl"
    digest = hashlib.sha256()
    rows = 0
    started = time.perf_counter()
    with output.open("w", encoding="utf-8", newline="\n") as sink:
        for start in range(0, len(generation_cases), args.batch_size):
            generated = generator.generate_batch(
                generation_cases[start : start + args.batch_size]
            )
            for row, original in zip(
                generated,
                cases[start : start + args.batch_size],
                strict=True,
            ):
                row["schema"] = "cnime-nextword-r9-rust-batch-case-v1"
                row["domain"] = original["domain"]
                encoded = (
                    json.dumps(row, ensure_ascii=False, separators=(",", ":"))
                    + "\n"
                )
                sink.write(encoded)
                digest.update(encoded.encode())
                rows += 1
            if rows % args.progress_every == 0 or rows == len(cases):
                print(
                    f"aligned-r9-{args.mode}={rows}/{len(cases)}",
                    flush=True,
                )
    elapsed = time.perf_counter() - started
    manifest = {
        "schema": "cnime-nextword-r9-aligned-validation-v1",
        "milestone": "M0.8/Q1.5-R9-07",
        "split": "r9-validation",
        "mode": args.mode,
        "configuration_locked": True,
        "r8_frozen_read": False,
        "domain_mapping": mapping,
        "native_domain_id": (
            int(lock["teacher_baseline"]["new_domain_id"])
            if args.mode == "native"
            else None
        ),
        "cases": rows,
        "batch_size": args.batch_size,
        "device": "cuda",
        "device_name": torch.cuda.get_device_name(0),
        "runtime": {
            "python": platform.python_version(),
            "torch": torch.__version__,
            "cuda": torch.version.cuda,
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
            name: {
                "path": str(path.resolve()),
                "sha256": sha256_file(path),
            }
            for name, path in (
                ("cases", args.cases),
                ("model", args.model),
                ("config", args.config),
                ("vocab", args.vocab),
                ("domain_manifest", args.domain_manifest),
                ("protocol_lock", args.protocol_lock),
            )
        },
        "adapter_metrics": (
            {
                "path": str(args.adapter_metrics.resolve()),
                "sha256": sha256_file(args.adapter_metrics),
            }
            if args.adapter_metrics
            else None
        ),
    }
    (args.out / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(manifest, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
