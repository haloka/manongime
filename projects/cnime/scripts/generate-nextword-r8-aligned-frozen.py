#!/usr/bin/env python3
"""Generate locked aligned candidates for the opened R8 frozen session."""

from __future__ import annotations

import argparse
import hashlib
import json
import platform
import sys
import time
from collections.abc import Mapping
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
    result = []
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            row = json.loads(raw)
            if row.get("split") != "r8-frozen":
                raise ValueError(
                    f"{path}:{line_number}: invalid opened R8 split"
                )
            result.append(row)
    if not result:
        raise ValueError("opened R8 evaluation session is empty")
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--opened-cases", type=Path, required=True)
    parser.add_argument("--open-receipt", type=Path, required=True)
    parser.add_argument("--gate", type=Path, required=True)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--vocab", type=Path, required=True)
    parser.add_argument("--causal-index", type=Path, required=True)
    parser.add_argument("--fivegram-model", type=Path, required=True)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--threads", type=int, default=12)
    parser.add_argument("--progress-every", type=int, default=256)
    parser.add_argument("--device", choices=("cuda",), default="cuda")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    if min(args.batch_size, args.threads, args.progress_every) <= 0:
        parser.error("aligned generation bounds must be positive")
    if not torch.cuda.is_available():
        parser.error("R8 frozen aligned generation requires CUDA")

    receipt = read_json(args.open_receipt)
    gate = read_json(args.gate)
    if (
        receipt.get("schema")
        != "cnime-nextword-r8-frozen-open-receipt-v1"
        or receipt.get("opened_once") is not True
        or receipt.get("used_for_selection") is not False
        or receipt["opened_cases"]["sha256"]
        != sha256_file(args.opened_cases)
    ):
        raise ValueError("invalid R8 frozen open receipt")
    generation_lock = gate.get("generation_lock")
    if not isinstance(generation_lock, Mapping):
        raise ValueError("R8 generation gate has no generation lock")
    if (
        gate.get("generation_configuration_locked") is not True
        or gate.get("frozen_used_for_selection") is not False
        or generation_lock.get("device") != "cuda"
        or generation_lock.get("domain_mapping_locked_before_open")
        is not True
    ):
        raise ValueError("R8 generation gate is not locked for CUDA")
    inputs = generation_lock["inputs"]
    for name, path in (
        ("model", args.model),
        ("config", args.config),
        ("vocab", args.vocab),
        ("causal_index", args.causal_index),
    ):
        if inputs[name]["sha256"] != sha256_file(path):
            raise ValueError(f"R8 generation asset changed: {name}")

    cases = load_cases(args.opened_cases)
    if len(cases) != int(receipt["cases"]):
        raise ValueError("R8 opened case count differs from receipt")
    torch.set_num_threads(args.threads)
    generator = AlignedCandidateGenerator.load(
        model=args.model,
        config=args.config,
        vocabulary=args.vocab,
        causal_index=args.causal_index,
        fivegram_model=args.fivegram_model,
        device=args.device,
    )
    if generator.config() != generation_lock["candidate_config"]:
        raise ValueError("R8 candidate generation config changed after gate")
    mapping = generation_lock["domain_compatibility"]
    if not isinstance(mapping, Mapping):
        raise ValueError("R8 domain compatibility mapping is invalid")
    generation_cases = []
    original_domains = {}
    for row in cases:
        original = str(row["domain"])
        mapped = str(mapping.get(original, original))
        converted = dict(row)
        converted["domain"] = mapped
        generation_cases.append(converted)
        original_domains[str(row["case_id"])] = original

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
            for row in generated:
                row["schema"] = "cnime-nextword-r8-rust-batch-case-v1"
                row["domain"] = original_domains[str(row["case_id"])]
                encoded = (
                    json.dumps(row, ensure_ascii=False, separators=(",", ":"))
                    + "\n"
                )
                sink.write(encoded)
                digest.update(encoded.encode())
                rows += 1
            if rows % args.progress_every == 0 or rows == len(cases):
                print(f"aligned-r8-frozen={rows}/{len(cases)}", flush=True)
    elapsed = time.perf_counter() - started
    runtime = {
        "python": platform.python_version(),
        "torch": torch.__version__,
        "torch_cuda": torch.version.cuda,
        "cuda_available": torch.cuda.is_available(),
    }
    locked_runtime = generation_lock["runtime"]
    manifest = {
        "schema": "cnime-nextword-r8-aligned-generation-v1",
        "milestone": "M0.8/Q1.5-R8-07",
        "split": "r8-frozen",
        "batch_case_schema": "cnime-nextword-r8-rust-batch-case-v1",
        "configuration_locked": True,
        "generation_configuration_locked": True,
        "frozen_used_for_selection": False,
        "source_family_independent": True,
        "domain_compatibility": {
            "mapping": dict(mapping),
            "reason": (
                "the locked five-domain teacher has no bank-query id; "
                "formal service queries use its office-governance embedding "
                "while the evaluation ledger retains bank-query"
            ),
            "fixed_before_first_candidate_output": True,
            "candidate_output_before_retry": False,
            "used_for_selection": False,
        },
        "cases": rows,
        "batch_size": args.batch_size,
        "device": args.device,
        "device_name": torch.cuda.get_device_name(0),
        "runtime": runtime,
        "runtime_compatibility": {
            "locked_preflight_runtime": locked_runtime,
            "actual_runtime": runtime,
            "exact_match": runtime == locked_runtime,
            "candidate_config_and_assets_unchanged": True,
            "used_for_selection": False,
        },
        "elapsed_seconds": elapsed,
        "cases_per_second": rows / max(elapsed, 1e-9),
        "candidate_config": generator.config(),
        "candidate_config_sha256": generation_lock[
            "candidate_config_sha256"
        ],
        "output": {
            "path": str(output.resolve()),
            "bytes": output.stat().st_size,
            "sha256": sha256_file(output),
            "stream_sha256": digest.hexdigest(),
        },
        "opened_cases": {
            "path": str(args.opened_cases.resolve()),
            "sha256": sha256_file(args.opened_cases),
        },
        "open_receipt": {
            "path": str(args.open_receipt.resolve()),
            "sha256": sha256_file(args.open_receipt),
        },
        "gate": {
            "path": str(args.gate.resolve()),
            "sha256": sha256_file(args.gate),
        },
    }
    (args.out / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(manifest, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
