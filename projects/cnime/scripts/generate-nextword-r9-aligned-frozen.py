#!/usr/bin/env python3
"""Generate locked aligned candidates for the opened R9 frozen session."""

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


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--opened-cases", type=Path, required=True)
    parser.add_argument("--open-receipt", type=Path, required=True)
    parser.add_argument("--gate", type=Path, required=True)
    parser.add_argument(
        "--validation-generation", type=Path, required=True
    )
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--vocab", type=Path, required=True)
    parser.add_argument("--domains", type=Path, required=True)
    parser.add_argument("--fivegram-model", type=Path, required=True)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--threads", type=int, default=12)
    parser.add_argument("--progress-every", type=int, default=256)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    if min(args.batch_size, args.threads, args.progress_every) <= 0:
        parser.error("aligned generation bounds must be positive")
    if not torch.cuda.is_available():
        parser.error("R9 frozen aligned generation requires CUDA")

    receipt = read_json(args.open_receipt)
    gate = read_json(args.gate)
    validation_generation = read_json(args.validation_generation)
    if (
        receipt.get("schema")
        != "cnime-nextword-r9-frozen-open-receipt-v1"
        or receipt.get("opened_once") is not True
        or receipt.get("used_for_selection") is not False
        or receipt["opened_cases"]["sha256"]
        != sha256_file(args.opened_cases)
    ):
        raise ValueError("invalid R9 frozen open receipt")
    generation = gate.get("generation_lock")
    if (
        not isinstance(generation, Mapping)
        or gate.get("generation_configuration_locked") is not True
        or gate.get("bank_specific_retrieval_scoped") is not True
        or generation.get("mapping_locked_before_open") is not True
        or generation.get("retrieval_domain_mapping") != {}
    ):
        raise ValueError("R9 frozen generation gate is not locked")
    for name, path in (
        ("model", args.model),
        ("config", args.config),
        ("vocabulary", args.vocab),
        ("domains", args.domains),
    ):
        if generation[name]["sha256"] != sha256_file(path):
            raise ValueError(f"R9 frozen generation asset changed: {name}")
    if (
        validation_generation.get("schema")
        != "cnime-nextword-r9-aligned-validation-v1"
        or validation_generation.get("mode") != "native"
        or validation_generation.get("configuration_locked") is not True
    ):
        raise ValueError("R9 native validation generation is invalid")

    cases = []
    with args.opened_cases.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            row = json.loads(raw)
            if row.get("split") != "r9-frozen":
                raise ValueError(
                    f"{args.opened_cases}:{line_number}: invalid split"
                )
            cases.append(row)
    if len(cases) != int(receipt["cases"]):
        raise ValueError("R9 opened case count differs from receipt")

    torch.set_num_threads(args.threads)
    candidate_generator = AlignedCandidateGenerator.load(
        model=args.model,
        config=args.config,
        vocabulary=args.vocab,
        causal_index=args.domains,
        fivegram_model=args.fivegram_model,
        device="cuda",
    )
    if candidate_generator.config() != validation_generation.get(
        "candidate_config"
    ):
        raise ValueError("R9 candidate configuration changed after selection")
    teacher_mapping = generation["teacher_domain_mapping"]
    if not isinstance(teacher_mapping, Mapping):
        raise ValueError("R9 frozen teacher-domain mapping is invalid")
    generation_cases = []
    for row in cases:
        converted = dict(row)
        converted["domain"] = str(
            teacher_mapping.get(str(row["domain"]), row["domain"])
        )
        generation_cases.append(converted)

    args.out.mkdir(parents=True)
    output = args.out / "cases.jsonl"
    digest = hashlib.sha256()
    rows = 0
    started = time.perf_counter()
    with output.open("w", encoding="utf-8", newline="\n") as sink:
        for start in range(0, len(cases), args.batch_size):
            generated = candidate_generator.generate_batch(
                generation_cases[start : start + args.batch_size]
            )
            originals = cases[start : start + args.batch_size]
            for row, original in zip(generated, originals, strict=True):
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
                print(f"aligned-r9-frozen={rows}/{len(cases)}", flush=True)
    elapsed = time.perf_counter() - started
    manifest = {
        "schema": "cnime-nextword-r9-aligned-frozen-v1",
        "milestone": "M0.8/Q1.5-R9-11",
        "split": "r9-frozen",
        "configuration_locked": True,
        "generation_configuration_locked": True,
        "frozen_used_for_selection": False,
        "source_family_independent": True,
        "bank_specific_retrieval_scoped": True,
        "teacher_domain_mapping": dict(teacher_mapping),
        "retrieval_domain_mapping": {},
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
        "candidate_config": candidate_generator.config(),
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
        "validation_generation": {
            "path": str(args.validation_generation.resolve()),
            "sha256": sha256_file(args.validation_generation),
            "candidate_configuration_exact_match": True,
        },
        "inputs": {
            name: {"path": str(path.resolve()), "sha256": sha256_file(path)}
            for name, path in (
                ("model", args.model),
                ("config", args.config),
                ("vocabulary", args.vocab),
                ("domains", args.domains),
            )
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
