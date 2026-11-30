#!/usr/bin/env python3
"""Generate locked candidates for the opened R12 one-shot session."""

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

OPEN_RECEIPT_SCHEMA = "cnime-nextword-r12-total-frozen-open-receipt-v1"
PROTOCOL_SCHEMA = "cnime-nextword-r12-total-frozen-protocol-lock-v1"


def read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def locked_path(
    root: Path, reference: Mapping[str, object], supplied: Path, label: str
) -> None:
    expected = (root / str(reference["path"])).resolve(strict=True)
    actual = supplied.resolve(strict=True)
    if actual != expected or sha256_file(actual) != str(reference["sha256"]):
        raise ValueError(f"R12 locked {label} changed")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r12/protocol.lock.json",
    )
    parser.add_argument("--opened-cases", type=Path, required=True)
    parser.add_argument("--open-receipt", type=Path, required=True)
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
        parser.error(f"R12 aligned output already exists: {args.out}")
    if min(args.batch_size, args.threads, args.progress_every) <= 0:
        parser.error("R12 generation bounds must be positive")
    if not torch.cuda.is_available():
        parser.error("R12 locked candidate generation requires CUDA")

    protocol = read_json(args.protocol_lock.resolve(strict=True))
    if protocol.get("schema") != PROTOCOL_SCHEMA:
        raise ValueError("invalid R12 protocol lock")
    receipt = read_json(args.open_receipt.resolve(strict=True))
    if (
        receipt.get("schema") != OPEN_RECEIPT_SCHEMA
        or receipt.get("opened_once") is not True
        or receipt.get("used_for_training") is not False
        or receipt.get("used_for_selection") is not False
        or receipt.get("used_for_calibration") is not False
        or receipt.get("no_tuning_after_open") is not True
        or receipt["opened_cases"]["sha256"]
        != sha256_file(args.opened_cases)
    ):
        raise ValueError("invalid R12 one-shot open receipt")

    runtime = protocol["locked_runtime"]
    teacher = runtime["candidate_teacher"]
    assert isinstance(teacher, Mapping)
    for reference, supplied, label in (
        (teacher["model"], args.model, "candidate model"),
        (teacher["config"], args.config, "candidate config"),
        (teacher["vocabulary"], args.vocab, "candidate vocabulary"),
        (teacher["domains"], args.domain_manifest, "candidate domains"),
    ):
        assert isinstance(reference, Mapping)
        locked_path(ROOT, reference, supplied, label)
    expected_fivegram = (
        ROOT / str(teacher["fivegram_model"])
    ).resolve(strict=True)
    if args.fivegram_model.resolve(strict=True) != expected_fivegram:
        raise ValueError("R12 five-gram model path changed")

    cases = []
    with args.opened_cases.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            row = json.loads(raw)
            if row.get("split") != "r12-frozen":
                raise ValueError(
                    f"{args.opened_cases}:{line_number}: invalid split"
                )
            cases.append(row)
    if len(cases) != int(receipt["cases"]):
        raise ValueError("R12 opened cases differ from the receipt")

    torch.set_num_threads(args.threads)
    generator = AlignedCandidateGenerator.load(
        model=args.model,
        config=args.config,
        vocabulary=args.vocab,
        causal_index=args.domain_manifest,
        fivegram_model=args.fivegram_model,
        device="cuda",
    )
    if generator.config() != teacher.get("candidate_configuration"):
        raise ValueError("R12 candidate configuration changed after lock")

    args.out.mkdir(parents=True)
    temporary = args.out / "cases.jsonl.partial"
    output = args.out / "cases.jsonl"
    digest = hashlib.sha256()
    rows = 0
    started = time.perf_counter()
    with temporary.open("w", encoding="utf-8", newline="\n") as sink:
        for start in range(0, len(cases), args.batch_size):
            originals = cases[start : start + args.batch_size]
            generated = generator.generate_batch(originals)
            for row, original in zip(generated, originals, strict=True):
                row["schema"] = "cnime-nextword-r12-rust-batch-case-v1"
                row["domain"] = original["domain"]
                row["split"] = "r12-frozen"
                encoded = (
                    json.dumps(row, ensure_ascii=False, separators=(",", ":"))
                    + "\n"
                )
                sink.write(encoded)
                digest.update(encoded.encode())
                rows += 1
            if rows % args.progress_every == 0 or rows == len(cases):
                print(f"aligned-r12={rows}/{len(cases)}", flush=True)
    temporary.replace(output)
    elapsed = time.perf_counter() - started
    manifest = {
        "schema": "cnime-nextword-r12-aligned-frozen-v1",
        "milestone": "M0.8/Q1.5-R12-04",
        "split": "r12-frozen",
        "configuration_locked": True,
        "candidate_independent_input": True,
        "frozen_used_for_training": False,
        "frozen_used_for_selection": False,
        "frozen_used_for_calibration": False,
        "no_tuning_after_open": True,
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
        "opened_cases": {
            "path": str(args.opened_cases.resolve()),
            "sha256": sha256_file(args.opened_cases),
        },
        "open_receipt": {
            "path": str(args.open_receipt.resolve()),
            "sha256": sha256_file(args.open_receipt),
        },
        "protocol_lock": {
            "path": str(args.protocol_lock.resolve()),
            "sha256": sha256_file(args.protocol_lock),
        },
        "inputs": {
            name: {
                "path": str(path.resolve()),
                "sha256": sha256_file(path),
            }
            for name, path in (
                ("model", args.model),
                ("config", args.config),
                ("vocab", args.vocab),
                ("domain_manifest", args.domain_manifest),
            )
        },
        "fivegram_model": str(args.fivegram_model.resolve()),
    }
    (args.out / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(manifest, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
