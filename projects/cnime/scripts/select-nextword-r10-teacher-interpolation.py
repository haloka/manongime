#!/usr/bin/env python3
"""Select a validation-safe interpolation between R9 and trained R10."""

from __future__ import annotations

import argparse
import importlib.util
import json
import math
import sys
from pathlib import Path

import torch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.causal_teacher import (
    CausalTeacherConfig,
    CausalTransformerTeacher,
)
from cnime_train.vocabulary import parse_vocabulary
from cnime_train.phrase_retrieval import sha256_file


def load_training_helpers() -> object:
    path = ROOT / "scripts/train-nextword-r10-domain-adapter.py"
    spec = importlib.util.spec_from_file_location(
        "cnime_r10_domain_adapter", path
    )
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load R10 trainer: {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def evidence(path: Path) -> dict[str, object]:
    return {
        "path": str(path.resolve()),
        "bytes": path.stat().st_size,
        "sha256": sha256_file(path),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protocol-lock", type=Path, required=True)
    parser.add_argument("--r9-model", type=Path, required=True)
    parser.add_argument("--trained-model", type=Path, required=True)
    parser.add_argument("--trained-metrics", type=Path, required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--domains", type=Path, required=True)
    parser.add_argument("--vocab", type=Path, required=True)
    parser.add_argument("--atec-validation", type=Path, required=True)
    parser.add_argument("--bq-validation", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    if not torch.cuda.is_available():
        parser.error("R10 interpolation selection requires CUDA")

    lock = json.loads(args.protocol_lock.read_text(encoding="utf-8"))
    if (
        lock.get("schema")
        != "cnime-nextword-r10-financial-transfer-protocol-lock-v1"
    ):
        raise ValueError("invalid R10 protocol lock")
    baseline = lock["r9_baseline"]
    for path, digest in (
        (args.r9_model, baseline["teacher_model"]["sha256"]),
        (args.config, baseline["teacher_config"]["sha256"]),
        (args.domains, baseline["teacher_domains"]["sha256"]),
        (args.vocab, baseline["vocabulary"]["sha256"]),
    ):
        if sha256_file(path) != digest:
            raise ValueError(f"R10 locked input changed: {path}")
    trained_metrics = json.loads(
        args.trained_metrics.read_text(encoding="utf-8")
    )
    if (
        trained_metrics.get("schema")
        != "cnime-nextword-r10-domain-adapter-v1"
        or trained_metrics.get("atec_test_read") is not False
        or trained_metrics.get("shared_and_prior_domain_parameter_parity")
        is not True
        or sha256_file(args.trained_model)
        != trained_metrics["outputs"]["model"]["sha256"]
    ):
        raise ValueError("R10 trained teacher evidence is invalid")

    helpers = load_training_helpers()
    device = torch.device("cuda")
    config = CausalTeacherConfig.from_dict(
        json.loads(args.config.read_text(encoding="utf-8"))
    )
    domains = [
        str(value)
        for value in json.loads(
            args.domains.read_text(encoding="utf-8")
        )["domain_order"]
    ]
    domain_id = domains.index("bank-query")
    vocabulary, _ = parse_vocabulary(args.vocab)
    token_ids = {token: index for index, token in enumerate(vocabulary)}
    atec = helpers.load_cases(
        args.atec_validation,
        token_ids,
        split="r10-validation",
        max_context=config.max_context,
    )
    bq = helpers.load_cases(
        args.bq_validation,
        token_ids,
        split="r9-validation",
        max_context=config.max_context,
    )
    initial = torch.load(
        args.r9_model, map_location="cpu", weights_only=True
    )
    trained = torch.load(
        args.trained_model, map_location="cpu", weights_only=True
    )
    model = CausalTransformerTeacher(config).to(device)
    initial_row = initial["domain_embedding.weight"][domain_id].float()
    trained_row = trained["domain_embedding.weight"][domain_id].float()
    direction = trained_row - initial_row
    alphas = (-1.0, -0.5, -0.25, -0.125, 0.0, 0.125, 0.25, 0.5, 0.75, 1.0)
    rows = []
    baseline_metrics = None
    for alpha in alphas:
        state = {
            name: value.clone()
            for name, value in initial.items()
        }
        state["domain_embedding.weight"][domain_id] = (
            initial_row + alpha * direction
        ).to(state["domain_embedding.weight"].dtype)
        model.load_state_dict(
            {name: value.to(device) for name, value in state.items()}
        )
        metrics = {
            "atec": helpers.evaluate(
                model,
                atec,
                domain_id=domain_id,
                batch_size=64,
                device=device,
            ),
            "bq": helpers.evaluate(
                model,
                bq,
                domain_id=domain_id,
                batch_size=64,
                device=device,
            ),
        }
        if alpha == 0.0:
            baseline_metrics = metrics
        rows.append({"alpha": alpha, "metrics": metrics})
        print(
            json.dumps(rows[-1], ensure_ascii=False),
            flush=True,
        )
    assert baseline_metrics is not None
    gate = lock["promotion_gate"]
    for row in rows:
        metrics = row["metrics"]
        row["gate"] = {
            "atec_recall_at_64": float(
                metrics["atec"]["recall_at_64"]
            )
            >= float(baseline_metrics["atec"]["recall_at_64"])
            + float(gate["minimum_atec_teacher_recall_at_64_delta"]),
            "bq_recall_at_64": float(metrics["bq"]["recall_at_64"])
            >= float(baseline_metrics["bq"]["recall_at_64"])
            + float(gate["minimum_bq_teacher_recall_at_64_delta"]),
        }
        row["selection_metric"] = (
            float(metrics["atec"]["recall_at_64"])
            + 0.25 * float(metrics["atec"]["recall_at_3"])
            + 0.5 * float(metrics["bq"]["recall_at_64"])
        )
    passing = [
        row for row in rows if all(row["gate"].values())
    ]
    selected = max(
        passing,
        key=lambda row: (
            float(row["selection_metric"]),
            -abs(float(row["alpha"])),
        ),
    )
    selected_alpha = float(selected["alpha"])
    selected_state = {
        name: value.clone() for name, value in initial.items()
    }
    selected_state["domain_embedding.weight"][domain_id] = (
        initial_row + selected_alpha * direction
    ).to(selected_state["domain_embedding.weight"].dtype)
    args.out.mkdir(parents=True)
    model_path = args.out / "model.pt"
    torch.save(selected_state, model_path)
    config_path = args.out / "config.json"
    config_path.write_bytes(args.config.read_bytes())
    domains_path = args.out / "domains.json"
    domains_path.write_bytes(args.domains.read_bytes())
    result = {
        "schema": "cnime-nextword-r10-teacher-selection-v1",
        "milestone": "M0.8/Q1.5-R10-06B",
        "status": "selected",
        "selection_split_only": True,
        "atec_test_read": False,
        "shared_and_prior_domain_parameter_parity": True,
        "alpha_grid": list(alphas),
        "results": rows,
        "selected_alpha": selected_alpha,
        "selected_metrics": selected["metrics"],
        "baseline_metrics": baseline_metrics,
        "delta": {
            family: {
                metric: float(selected["metrics"][family][metric])
                - float(baseline_metrics[family][metric])
                for metric in ("top1", "recall_at_3", "recall_at_64")
            }
            for family in ("atec", "bq")
        },
        "selection_metric": selected["selection_metric"],
        "finite": math.isfinite(float(selected["selection_metric"])),
        "outputs": {
            "model": evidence(model_path),
            "config": evidence(config_path),
            "domains": evidence(domains_path),
        },
        "inputs": {
            name: evidence(path)
            for name, path in (
                ("protocol_lock", args.protocol_lock),
                ("r9_model", args.r9_model),
                ("trained_model", args.trained_model),
                ("trained_metrics", args.trained_metrics),
                ("atec_validation", args.atec_validation),
                ("bq_validation", args.bq_validation),
                ("vocab", args.vocab),
            )
        },
    }
    (args.out / "metrics.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(result, ensure_ascii=False), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
