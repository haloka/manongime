#!/usr/bin/env python3
"""Train only the new bank-query domain vector on BQ train with CUDA."""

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

from cnime_train.causal_teacher import (
    CausalTeacherConfig,
    CausalTransformerTeacher,
)
from cnime_train.vocabulary import parse_vocabulary
from cnime_train.phrase_retrieval import sha256_file


def load_protocol_lock(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if (
        value.get("schema")
        != "cnime-nextword-r9-bank-query-protocol-lock-v1"
        or value.get("created_before_r9_training_or_validation_read")
        is not True
    ):
        raise ValueError("invalid R9 protocol lock")
    return value


def load_cases(
    path: Path,
    token_ids: dict[str, int],
    *,
    max_context: int,
) -> list[tuple[tuple[int, ...], int]]:
    rows = []
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            case = json.loads(raw)
            if case.get("split") != "r9-validation":
                raise ValueError(
                    f"{path}:{line_number}: invalid R9 validation split"
                )
            target = token_ids.get(str(case["gold"]["one"]), 0)
            if target <= 2:
                continue
            context = tuple(
                token_ids.get(str(value), 0)
                for value in case["context_tokens"]
            )[-max_context:]
            rows.append((context or (1,), target))
    if not rows:
        raise ValueError("R9 teacher validation contains no in-vocabulary cases")
    return rows


def load_train_rows(
    path: Path,
    token_ids: dict[str, int],
    *,
    max_context: int,
    maximum_positions: int,
) -> list[tuple[tuple[int, ...], int]]:
    rows = []
    with path.open(encoding="utf-8") as source:
        for raw in source:
            tokens = [token_ids.get(value, 0) for value in raw.split()]
            for position, target in enumerate(tokens):
                if target <= 2:
                    continue
                context = tuple(tokens[max(0, position - max_context) : position])
                rows.append((context or (1,), target))
                if len(rows) == maximum_positions:
                    return rows
    if not rows:
        raise ValueError("R9 teacher train contains no in-vocabulary positions")
    return rows


def batch_tensors(
    rows: list[tuple[tuple[int, ...], int]],
    *,
    pad_id: int,
    max_context: int,
    domain_id: int,
    device: torch.device,
) -> tuple[torch.Tensor, ...]:
    contexts = torch.full(
        (len(rows), max_context),
        pad_id,
        dtype=torch.long,
        device=device,
    )
    lengths = torch.empty(len(rows), dtype=torch.long, device=device)
    targets = torch.empty(len(rows), dtype=torch.long, device=device)
    for row, (context, target) in enumerate(rows):
        contexts[row, : len(context)] = torch.tensor(
            context, dtype=torch.long, device=device
        )
        lengths[row] = len(context)
        targets[row] = target
    domains = torch.full(
        (len(rows),), domain_id, dtype=torch.long, device=device
    )
    return contexts, lengths, domains, targets


def evaluate(
    model: CausalTransformerTeacher,
    rows: list[tuple[tuple[int, ...], int]],
    *,
    domain_id: int,
    batch_size: int,
    device: torch.device,
) -> dict[str, object]:
    model.eval()
    top1 = top3 = top64 = 0
    started = time.perf_counter()
    with torch.inference_mode():
        for start in range(0, len(rows), batch_size):
            batch = batch_tensors(
                rows[start : start + batch_size],
                pad_id=model.config.pad_id,
                max_context=model.config.max_context,
                domain_id=domain_id,
                device=device,
            )
            contexts, lengths, domains, targets = batch
            with torch.autocast(
                device_type=device.type,
                dtype=torch.float16,
                enabled=device.type == "cuda",
            ):
                scores = model.full_scores(
                    model.encode(contexts, lengths, domains)
                )
            scores[:, :3] = -torch.inf
            order = scores.topk(64, dim=1).indices
            matches = order == targets.unsqueeze(1)
            top1 += int(matches[:, :1].any(dim=1).sum())
            top3 += int(matches[:, :3].any(dim=1).sum())
            top64 += int(matches.any(dim=1).sum())
    cases = len(rows)
    return {
        "cases": cases,
        "top1": top1 / cases,
        "recall_at_3": top3 / cases,
        "recall_at_64": top64 / cases,
        "seconds": time.perf_counter() - started,
    }


def expand_model(
    old_config: CausalTeacherConfig,
    old_state: dict[str, torch.Tensor],
    initialization_ids: list[int],
    device: torch.device,
) -> CausalTransformerTeacher:
    config = replace(old_config, domain_count=old_config.domain_count + 1)
    model = CausalTransformerTeacher(config).to(device)
    state = model.state_dict()
    for name, value in old_state.items():
        if name == "domain_embedding.weight":
            state[name][: old_config.domain_count].copy_(value.to(device))
            state[name][old_config.domain_count].copy_(
                value[initialization_ids].mean(dim=0).to(device)
            )
        else:
            state[name].copy_(value.to(device))
    model.load_state_dict(state, strict=True)
    return model


def verify_old_parameter_parity(
    old_state: dict[str, torch.Tensor],
    new_state: dict[str, torch.Tensor],
    old_domain_count: int,
) -> bool:
    for name, value in old_state.items():
        candidate = new_state[name]
        if name == "domain_embedding.weight":
            candidate = candidate[:old_domain_count]
        if not torch.equal(value.cpu(), candidate.cpu()):
            return False
    return True


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-r9/protocol.lock.json",
    )
    parser.add_argument("--train-tokens", type=Path, required=True)
    parser.add_argument("--validation", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--device", choices=("cuda",), default="cuda")
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    if not torch.cuda.is_available():
        parser.error("R9 native domain training requires CUDA")
    lock = load_protocol_lock(args.protocol_lock.resolve(strict=True))
    teacher = lock["teacher_baseline"]
    training = lock["teacher_training"]
    root = args.protocol_lock.resolve().parents[2]
    paths = {
        name: root / str(teacher[name]["path"])
        for name in ("model", "config", "vocabulary", "domain_manifest")
    }
    for name, path in paths.items():
        if sha256_file(path) != teacher[name]["sha256"]:
            raise ValueError(f"R9 locked teacher {name} changed")

    seed = int(training["seed"])
    random.seed(seed)
    np.random.seed(seed)
    torch.manual_seed(seed)
    torch.cuda.manual_seed_all(seed)
    torch.set_float32_matmul_precision("high")
    device = torch.device(args.device)
    old_config = CausalTeacherConfig.from_dict(
        json.loads(paths["config"].read_text(encoding="utf-8"))
    )
    old_state = torch.load(
        paths["model"], map_location="cpu", weights_only=True
    )
    old_domains = [
        str(value)
        for value in json.loads(
            paths["domain_manifest"].read_text(encoding="utf-8")
        )["domain_order"]
    ]
    initialization_ids = [
        old_domains.index(str(value))
        for value in teacher["initialization"]["domains"]
    ]
    model = expand_model(
        old_config, old_state, initialization_ids, device
    )
    vocabulary, frequencies = parse_vocabulary(paths["vocabulary"])
    token_ids = {token: index for index, token in enumerate(vocabulary)}
    validation = load_cases(
        args.validation,
        token_ids,
        max_context=old_config.max_context,
    )
    train_rows = load_train_rows(
        args.train_tokens,
        token_ids,
        max_context=old_config.max_context,
        maximum_positions=int(training["maximum_train_positions"]),
    )
    old_model = CausalTransformerTeacher(old_config).to(device)
    old_model.load_state_dict(
        {name: value.to(device) for name, value in old_state.items()}
    )
    mapped_domain_id = old_domains.index("office-governance")
    mapped_baseline = evaluate(
        old_model,
        validation,
        domain_id=mapped_domain_id,
        batch_size=64,
        device=device,
    )
    del old_model
    trainable = model.domain_embedding.weight
    for parameter in model.parameters():
        parameter.requires_grad_(parameter is trainable)
    old_domain_snapshot = (
        model.domain_embedding.weight[: old_config.domain_count]
        .detach()
        .clone()
    )
    optimizer = torch.optim.Adam(
        [trainable], lr=float(training["learning_rate"])
    )
    sampling = torch.from_numpy(frequencies.astype(np.float32)).to(device)
    scaler = torch.amp.GradScaler("cuda", enabled=True)
    batch_size = int(training["batch_size"])
    negatives = int(training["negatives"])
    epochs = int(training["epochs"])
    domain_id = int(teacher["new_domain_id"])
    args.out.mkdir(parents=True)
    best_metric = -math.inf
    best_epoch = 0
    history = []
    started = time.perf_counter()
    for epoch in range(1, epochs + 1):
        model.train()
        generator = torch.Generator().manual_seed(seed + epoch)
        order = torch.randperm(len(train_rows), generator=generator).tolist()
        epoch_loss = 0.0
        epoch_positions = 0
        epoch_started = time.perf_counter()
        for start in range(0, len(order), batch_size):
            rows = [
                train_rows[index]
                for index in order[start : start + batch_size]
            ]
            contexts, lengths, domains, targets = batch_tensors(
                rows,
                pad_id=model.config.pad_id,
                max_context=model.config.max_context,
                domain_id=domain_id,
                device=device,
            )
            with torch.autocast(
                device_type="cuda", dtype=torch.float16
            ):
                encoded = model.encode(contexts, lengths, domains)
                sampled = torch.multinomial(
                    sampling,
                    min(negatives, model.config.vocabulary_size - 3),
                    replacement=False,
                )
                candidate_ids = torch.unique(
                    torch.cat([targets, sampled]), sorted=True
                )
                logits = model.candidate_scores(encoded, candidate_ids)
                correction = (
                    sampling[candidate_ids]
                    .mul(negatives)
                    .clamp(min=1e-9)
                    .log()
                )
                logits = logits - correction.unsqueeze(0)
                labels = torch.searchsorted(candidate_ids, targets)
                loss = nn.functional.cross_entropy(logits, labels)
            optimizer.zero_grad(set_to_none=True)
            scaler.scale(loss).backward()
            scaler.unscale_(optimizer)
            nn.utils.clip_grad_norm_([trainable], 1.0)
            scaler.step(optimizer)
            scaler.update()
            with torch.no_grad():
                model.domain_embedding.weight[
                    : old_config.domain_count
                ].copy_(old_domain_snapshot)
            epoch_loss += float(loss.detach()) * len(rows)
            epoch_positions += len(rows)
        metrics = evaluate(
            model,
            validation,
            domain_id=domain_id,
            batch_size=64,
            device=device,
        )
        selection_metric = float(metrics["recall_at_64"]) + 0.25 * float(
            metrics["recall_at_3"]
        )
        row = {
            "epoch": epoch,
            "positions": epoch_positions,
            "loss": epoch_loss / max(epoch_positions, 1),
            "seconds": time.perf_counter() - epoch_started,
            "validation": metrics,
            "selection_metric": selection_metric,
        }
        history.append(row)
        print(json.dumps(row, ensure_ascii=False), flush=True)
        if selection_metric > best_metric:
            best_metric = selection_metric
            best_epoch = epoch
            torch.save(model.state_dict(), args.out / "model.pt")
    model.load_state_dict(
        torch.load(
            args.out / "model.pt",
            map_location=device,
            weights_only=True,
        )
    )
    native = evaluate(
        model,
        validation,
        domain_id=domain_id,
        batch_size=64,
        device=device,
    )
    config_path = args.out / "config.json"
    config_path.write_text(
        json.dumps(model.config.to_dict(), indent=2) + "\n",
        encoding="utf-8",
    )
    domain_manifest = {
        "schema": "cnime-causal-teacher-domain-manifest-v1",
        "heldout_used_for_training": False,
        "split": "train-domain-adapter",
        "domain_order": [*old_domains, str(teacher["new_domain"])],
        "source_lock_sha256": sha256_file(args.protocol_lock),
        "train_tokens_sha256": sha256_file(args.train_tokens),
        "validation_used_for_selection_only": True,
        "r8_frozen_read": False,
    }
    domain_path = args.out / "domains.json"
    domain_path.write_text(
        json.dumps(domain_manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    parity = verify_old_parameter_parity(
        old_state, model.state_dict(), old_config.domain_count
    )
    result = {
        "schema": "cnime-nextword-r9-domain-adapter-v1",
        "milestone": "M0.8/Q1.5-R9-06",
        "gpu_training_used": True,
        "device_name": torch.cuda.get_device_name(0),
        "runtime": {
            "python": platform.python_version(),
            "torch": torch.__version__,
            "cuda": torch.version.cuda,
        },
        "trainable_parameters": model.config.model_dim,
        "shared_and_prior_domain_parameter_parity": parity,
        "train_positions_per_epoch": len(train_rows),
        "epochs": epochs,
        "best_epoch": best_epoch,
        "best_selection_metric": best_metric,
        "history": history,
        "mapped_office_governance_baseline": mapped_baseline,
        "native_bank_query": native,
        "delta": {
            "top1": float(native["top1"]) - float(mapped_baseline["top1"]),
            "recall_at_3": float(native["recall_at_3"])
            - float(mapped_baseline["recall_at_3"]),
            "recall_at_64": float(native["recall_at_64"])
            - float(mapped_baseline["recall_at_64"]),
        },
        "seconds": time.perf_counter() - started,
        "heldout_used_for_training": False,
        "r8_frozen_read": False,
        "sources": {
            "protocol_lock_sha256": sha256_file(args.protocol_lock),
            "train_tokens_sha256": sha256_file(args.train_tokens),
            "validation_sha256": sha256_file(args.validation),
            "initial_model_sha256": sha256_file(paths["model"]),
        },
        "outputs": {
            "model": {
                "path": str((args.out / "model.pt").resolve()),
                "bytes": (args.out / "model.pt").stat().st_size,
                "sha256": sha256_file(args.out / "model.pt"),
            },
            "config": {
                "path": str(config_path.resolve()),
                "sha256": sha256_file(config_path),
            },
            "domains": {
                "path": str(domain_path.resolve()),
                "sha256": sha256_file(domain_path),
            },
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
