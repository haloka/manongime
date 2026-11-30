#!/usr/bin/env python3
"""Generate locked R9/R10 candidates for ATEC validation or one-shot test."""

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


def load_cases(
    path: Path,
    *,
    expected_split: str,
) -> list[dict[str, object]]:
    rows = []
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            row = json.loads(raw)
            if row.get("split") != expected_split:
                raise ValueError(
                    f"{path}:{line_number}: expected {expected_split} split"
                )
            rows.append(row)
    if not rows:
        raise ValueError(f"R10 {expected_split} candidate input is empty")
    return rows


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r10/protocol.lock.json",
    )
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument(
        "--split",
        choices=("r10-validation", "r10-test"),
        default="r10-validation",
    )
    parser.add_argument("--mode", choices=("r9", "r10"), required=True)
    parser.add_argument("--selection", type=Path)
    parser.add_argument("--teacher-metrics", type=Path)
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
        parser.error("R10 generation bounds must be positive")
    if not torch.cuda.is_available():
        parser.error("R10 aligned generation requires CUDA")
    lock = read_json(args.protocol_lock.resolve(strict=True))
    if (
        lock.get("schema")
        != "cnime-nextword-r10-financial-transfer-protocol-lock-v1"
    ):
        raise ValueError("invalid R10 protocol lock")
    if args.split == "r10-test":
        if args.mode != "r9":
            parser.error("R10 test candidates must use the locked R9 generator")
        if args.selection is None:
            parser.error("--selection is required for the one-shot R10 test")
        selection = read_json(args.selection.resolve(strict=True))
        if (
            selection.get("schema")
            != "cnime-nextword-r10-validation-selection-v1"
            or selection.get("status") != "selected_for_one_shot_atec_test"
            or selection.get("configuration_locked") is not True
            or selection.get("atec_test_read") is not False
        ):
            raise ValueError("R10 validation was not locked before test generation")
    baseline = lock["r9_baseline"]
    expected = {
        "model": baseline["teacher_model"]["sha256"],
        "config": baseline["teacher_config"]["sha256"],
        "domain_manifest": baseline["teacher_domains"]["sha256"],
        "vocab": baseline["vocabulary"]["sha256"],
    }
    teacher = None
    if args.mode == "r9":
        for name, digest in expected.items():
            path = args.domain_manifest if name == "domain_manifest" else getattr(
                args, name
            )
            if sha256_file(path) != digest:
                raise ValueError(f"R10 R9-baseline {name} changed")
    else:
        if args.teacher_metrics is None:
            parser.error("--teacher-metrics is required for r10 mode")
        teacher = read_json(args.teacher_metrics.resolve(strict=True))
        if (
            teacher.get("schema")
            not in {
                "cnime-nextword-r10-domain-adapter-v1",
                "cnime-nextword-r10-teacher-selection-v1",
            }
            or teacher.get("shared_and_prior_domain_parameter_parity")
            is not True
            or teacher.get("atec_test_read") is not False
        ):
            raise ValueError("R10 teacher did not pass its isolation gate")
        for name, path in (
            ("model", args.model),
            ("config", args.config),
            ("domains", args.domain_manifest),
        ):
            if (
                sha256_file(path)
                != teacher["outputs"][name]["sha256"]
            ):
                raise ValueError(f"R10 selected teacher {name} changed")
        if sha256_file(args.vocab) != expected["vocab"]:
            raise ValueError("R10 aligned vocabulary changed")

    cases = load_cases(
        args.cases.resolve(strict=True),
        expected_split=args.split,
    )
    torch.set_num_threads(args.threads)
    generator = AlignedCandidateGenerator.load(
        model=args.model,
        config=args.config,
        vocabulary=args.vocab,
        causal_index=args.domain_manifest,
        fivegram_model=args.fivegram_model,
        device="cuda",
    )
    args.out.mkdir(parents=True)
    output = args.out / "cases.jsonl"
    digest = hashlib.sha256()
    rows = 0
    started = time.perf_counter()
    with output.open("w", encoding="utf-8", newline="\n") as sink:
        for start in range(0, len(cases), args.batch_size):
            generated = generator.generate_batch(
                cases[start : start + args.batch_size]
            )
            for row, original in zip(
                generated,
                cases[start : start + args.batch_size],
                strict=True,
            ):
                row["schema"] = "cnime-nextword-r10-rust-batch-case-v1"
                row["domain"] = original["domain"]
                row["split"] = args.split
                encoded = (
                    json.dumps(row, ensure_ascii=False, separators=(",", ":"))
                    + "\n"
                )
                sink.write(encoded)
                digest.update(encoded.encode())
                rows += 1
            if rows % args.progress_every == 0 or rows == len(cases):
                print(
                    f"aligned-r10-{args.mode}={rows}/{len(cases)}",
                    flush=True,
                )
    elapsed = time.perf_counter() - started
    manifest = {
        "schema": (
            "cnime-nextword-r10-aligned-validation-v1"
            if args.split == "r10-validation"
            else "cnime-nextword-r10-aligned-test-v1"
        ),
        "milestone": (
            "M0.8/Q1.5-R10-07"
            if args.split == "r10-validation"
            else "M0.8/Q1.5-R10-10"
        ),
        "split": args.split,
        "mode": args.mode,
        "configuration_locked": True,
        "atec_test_read": args.split == "r10-test",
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
        "fivegram_model": str(args.fivegram_model.resolve()),
        "teacher_metrics": (
            {
                "path": str(args.teacher_metrics.resolve()),
                "sha256": sha256_file(args.teacher_metrics),
            }
            if args.teacher_metrics
            else None
        ),
        "selection": (
            {
                "path": str(args.selection.resolve()),
                "sha256": sha256_file(args.selection),
            }
            if args.selection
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
