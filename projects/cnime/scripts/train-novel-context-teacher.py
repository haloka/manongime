#!/usr/bin/env python3
"""Adapt the offline causal teacher to masked novel contexts on CUDA."""

from __future__ import annotations

import argparse
import json
import math
import platform
import random
import sys
import time
from dataclasses import replace
from pathlib import Path

import numpy as np
import torch
from torch import nn

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.causal_teacher import CausalTeacherConfig, CausalTransformerTeacher
from cnime_train.novel_teacher_distillation import (
    GENERAL_DOMAINS,
    ContextPosition,
    load_vocabulary_policy,
    select_context_positions,
)
from cnime_train.phrase_retrieval import sha256_file


def evidence(path: Path) -> dict[str, object]:
    return {
        "path": str(path.resolve()),
        "bytes": path.stat().st_size,
        "sha256": sha256_file(path),
    }


def verify_input(root: Path, entry: dict[str, object]) -> Path:
    path = root / str(entry["path"])
    if (
        not path.is_file()
        or path.stat().st_size != int(entry["bytes"])
        or sha256_file(path) != str(entry["sha256"])
    ):
        raise ValueError(f"locked input changed: {entry['path']}")
    return path


def expand_teacher(
    config: CausalTeacherConfig,
    state: dict[str, torch.Tensor],
    domain_ids: list[int],
    device: torch.device,
) -> CausalTransformerTeacher:
    expanded = CausalTransformerTeacher(
        replace(config, domain_count=config.domain_count + 1)
    ).to(device)
    output = expanded.state_dict()
    for name, value in state.items():
        if name == "domain_embedding.weight":
            output[name][: config.domain_count].copy_(value.to(device))
            output[name][config.domain_count].copy_(
                value[domain_ids].mean(dim=0).to(device)
            )
        else:
            output[name].copy_(value.to(device))
    expanded.load_state_dict(output)
    return expanded


def batch_tensors(
    rows: list[ContextPosition],
    *,
    model: CausalTransformerTeacher,
    domain_id: int,
    device: torch.device,
) -> tuple[torch.Tensor, ...]:
    contexts = torch.full(
        (len(rows), model.config.max_context),
        model.config.pad_id,
        dtype=torch.long,
        device=device,
    )
    lengths = torch.empty(len(rows), dtype=torch.long, device=device)
    targets = torch.empty(len(rows), dtype=torch.long, device=device)
    for index, row in enumerate(rows):
        values = row.context_ids[-model.config.max_context :]
        contexts[index, : len(values)] = torch.tensor(values, device=device)
        lengths[index] = len(values)
        targets[index] = row.target_id
    domains = torch.full(
        (len(rows),), domain_id, dtype=torch.long, device=device
    )
    return contexts, lengths, domains, targets


def evaluate(
    model: CausalTransformerTeacher,
    rows: list[ContextPosition],
    *,
    domain_id: int,
    batch_size: int,
    device: torch.device,
) -> dict[str, float | int]:
    model.eval()
    top1 = top3 = top64 = 0
    started = time.perf_counter()
    with torch.inference_mode():
        for start in range(0, len(rows), batch_size):
            contexts, lengths, domains, targets = batch_tensors(
                rows[start : start + batch_size],
                model=model,
                domain_id=domain_id,
                device=device,
            )
            with torch.autocast(device_type="cuda", dtype=torch.float16):
                scores = model.full_scores(model.encode(contexts, lengths, domains))
            scores[:, :3] = -torch.inf
            order = scores.topk(64, dim=1).indices
            matches = order == targets.unsqueeze(1)
            top1 += int(matches[:, :1].any(dim=1).sum())
            top3 += int(matches[:, :3].any(dim=1).sum())
            top64 += int(matches.any(dim=1).sum())
    count = len(rows)
    return {
        "cases": count,
        "top1": top1 / max(count, 1),
        "recall_at_3": top3 / max(count, 1),
        "recall_at_64": top64 / max(count, 1),
        "seconds": time.perf_counter() - started,
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-novel-distillation/protocol.v2.lock.json",
    )
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--smoke", action="store_true")
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    if not torch.cuda.is_available():
        parser.error("novel context teacher training requires CUDA")
    lock = json.loads(args.protocol_lock.read_text(encoding="utf-8"))
    if (
        lock.get("schema")
        not in {
            "cnime-nextword-novel-context-distillation-protocol-lock-v1",
            "cnime-nextword-novel-context-distillation-protocol-lock-v2",
        }
        or not (
            lock.get("created_before_training_or_validation_read") is True
            or lock.get("created_before_v2_training") is True
        )
        or lock["source_policy"].get("novel_test_read") is not False
    ):
        raise ValueError("invalid novel context distillation protocol lock")
    inputs = lock["inputs"]
    paths = {
        name: verify_input(ROOT, inputs[name])
        for name in (
            "base_teacher_model",
            "base_teacher_config",
            "base_teacher_domains",
            "vocabulary",
            "novel_train",
            "novel_validation",
        )
    }
    training = lock["teacher_training"]
    maximum_train = 4096 if args.smoke else int(training["maximum_train_positions"])
    maximum_validation = 1024 if args.smoke else int(
        training["maximum_validation_positions"]
    )
    epochs = 1 if args.smoke else int(training["epochs"])
    seed = int(training["seed"])
    random.seed(seed)
    np.random.seed(seed)
    torch.manual_seed(seed)
    torch.cuda.manual_seed_all(seed)
    torch.set_float32_matmul_precision("high")
    device = torch.device("cuda")
    config = CausalTeacherConfig.from_dict(
        json.loads(paths["base_teacher_config"].read_text(encoding="utf-8"))
    )
    domain_values = json.loads(
        paths["base_teacher_domains"].read_text(encoding="utf-8")
    )["domain_order"]
    domain_ids = [domain_values.index(value) for value in GENERAL_DOMAINS]
    initial_state = torch.load(
        paths["base_teacher_model"], map_location="cpu", weights_only=True
    )
    model = expand_teacher(config, initial_state, domain_ids, device)
    domain_id = config.domain_count
    policy = load_vocabulary_policy(
        paths["vocabulary"],
        minimum_context_count=int(training["minimum_context_count"]),
        minimum_target_count=int(training["minimum_target_count"]),
    )
    print("sampling-masked-novel-train", flush=True)
    train_rows, train_sampling = select_context_positions(
        paths["novel_train"],
        policy,
        maximum_positions=maximum_train,
        max_context=config.max_context,
        seed=seed,
        purpose="teacher-train",
    )
    print("sampling-masked-novel-validation", flush=True)
    validation_rows, validation_sampling = select_context_positions(
        paths["novel_validation"],
        policy,
        maximum_positions=maximum_validation,
        max_context=config.max_context,
        seed=seed + 1,
        purpose="teacher-validation",
    )
    baseline = evaluate(
        model,
        validation_rows,
        domain_id=domain_id,
        batch_size=64,
        device=device,
    )
    frozen_names = ("token_embedding", "token_bias")
    for name, parameter in model.named_parameters():
        parameter.requires_grad_(not any(name.startswith(value) for value in frozen_names))
    trainable = [parameter for parameter in model.parameters() if parameter.requires_grad]
    protected_domains = model.domain_embedding.weight[:config.domain_count].detach().clone()
    optimizer = torch.optim.AdamW(
        trainable,
        lr=float(training["learning_rate"]),
        weight_decay=float(training["weight_decay"]),
    )
    frequencies = policy.counts.astype(np.float64) ** 0.75
    frequencies[:3] = 0.0
    frequencies[policy.counts < int(training["minimum_target_count"])] = 0.0
    frequencies /= frequencies.sum()
    sampling = torch.from_numpy(frequencies.astype(np.float32)).to(device)
    scaler = torch.amp.GradScaler("cuda", enabled=True)
    batch_size = int(training["batch_size"])
    negatives = int(training["negatives"])
    args.out.mkdir(parents=True)
    best_metric = -math.inf
    best_epoch = 0
    history = []
    started = time.perf_counter()
    for epoch in range(1, epochs + 1):
        model.train()
        order = torch.randperm(
            len(train_rows), generator=torch.Generator().manual_seed(seed + epoch)
        ).tolist()
        total_loss = 0.0
        positions = 0
        epoch_started = time.perf_counter()
        for start in range(0, len(order), batch_size):
            rows = [train_rows[index] for index in order[start : start + batch_size]]
            contexts, lengths, domains, targets = batch_tensors(
                rows, model=model, domain_id=domain_id, device=device
            )
            with torch.autocast(device_type="cuda", dtype=torch.float16):
                encoded = model.encode(contexts, lengths, domains)
                sampled = torch.multinomial(sampling, negatives, replacement=False)
                candidate_ids = torch.unique(
                    torch.cat([targets, sampled]), sorted=True
                )
                logits = model.candidate_scores(encoded, candidate_ids)
                correction = (
                    sampling[candidate_ids].mul(negatives).clamp(min=1e-9).log()
                )
                labels = torch.searchsorted(candidate_ids, targets)
                loss = nn.functional.cross_entropy(
                    logits - correction.unsqueeze(0), labels
                )
            optimizer.zero_grad(set_to_none=True)
            scaler.scale(loss).backward()
            scaler.unscale_(optimizer)
            nn.utils.clip_grad_norm_(trainable, 1.0)
            scaler.step(optimizer)
            scaler.update()
            with torch.no_grad():
                model.domain_embedding.weight[:config.domain_count].copy_(
                    protected_domains
                )
            total_loss += float(loss.detach()) * len(rows)
            positions += len(rows)
        metrics = evaluate(
            model,
            validation_rows,
            domain_id=domain_id,
            batch_size=64,
            device=device,
        )
        selection_metric = float(metrics["recall_at_64"]) + 0.25 * float(
            metrics["recall_at_3"]
        )
        row = {
            "epoch": epoch,
            "positions": positions,
            "loss": total_loss / max(positions, 1),
            "validation": metrics,
            "selection_metric": selection_metric,
            "seconds": time.perf_counter() - epoch_started,
        }
        history.append(row)
        print(json.dumps(row, ensure_ascii=False), flush=True)
        if selection_metric > best_metric:
            best_metric = selection_metric
            best_epoch = epoch
            torch.save(model.state_dict(), args.out / "model.pt")
    model.load_state_dict(
        torch.load(args.out / "model.pt", map_location=device, weights_only=True)
    )
    selected = evaluate(
        model,
        validation_rows,
        domain_id=domain_id,
        batch_size=64,
        device=device,
    )
    config_path = args.out / "config.json"
    config_path.write_text(
        json.dumps(model.config.to_dict(), indent=2) + "\n", encoding="utf-8"
    )
    domains_path = args.out / "domains.json"
    domains_path.write_text(
        json.dumps(
            {
                "schema": "cnime-causal-teacher-domain-manifest-v1",
                "heldout_used_for_training": False,
                "novel_test_read": False,
                "domain_order": [*domain_values, training["new_domain"]],
                "release_eligible": False,
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    metrics = {
        "schema": "cnime-novel-context-teacher-v1",
        "milestone": "M0.8/Q1.5-R15-02",
        "smoke_mode": args.smoke,
        "gpu_training_used": True,
        "device_name": torch.cuda.get_device_name(0),
        "runtime": {
            "python": platform.python_version(),
            "torch": torch.__version__,
            "cuda": torch.version.cuda,
        },
        "source_policy": {
            "rare_context_masked": True,
            "rare_targets_dropped": True,
            "token_embedding_frozen": True,
            "token_bias_frozen": True,
            "novel_test_read": False,
            "release_eligible": False,
        },
        "sampling": {
            "train": train_sampling,
            "validation": validation_sampling,
        },
        "baseline": baseline,
        "selected": selected,
        "delta": {
            key: float(selected[key]) - float(baseline[key])
            for key in ("top1", "recall_at_3", "recall_at_64")
        },
        "epochs": epochs,
        "best_epoch": best_epoch,
        "history": history,
        "seconds": time.perf_counter() - started,
        "inputs": {name: evidence(path) for name, path in paths.items()},
        "outputs": {
            "model": evidence(args.out / "model.pt"),
            "config": evidence(config_path),
            "domains": evidence(domains_path),
        },
    }
    (args.out / "metrics.json").write_text(
        json.dumps(metrics, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(metrics, ensure_ascii=False), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
