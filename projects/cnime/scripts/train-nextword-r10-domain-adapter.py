#!/usr/bin/env python3
"""Adapt the R9 bank-query vector on the full BQ+ATEC train union."""

from __future__ import annotations

import argparse
import json
import math
import platform
import random
import sys
import time
from collections.abc import Mapping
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
    execution = value.get("execution", {})
    prohibition = (
        value.get("sources", {})
        .get("atec", {})
        .get("test_prohibition", {})
    )
    if (
        value.get("schema")
        != "cnime-nextword-r10-financial-transfer-protocol-lock-v1"
        or value.get(
            "created_before_atec_text_training_validation_or_test_read"
        )
        is not True
        or execution.get("cloud_jobs_allowed") is not True
        or float(execution.get("cloud_budget_usd", 0.0)) != 20.0
        or execution.get("cloud_checkpoint_required") is not True
        or execution.get("training_position_cap") is not None
        or execution.get("full_unique_train_texts_each_epoch") is not True
        or prohibition.get("may_read_for_training") is not False
        or prohibition.get("may_read_for_selection") is not False
    ):
        raise ValueError("invalid R10 cloud-first full-train protocol lock")
    return value


def load_cases(
    path: Path,
    token_ids: Mapping[str, int],
    *,
    split: str,
    max_context: int,
) -> list[tuple[tuple[int, ...], int]]:
    rows = []
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            case = json.loads(raw)
            if case.get("split") != split:
                raise ValueError(
                    f"{path}:{line_number}: expected split {split}"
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
        raise ValueError(f"{path}: no in-vocabulary validation cases")
    return rows


def load_full_train_rows(
    path: Path,
    token_ids: Mapping[str, int],
    *,
    max_context: int,
) -> list[tuple[tuple[int, ...], int]]:
    rows = []
    with path.open(encoding="utf-8") as source:
        for raw in source:
            tokens = [token_ids.get(value, 0) for value in raw.split()]
            for position, target in enumerate(tokens):
                if target <= 2:
                    continue
                context = tuple(
                    tokens[max(0, position - max_context) : position]
                )
                rows.append((context or (1,), target))
    if not rows:
        raise ValueError("R10 teacher train has no in-vocabulary positions")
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
            contexts, lengths, domains, targets = batch_tensors(
                rows[start : start + batch_size],
                pad_id=model.config.pad_id,
                max_context=model.config.max_context,
                domain_id=domain_id,
                device=device,
            )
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


def verify_parameter_parity(
    initial: Mapping[str, torch.Tensor],
    trained: Mapping[str, torch.Tensor],
    *,
    trainable_domain_id: int,
) -> bool:
    for name, value in initial.items():
        candidate = trained[name].detach().cpu()
        reference = value.detach().cpu()
        if name == "domain_embedding.weight":
            mask = [
                index
                for index in range(reference.shape[0])
                if index != trainable_domain_id
            ]
            if not torch.equal(reference[mask], candidate[mask]):
                return False
        elif not torch.equal(reference, candidate):
            return False
    return True


def evidence(path: Path) -> dict[str, object]:
    return {
        "path": str(path.resolve()),
        "bytes": path.stat().st_size,
        "sha256": sha256_file(path),
    }


def save_checkpoint(
    path: Path,
    *,
    model: CausalTransformerTeacher,
    optimizer: torch.optim.Optimizer,
    scaler: torch.amp.GradScaler,
    epoch: int,
    next_batch: int,
    history: list[dict[str, object]],
    best_metric: float,
    best_epoch: int,
) -> None:
    temporary = path.with_suffix(path.suffix + ".tmp")
    torch.save(
        {
            "schema": "cnime-nextword-r10-domain-adapter-checkpoint-v1",
            "model": model.state_dict(),
            "optimizer": optimizer.state_dict(),
            "scaler": scaler.state_dict(),
            "epoch": epoch,
            "next_batch": next_batch,
            "history": history,
            "best_metric": best_metric,
            "best_epoch": best_epoch,
            "torch_rng_state": torch.get_rng_state(),
            "cuda_rng_state": torch.cuda.get_rng_state_all(),
        },
        temporary,
    )
    temporary.replace(path)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protocol-lock", type=Path, required=True)
    parser.add_argument("--initial-model", type=Path, required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--domains", type=Path, required=True)
    parser.add_argument("--vocab", type=Path, required=True)
    parser.add_argument("--train-tokens", type=Path, required=True)
    parser.add_argument("--atec-validation", type=Path, required=True)
    parser.add_argument("--bq-validation", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--resume", type=Path)
    parser.add_argument("--checkpoint-every", type=int, default=250)
    args = parser.parse_args()
    if args.checkpoint_every <= 0:
        parser.error("--checkpoint-every must be positive")
    if not torch.cuda.is_available():
        parser.error("R10 domain adaptation requires CUDA")

    lock = load_protocol_lock(args.protocol_lock.resolve(strict=True))
    baseline = lock["r9_baseline"]
    expected = {
        "initial_model": baseline["teacher_model"]["sha256"],
        "config": baseline["teacher_config"]["sha256"],
        "domains": baseline["teacher_domains"]["sha256"],
        "vocab": baseline["vocabulary"]["sha256"],
    }
    inputs = {
        "initial_model": args.initial_model.resolve(strict=True),
        "config": args.config.resolve(strict=True),
        "domains": args.domains.resolve(strict=True),
        "vocab": args.vocab.resolve(strict=True),
        "train_tokens": args.train_tokens.resolve(strict=True),
        "atec_validation": args.atec_validation.resolve(strict=True),
        "bq_validation": args.bq_validation.resolve(strict=True),
        "protocol_lock": args.protocol_lock.resolve(strict=True),
    }
    for name, digest in expected.items():
        if sha256_file(inputs[name]) != digest:
            raise ValueError(f"R10 locked {name} changed")
    if (
        sha256_file(inputs["train_tokens"])
        != lock["sources"]["bq_train_union"]["train_tokens"]["sha256"]
    ):
        train_manifest = json.loads(
            (inputs["train_tokens"].parent / "manifest.json").read_text(
                encoding="utf-8"
            )
        )
        union = train_manifest["outputs"]["union_tokens"]
        if (
            train_manifest.get("schema")
            != "cnime-nextword-r10-financial-inventory-v1-manifest"
            or union["sha256"] != sha256_file(inputs["train_tokens"])
            or train_manifest.get("training_position_cap") is not None
            or train_manifest.get("full_unique_train_texts") is not True
        ):
            raise ValueError("R10 full union token evidence is invalid")

    training = lock["teacher_training"]
    seed = int(training["seed"])
    random.seed(seed)
    np.random.seed(seed)
    torch.manual_seed(seed)
    torch.cuda.manual_seed_all(seed)
    torch.set_float32_matmul_precision("high")
    device = torch.device("cuda")
    config = CausalTeacherConfig.from_dict(
        json.loads(inputs["config"].read_text(encoding="utf-8"))
    )
    initial_state = torch.load(
        inputs["initial_model"], map_location="cpu", weights_only=True
    )
    model = CausalTransformerTeacher(config).to(device)
    model.load_state_dict(
        {name: value.to(device) for name, value in initial_state.items()}
    )
    domains = [
        str(value)
        for value in json.loads(
            inputs["domains"].read_text(encoding="utf-8")
        )["domain_order"]
    ]
    if domains[-1] != "bank-query" or len(domains) != config.domain_count:
        raise ValueError("R10 requires the selected R9 bank-query model")
    domain_id = domains.index("bank-query")
    vocabulary, frequencies = parse_vocabulary(inputs["vocab"])
    token_ids = {token: index for index, token in enumerate(vocabulary)}
    print("loading-full-train-union", flush=True)
    train_rows = load_full_train_rows(
        inputs["train_tokens"],
        token_ids,
        max_context=config.max_context,
    )
    atec_validation = load_cases(
        inputs["atec_validation"],
        token_ids,
        split="r10-validation",
        max_context=config.max_context,
    )
    bq_validation = load_cases(
        inputs["bq_validation"],
        token_ids,
        split="r9-validation",
        max_context=config.max_context,
    )
    baseline_metrics = {
        "atec": evaluate(
            model,
            atec_validation,
            domain_id=domain_id,
            batch_size=64,
            device=device,
        ),
        "bq": evaluate(
            model,
            bq_validation,
            domain_id=domain_id,
            batch_size=64,
            device=device,
        ),
    }
    print(
        json.dumps({"r9_baseline": baseline_metrics}, ensure_ascii=False),
        flush=True,
    )

    trainable = model.domain_embedding.weight
    for parameter in model.parameters():
        parameter.requires_grad_(parameter is trainable)
    protected_domain_rows = [
        index for index in range(config.domain_count) if index != domain_id
    ]
    protected_snapshot = (
        model.domain_embedding.weight[protected_domain_rows]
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
    args.out.mkdir(parents=True, exist_ok=True)
    checkpoint_path = args.out / "checkpoint-latest.pt"
    best_path = args.out / "model.pt"
    start_epoch = 1
    resume_batch = 0
    history: list[dict[str, object]] = []
    best_metric = -math.inf
    best_epoch = 0
    resume_path = args.resume or (
        checkpoint_path if checkpoint_path.exists() else None
    )
    if resume_path is not None:
        checkpoint = torch.load(
            resume_path, map_location=device, weights_only=False
        )
        if (
            checkpoint.get("schema")
            != "cnime-nextword-r10-domain-adapter-checkpoint-v1"
        ):
            raise ValueError("invalid R10 resume checkpoint")
        model.load_state_dict(checkpoint["model"])
        optimizer.load_state_dict(checkpoint["optimizer"])
        scaler.load_state_dict(checkpoint["scaler"])
        start_epoch = int(checkpoint["epoch"])
        resume_batch = int(checkpoint["next_batch"])
        history = list(checkpoint["history"])
        best_metric = float(checkpoint["best_metric"])
        best_epoch = int(checkpoint["best_epoch"])
        torch.set_rng_state(checkpoint["torch_rng_state"])
        torch.cuda.set_rng_state_all(checkpoint["cuda_rng_state"])
        print(
            f"resuming epoch={start_epoch} batch={resume_batch}",
            flush=True,
        )

    started = time.perf_counter()
    for epoch in range(start_epoch, epochs + 1):
        model.train()
        generator = torch.Generator().manual_seed(seed + epoch)
        order = torch.randperm(len(train_rows), generator=generator).tolist()
        epoch_loss = 0.0
        epoch_positions = 0
        epoch_started = time.perf_counter()
        first_batch = resume_batch if epoch == start_epoch else 0
        total_batches = math.ceil(len(order) / batch_size)
        for batch_index in range(first_batch, total_batches):
            start = batch_index * batch_size
            rows = [
                train_rows[index]
                for index in order[start : start + batch_size]
            ]
            contexts, lengths, domain_tensor, targets = batch_tensors(
                rows,
                pad_id=model.config.pad_id,
                max_context=model.config.max_context,
                domain_id=domain_id,
                device=device,
            )
            with torch.autocast(device_type="cuda", dtype=torch.float16):
                encoded = model.encode(
                    contexts, lengths, domain_tensor
                )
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
                labels = torch.searchsorted(candidate_ids, targets)
                loss = nn.functional.cross_entropy(
                    logits - correction.unsqueeze(0), labels
                )
            optimizer.zero_grad(set_to_none=True)
            scaler.scale(loss).backward()
            scaler.unscale_(optimizer)
            nn.utils.clip_grad_norm_([trainable], 1.0)
            scaler.step(optimizer)
            scaler.update()
            with torch.no_grad():
                model.domain_embedding.weight[
                    protected_domain_rows
                ].copy_(protected_snapshot)
            epoch_loss += float(loss.detach()) * len(rows)
            epoch_positions += len(rows)
            if (
                (batch_index + 1) % args.checkpoint_every == 0
                and batch_index + 1 < total_batches
            ):
                save_checkpoint(
                    checkpoint_path,
                    model=model,
                    optimizer=optimizer,
                    scaler=scaler,
                    epoch=epoch,
                    next_batch=batch_index + 1,
                    history=history,
                    best_metric=best_metric,
                    best_epoch=best_epoch,
                )
                print(
                    f"checkpoint epoch={epoch} "
                    f"batch={batch_index + 1}/{total_batches}",
                    flush=True,
                )
        resume_batch = 0
        validation = {
            "atec": evaluate(
                model,
                atec_validation,
                domain_id=domain_id,
                batch_size=64,
                device=device,
            ),
            "bq": evaluate(
                model,
                bq_validation,
                domain_id=domain_id,
                batch_size=64,
                device=device,
            ),
        }
        selection_metric = (
            float(validation["atec"]["recall_at_64"])
            + 0.25 * float(validation["atec"]["recall_at_3"])
            + 0.5 * float(validation["bq"]["recall_at_64"])
        )
        row = {
            "epoch": epoch,
            "positions": epoch_positions,
            "loss": epoch_loss / max(epoch_positions, 1),
            "seconds": time.perf_counter() - epoch_started,
            "validation": validation,
            "selection_metric": selection_metric,
        }
        history.append(row)
        print(json.dumps(row, ensure_ascii=False), flush=True)
        if selection_metric > best_metric:
            best_metric = selection_metric
            best_epoch = epoch
            torch.save(model.state_dict(), best_path)
        save_checkpoint(
            checkpoint_path,
            model=model,
            optimizer=optimizer,
            scaler=scaler,
            epoch=epoch + 1,
            next_batch=0,
            history=history,
            best_metric=best_metric,
            best_epoch=best_epoch,
        )

    model.load_state_dict(
        torch.load(best_path, map_location=device, weights_only=True)
    )
    selected_metrics = {
        "atec": evaluate(
            model,
            atec_validation,
            domain_id=domain_id,
            batch_size=64,
            device=device,
        ),
        "bq": evaluate(
            model,
            bq_validation,
            domain_id=domain_id,
            batch_size=64,
            device=device,
        ),
    }
    config_path = args.out / "config.json"
    config_path.write_text(
        json.dumps(model.config.to_dict(), indent=2) + "\n",
        encoding="utf-8",
    )
    domain_manifest = {
        "schema": "cnime-causal-teacher-domain-manifest-v1",
        "heldout_used_for_training": False,
        "atec_test_read": False,
        "split": "train-domain-adapter",
        "domain_order": domains,
        "source_lock_sha256": sha256_file(inputs["protocol_lock"]),
        "train_tokens_sha256": sha256_file(inputs["train_tokens"]),
        "validation_used_for_selection_only": True,
        "r9_frozen_read": False,
    }
    domain_path = args.out / "domains.json"
    domain_path.write_text(
        json.dumps(domain_manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    parity = verify_parameter_parity(
        initial_state,
        model.state_dict(),
        trainable_domain_id=domain_id,
    )
    result = {
        "schema": "cnime-nextword-r10-domain-adapter-v1",
        "milestone": "M0.8/Q1.5-R10-06",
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
        "training_position_cap": None,
        "full_unique_train_texts_each_epoch": True,
        "epochs": epochs,
        "best_epoch": best_epoch,
        "best_selection_metric": best_metric,
        "history": history,
        "r9_baseline": baseline_metrics,
        "selected_r10": selected_metrics,
        "delta": {
            family: {
                metric: float(selected_metrics[family][metric])
                - float(baseline_metrics[family][metric])
                for metric in ("top1", "recall_at_3", "recall_at_64")
            }
            for family in ("atec", "bq")
        },
        "seconds": time.perf_counter() - started,
        "heldout_used_for_training": False,
        "atec_test_read": False,
        "r9_frozen_read": False,
        "sources": {
            name: evidence(path) for name, path in inputs.items()
        },
        "outputs": {
            "model": evidence(best_path),
            "checkpoint": evidence(checkpoint_path),
            "config": evidence(config_path),
            "domains": evidence(domain_path),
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
