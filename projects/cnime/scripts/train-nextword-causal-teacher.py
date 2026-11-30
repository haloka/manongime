#!/usr/bin/env python3
"""Train the full causal Transformer teacher with 5-gram soft targets on CUDA."""

from __future__ import annotations

import argparse
import itertools
import json
import math
import os
import platform
import random
import sys
import time
from collections import defaultdict
from pathlib import Path
from typing import Iterator

import numpy as np
import torch
from torch import nn

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.causal_stream import (
    BOS_ID,
    CausalCorpus,
    DistillationCorpus,
    sha256_file,
)
from cnime_train.causal_teacher import (
    CausalTeacherConfig,
    CausalTransformerTeacher,
)
from cnime_train.vocabulary import parse_vocabulary


def load_evaluation_split(path: Path) -> dict[str, np.ndarray]:
    with np.load(path) as source:
        required = {"contexts", "lengths", "targets", "domains"}
        if not required.issubset(source.files):
            raise ValueError(f"{path}: missing evaluation arrays")
        result = {name: source[name].copy() for name in required}
    count = len(result["targets"])
    if count == 0 or any(len(value) != count for value in result.values()):
        raise ValueError(f"{path}: inconsistent evaluation arrays")
    return result


def collate_rows(
    rows: list[tuple[list[int], int, int, np.ndarray, np.ndarray]],
    *,
    max_context: int,
    pad_id: int,
    top_k: int,
) -> tuple[torch.Tensor, ...]:
    size = len(rows)
    contexts = np.full((size, max_context), pad_id, dtype=np.int64)
    lengths = np.empty(size, dtype=np.int64)
    targets = np.empty(size, dtype=np.int64)
    domains = np.empty(size, dtype=np.int64)
    teacher_ids = np.zeros((size, top_k), dtype=np.int64)
    teacher_probabilities = np.zeros((size, top_k), dtype=np.float32)
    for row, (context, target, domain, ids, probabilities) in enumerate(rows):
        clipped = context[-max_context:]
        contexts[row, : len(clipped)] = clipped
        lengths[row] = len(clipped)
        targets[row] = target
        domains[row] = domain
        teacher_ids[row, : len(ids)] = ids
        teacher_probabilities[row, : len(probabilities)] = probabilities
    return (
        torch.from_numpy(contexts),
        torch.from_numpy(lengths),
        torch.from_numpy(targets),
        torch.from_numpy(domains),
        torch.from_numpy(teacher_ids),
        torch.from_numpy(teacher_probabilities),
    )


def iter_training_batches(
    causal: CausalCorpus,
    distillation: DistillationCorpus,
    *,
    epoch: int,
    seed: int,
    domain_ids: dict[str, int],
    batch_size: int,
    max_context: int,
    pad_id: int,
    maximum_positions: int,
) -> Iterator[tuple[int, tuple[torch.Tensor, ...]]]:
    rows: list[tuple[list[int], int, int, np.ndarray, np.ndarray]] = []
    emitted = 0
    record_dtype = np.dtype(
        [
            ("count", "<u2"),
            ("reserved", "<u2"),
            (
                "candidates",
                np.dtype([("token", "<u4"), ("probability", "<u2")]),
                (distillation.top_k,),
            ),
        ]
    )
    if record_dtype.itemsize != distillation.record_bytes:
        raise AssertionError("distillation NumPy record does not match wire format")
    sentinel = object()
    for block in causal.ordered_blocks(epoch, seed):
        causal_sentences = causal.iter_block_sentences(block)
        teacher_sentences = distillation.iter_block_sentences(block)
        for causal_value, teacher_value in itertools.zip_longest(
            causal_sentences, teacher_sentences, fillvalue=sentinel
        ):
            if causal_value is sentinel or teacher_value is sentinel:
                raise ValueError("causal and distillation block lengths differ")
            sentence_index, tokens = causal_value
            teacher_sentence = teacher_value
            if (
                sentence_index != teacher_sentence.sentence_index
                or len(tokens) != teacher_sentence.length
            ):
                raise ValueError("causal and distillation sentences are misaligned")
            records = np.frombuffer(
                teacher_sentence.raw, dtype=record_dtype, count=len(tokens)
            )
            if np.any(records["reserved"] != 0):
                raise ValueError("distillation records contain non-zero reserved bits")
            for position, target in enumerate(tokens):
                count = int(records["count"][position])
                if not 0 < count <= distillation.top_k:
                    raise ValueError("distillation candidate count is invalid")
                candidates = records["candidates"][position]
                ids = candidates["token"][:count].astype(np.int64, copy=False)
                probabilities = (
                    candidates["probability"][:count].astype(np.float32)
                    / np.float32(65535.0)
                )
                if (
                    np.any(ids <= 2)
                    or np.any(probabilities <= 0.0)
                    or not np.isclose(probabilities.sum(), 1.0, atol=2e-5)
                ):
                    raise ValueError("distillation candidates are invalid")
                context = tokens[max(0, position - max_context) : position]
                if not context:
                    context = [BOS_ID]
                rows.append(
                    (
                        context,
                        target,
                        domain_ids[str(block["domain"])],
                        ids,
                        probabilities,
                    )
                )
                emitted += 1
                if len(rows) == batch_size:
                    yield int(block["block_id"]), collate_rows(
                        rows,
                        max_context=max_context,
                        pad_id=pad_id,
                        top_k=distillation.top_k,
                    )
                    rows = []
                if maximum_positions and emitted >= maximum_positions:
                    if rows:
                        yield int(block["block_id"]), collate_rows(
                            rows,
                            max_context=max_context,
                            pad_id=pad_id,
                            top_k=distillation.top_k,
                        )
                    return
    if rows:
        yield int(block["block_id"]), collate_rows(
            rows,
            max_context=max_context,
            pad_id=pad_id,
            top_k=distillation.top_k,
        )


def evaluation_batch(
    split: dict[str, np.ndarray],
    indices: np.ndarray,
    pad_id: int,
    max_context: int,
) -> tuple[torch.Tensor, ...]:
    contexts = split["contexts"][indices].astype(np.int64, copy=True)
    lengths = split["lengths"][indices].astype(np.int64, copy=False)
    if contexts.shape[1] != max_context:
        raise ValueError("evaluation context width differs from model")
    positions = np.arange(max_context)[None, :]
    contexts[positions >= lengths[:, None]] = pad_id
    return (
        torch.from_numpy(contexts),
        torch.from_numpy(lengths),
        torch.from_numpy(
            split["domains"][indices].astype(np.int64, copy=False)
        ),
        torch.from_numpy(
            split["targets"][indices].astype(np.int64, copy=False)
        ),
    )


def evaluate(
    model: CausalTransformerTeacher,
    split: dict[str, np.ndarray],
    *,
    maximum_cases: int,
    batch_size: int,
    device: torch.device,
    use_amp: bool,
) -> dict[str, object]:
    model.eval()
    cases = min(maximum_cases or len(split["targets"]), len(split["targets"]))
    totals = defaultdict(int)
    domain_totals: dict[int, dict[str, int]] = defaultdict(
        lambda: defaultdict(int)
    )
    started = time.perf_counter()
    with torch.inference_mode():
        for start in range(0, cases, batch_size):
            indices = np.arange(start, min(cases, start + batch_size))
            contexts, lengths, domains, targets = evaluation_batch(
                split,
                indices,
                model.config.pad_id,
                model.config.max_context,
            )
            contexts = contexts.to(device, non_blocking=True)
            lengths = lengths.to(device, non_blocking=True)
            domains = domains.to(device, non_blocking=True)
            targets = targets.to(device, non_blocking=True)
            with torch.autocast(
                device_type=device.type, dtype=torch.float16, enabled=use_amp
            ):
                encoded = model.encode(contexts, lengths, domains)
                scores = model.full_scores(encoded)
            scores[:, :3] = -torch.inf
            order = scores.topk(k=min(64, scores.shape[1]), dim=1).indices
            matches = (order == targets.unsqueeze(1)).cpu().numpy()
            domain_rows = domains.cpu().numpy()
            for row in range(len(indices)):
                match = np.flatnonzero(matches[row])
                rank = int(match[0]) + 1 if len(match) else 0
                domain = int(domain_rows[row])
                totals["cases"] += 1
                domain_totals[domain]["cases"] += 1
                for name, limit in (("top1", 1), ("top3", 3), ("top8", 8), ("top64", 64)):
                    hit = int(0 < rank <= limit)
                    totals[name] += hit
                    domain_totals[domain][name] += hit
    denominator = max(1, totals["cases"])
    return {
        "cases": totals["cases"],
        "top1": totals["top1"] / denominator,
        "recall_at_3": totals["top3"] / denominator,
        "recall_at_8": totals["top8"] / denominator,
        "recall_at_64": totals["top64"] / denominator,
        "seconds": time.perf_counter() - started,
        "domains": {
            str(domain): {
                "cases": values["cases"],
                "top1": values["top1"] / values["cases"],
                "recall_at_3": values["top3"] / values["cases"],
                "recall_at_8": values["top8"] / values["cases"],
                "recall_at_64": values["top64"] / values["cases"],
            }
            for domain, values in sorted(domain_totals.items())
        },
    }


def write_progress(
    path: Path,
    *,
    complete: bool,
    processed_positions: int,
    total_positions: int,
    epoch: int,
    step: int,
    loss: float | None,
    positions_per_second: float,
    history: list[dict[str, object]],
) -> None:
    path.write_text(
        json.dumps(
            {
                "schema": "cnime-causal-transformer-progress-v1",
                "complete": complete,
                "epoch": epoch,
                "step": step,
                "processed_positions": processed_positions,
                "total_positions": total_positions,
                "completion": processed_positions / max(1, total_positions),
                "recent_loss": loss,
                "positions_per_second": positions_per_second,
                "history": history,
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--causal-index", type=Path, required=True)
    parser.add_argument("--distillation", type=Path, required=True)
    parser.add_argument("--distillation-manifest", type=Path, required=True)
    parser.add_argument("--vocab", type=Path, required=True)
    parser.add_argument("--validation", type=Path, required=True)
    parser.add_argument("--test", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--initial-model", type=Path)
    parser.add_argument("--epochs", type=int, default=2)
    parser.add_argument("--batch-size", type=int, default=512)
    parser.add_argument("--negatives", type=int, default=1536)
    parser.add_argument("--embedding-dim", type=int, default=128)
    parser.add_argument("--model-dim", type=int, default=256)
    parser.add_argument("--layers", type=int, default=4)
    parser.add_argument("--heads", type=int, default=4)
    parser.add_argument("--feedforward-dim", type=int, default=768)
    parser.add_argument("--dropout", type=float, default=0.1)
    parser.add_argument("--learning-rate", type=float, default=3e-4)
    parser.add_argument("--minimum-learning-rate", type=float, default=3e-5)
    parser.add_argument("--weight-decay", type=float, default=1e-4)
    parser.add_argument("--distill-weight", type=float, default=0.35)
    parser.add_argument("--warmup-steps", type=int, default=1000)
    parser.add_argument("--maximum-train-positions", type=int, default=0)
    parser.add_argument("--eval-cases", type=int, default=5000)
    parser.add_argument("--final-eval-cases", type=int, default=0)
    parser.add_argument("--eval-batch-size", type=int, default=64)
    parser.add_argument("--progress-steps", type=int, default=200)
    parser.add_argument("--threads", type=int, default=12)
    parser.add_argument("--device", choices=("cuda", "cpu"), default="cuda")
    parser.add_argument(
        "--amp", action=argparse.BooleanOptionalAction, default=True
    )
    parser.add_argument(
        "--logq-correction",
        action=argparse.BooleanOptionalAction,
        default=True,
    )
    parser.add_argument("--seed", type=int, default=20260727)
    args = parser.parse_args()
    if min(
        args.epochs,
        args.batch_size,
        args.negatives,
        args.embedding_dim,
        args.model_dim,
        args.layers,
        args.heads,
        args.feedforward_dim,
        args.learning_rate,
        args.minimum_learning_rate,
        args.warmup_steps,
        args.eval_cases,
        args.eval_batch_size,
        args.progress_steps,
        args.threads,
    ) <= 0:
        parser.error("positive training bounds are required")
    if args.maximum_train_positions < 0 or args.final_eval_cases < 0:
        parser.error("case limits cannot be negative")
    if not 0.0 <= args.distill_weight <= 1.0:
        parser.error("--distill-weight must be in [0, 1]")
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")

    random.seed(args.seed)
    np.random.seed(args.seed)
    torch.manual_seed(args.seed)
    torch.set_num_threads(args.threads)
    if args.device == "cuda" and not torch.cuda.is_available():
        parser.error("CUDA training requested but CUDA is unavailable")
    device = torch.device(args.device)
    use_amp = args.amp and device.type == "cuda"
    if device.type == "cuda":
        torch.cuda.manual_seed_all(args.seed)
        torch.set_float32_matmul_precision("high")

    causal = CausalCorpus(args.causal_index)
    distillation = DistillationCorpus(args.distillation, causal)
    distillation_manifest = json.loads(
        args.distillation_manifest.read_text(encoding="utf-8")
    )
    if (
        distillation_manifest.get("schema")
        != "cnime-nextword-fivegram-distillation-v1"
        or distillation_manifest.get("heldout_used_for_training") is not False
        or int(distillation_manifest.get("top_k", 0)) != distillation.top_k
        or int(distillation_manifest.get("positions", 0))
        != distillation.positions
    ):
        raise ValueError("unsafe or mismatched distillation manifest")
    vocabulary, frequencies = parse_vocabulary(args.vocab)
    domains = [str(value) for value in causal.index["domain_order"]]
    domain_ids = {domain: index for index, domain in enumerate(domains)}
    config = CausalTeacherConfig(
        vocabulary_size=len(vocabulary),
        domain_count=len(domains),
        embedding_dim=args.embedding_dim,
        model_dim=args.model_dim,
        layers=args.layers,
        heads=args.heads,
        feedforward_dim=args.feedforward_dim,
        dropout=args.dropout,
        max_context=16,
    )
    model = CausalTransformerTeacher(config).to(device)
    with torch.no_grad():
        prior = torch.from_numpy(
            np.log(np.maximum(frequencies, 1e-12)).astype(np.float32)
        ).to(device)
        prior[:3] = -20.0
        model.token_bias.copy_(prior - prior[3:].mean())
    if args.initial_model:
        model.load_state_dict(
            torch.load(
                args.initial_model, map_location=device, weights_only=True
            ),
            strict=True,
        )
    sampling = torch.from_numpy(frequencies.astype(np.float32)).to(device)
    optimizer = torch.optim.AdamW(
        model.parameters(),
        lr=args.learning_rate,
        weight_decay=args.weight_decay,
    )
    positions_per_epoch = distillation.positions
    if args.maximum_train_positions:
        positions_per_epoch = min(
            positions_per_epoch, args.maximum_train_positions
        )
    steps_per_epoch = math.ceil(positions_per_epoch / args.batch_size)
    total_steps = steps_per_epoch * args.epochs

    def learning_rate_scale(step: int) -> float:
        if step < args.warmup_steps:
            return max(1e-3, (step + 1) / args.warmup_steps)
        progress = (step - args.warmup_steps) / max(
            1, total_steps - args.warmup_steps
        )
        cosine = 0.5 * (1.0 + math.cos(math.pi * min(1.0, progress)))
        floor = args.minimum_learning_rate / args.learning_rate
        return floor + (1.0 - floor) * cosine

    scheduler = torch.optim.lr_scheduler.LambdaLR(
        optimizer, lr_lambda=learning_rate_scale
    )
    scaler = torch.amp.GradScaler("cuda", enabled=use_amp)
    validation = load_evaluation_split(args.validation)
    test = load_evaluation_split(args.test)
    args.out.mkdir(parents=True)
    (args.out / "config.json").write_text(
        json.dumps(config.to_dict(), indent=2) + "\n", encoding="utf-8"
    )
    progress_path = args.out / "progress.json"
    checkpoint_path = args.out / "model.pt"
    history: list[dict[str, object]] = []
    started = time.perf_counter()
    processed_positions = 0
    global_step = 0
    best_metric = -math.inf
    best_epoch = 0
    recent_loss: float | None = None
    write_progress(
        progress_path,
        complete=False,
        processed_positions=0,
        total_positions=positions_per_epoch * args.epochs,
        epoch=0,
        step=0,
        loss=None,
        positions_per_second=0.0,
        history=history,
    )

    for epoch in range(1, args.epochs + 1):
        model.train()
        epoch_started = time.perf_counter()
        epoch_loss = 0.0
        epoch_hard = 0.0
        epoch_distill = 0.0
        epoch_positions = 0
        for block_id, batch in iter_training_batches(
            causal,
            distillation,
            epoch=epoch,
            seed=args.seed,
            domain_ids=domain_ids,
            batch_size=args.batch_size,
            max_context=config.max_context,
            pad_id=config.pad_id,
            maximum_positions=positions_per_epoch,
        ):
            (
                contexts,
                lengths,
                targets,
                domain_values,
                teacher_ids,
                teacher_probabilities,
            ) = (value.to(device, non_blocking=True) for value in batch)
            valid_targets = targets > 2
            with torch.autocast(
                device_type=device.type, dtype=torch.float16, enabled=use_amp
            ):
                encoded = model.encode(contexts, lengths, domain_values)
                negatives = torch.multinomial(
                    sampling,
                    min(args.negatives, config.vocabulary_size - 3),
                    replacement=False,
                )
                candidate_ids = torch.unique(
                    torch.cat([targets[valid_targets], negatives]), sorted=True
                )
                hard_logits = model.candidate_scores(encoded[valid_targets], candidate_ids)
                if args.logq_correction:
                    correction = (
                        sampling[candidate_ids]
                        .mul(args.negatives)
                        .clamp(min=1e-9)
                        .log()
                    )
                    hard_logits = hard_logits - correction.unsqueeze(0)
                labels = torch.searchsorted(
                    candidate_ids, targets[valid_targets]
                )
                hard_loss = nn.functional.cross_entropy(hard_logits, labels)
                teacher_logits = model.row_candidate_scores(
                    encoded, teacher_ids
                )
                distill_loss = -(
                    teacher_probabilities
                    * nn.functional.log_softmax(teacher_logits, dim=1)
                ).sum(dim=1).mean()
                loss = (
                    (1.0 - args.distill_weight) * hard_loss
                    + args.distill_weight * distill_loss
                )
            optimizer.zero_grad(set_to_none=True)
            scaler.scale(loss).backward()
            scaler.unscale_(optimizer)
            nn.utils.clip_grad_norm_(model.parameters(), 1.0)
            scaler.step(optimizer)
            scaler.update()
            scheduler.step()
            batch_positions = len(targets)
            processed_positions += batch_positions
            epoch_positions += batch_positions
            global_step += 1
            recent_loss = float(loss.detach())
            epoch_loss += recent_loss * batch_positions
            epoch_hard += float(hard_loss.detach()) * batch_positions
            epoch_distill += float(distill_loss.detach()) * batch_positions
            if global_step % args.progress_steps == 0:
                elapsed = time.perf_counter() - started
                throughput = processed_positions / max(elapsed, 1e-6)
                write_progress(
                    progress_path,
                    complete=False,
                    processed_positions=processed_positions,
                    total_positions=positions_per_epoch * args.epochs,
                    epoch=epoch,
                    step=global_step,
                    loss=recent_loss,
                    positions_per_second=throughput,
                    history=history,
                )
                print(
                    f"epoch={epoch} step={global_step}/{total_steps} "
                    f"block={block_id} positions={processed_positions} "
                    f"loss={recent_loss:.4f} lr={scheduler.get_last_lr()[0]:.7f} "
                    f"positions/s={throughput:.1f}",
                    flush=True,
                )
        validation_metrics = evaluate(
            model,
            validation,
            maximum_cases=args.eval_cases,
            batch_size=args.eval_batch_size,
            device=device,
            use_amp=use_amp,
        )
        selection_metric = float(validation_metrics["recall_at_64"]) + 0.25 * float(
            validation_metrics["recall_at_3"]
        )
        epoch_value = {
            "epoch": epoch,
            "positions": epoch_positions,
            "loss": epoch_loss / max(1, epoch_positions),
            "hard_loss": epoch_hard / max(1, epoch_positions),
            "distill_loss": epoch_distill / max(1, epoch_positions),
            "seconds": time.perf_counter() - epoch_started,
            "validation": validation_metrics,
            "selection_metric": selection_metric,
        }
        history.append(epoch_value)
        if selection_metric > best_metric:
            best_metric = selection_metric
            best_epoch = epoch
            torch.save(model.state_dict(), checkpoint_path)
        write_progress(
            progress_path,
            complete=False,
            processed_positions=processed_positions,
            total_positions=positions_per_epoch * args.epochs,
            epoch=epoch,
            step=global_step,
            loss=recent_loss,
            positions_per_second=processed_positions
            / max(time.perf_counter() - started, 1e-6),
            history=history,
        )
        print(json.dumps(epoch_value, ensure_ascii=False), flush=True)

    model.load_state_dict(
        torch.load(checkpoint_path, map_location=device, weights_only=True)
    )
    final_validation = evaluate(
        model,
        validation,
        maximum_cases=args.final_eval_cases,
        batch_size=args.eval_batch_size,
        device=device,
        use_amp=use_amp,
    )
    final_test = evaluate(
        model,
        test,
        maximum_cases=args.final_eval_cases,
        batch_size=args.eval_batch_size,
        device=device,
        use_amp=use_amp,
    )
    hardware: dict[str, object] = {
        "device": str(device),
        "platform": platform.platform(),
        "python": platform.python_version(),
        "torch": torch.__version__,
        "cuda": torch.version.cuda,
        "cpu_threads": args.threads,
    }
    if device.type == "cuda":
        hardware["gpu"] = torch.cuda.get_device_name(device)
        hardware["gpu_memory_bytes"] = torch.cuda.get_device_properties(
            device
        ).total_memory
    metrics = {
        "schema": "cnime-causal-transformer-teacher-v1",
        "heldout_used_for_training": False,
        "gpu_training_required": args.device == "cuda",
        "gpu_training_used": device.type == "cuda",
        "warm_started": args.initial_model is not None,
        "best_epoch": best_epoch,
        "best_selection_metric": best_metric,
        "processed_positions": processed_positions,
        "available_train_positions": distillation.positions,
        "full_corpus_each_epoch": positions_per_epoch == distillation.positions,
        "epochs": args.epochs,
        "batch_size": args.batch_size,
        "negatives": args.negatives,
        "distill_weight": args.distill_weight,
        "logq_correction": args.logq_correction,
        "history": history,
        "validation": final_validation,
        "test": final_test,
        "seconds": time.perf_counter() - started,
        "hardware": hardware,
        "sources": {
            "causal_index": str(args.causal_index.resolve()),
            "causal_index_sha256": sha256_file(args.causal_index),
            "distillation": str(args.distillation.resolve()),
            "distillation_bytes": args.distillation.stat().st_size,
            "distillation_manifest": str(
                args.distillation_manifest.resolve()
            ),
            "distillation_manifest_sha256": sha256_file(
                args.distillation_manifest
            ),
            "vocabulary": str(args.vocab.resolve()),
            "vocabulary_sha256": sha256_file(args.vocab),
            "validation": str(args.validation.resolve()),
            "validation_sha256": sha256_file(args.validation),
            "test": str(args.test.resolve()),
            "test_sha256": sha256_file(args.test),
            **(
                {
                    "initial_model": str(args.initial_model.resolve()),
                    "initial_model_sha256": sha256_file(args.initial_model),
                }
                if args.initial_model
                else {}
            ),
        },
        "outputs": {
            "model": str(checkpoint_path.resolve()),
            "model_bytes": checkpoint_path.stat().st_size,
            "model_sha256": sha256_file(checkpoint_path),
            "config": str((args.out / "config.json").resolve()),
        },
    }
    (args.out / "metrics.json").write_text(
        json.dumps(metrics, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    write_progress(
        progress_path,
        complete=True,
        processed_positions=processed_positions,
        total_positions=positions_per_epoch * args.epochs,
        epoch=args.epochs,
        step=global_step,
        loss=recent_loss,
        positions_per_second=processed_positions
        / max(time.perf_counter() - started, 1e-6),
        history=history,
    )
    print(json.dumps(metrics, ensure_ascii=False), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
