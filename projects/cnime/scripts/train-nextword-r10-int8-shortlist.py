#!/usr/bin/env python3
"""Distill the selected R10 teacher into a 4096-feature INT8 ranker."""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import pickle
import random
import struct
import sys
import time
from collections.abc import Mapping, Sequence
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


FEATURE_COUNT = 4096
MAX_HARD_NEGATIVES = 128
MODEL_MAGIC = b"CNIMEQS1"
MODEL_VERSION = 1
SOURCE_DIRECT = "domain_direct_multi2_assoc"
SOURCE_CONTEXT2 = "domain_context2_multi2_assoc"


def fnv1a(value: str) -> int:
    result = 0xCBF29CE484222325
    for byte in value.encode("utf-8"):
        result ^= byte
        result = (result * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return result


def feature_index(value: str) -> int:
    return fnv1a(value) % FEATURE_COUNT


def rank_bucket(rank: int) -> int:
    return min(256, 1 << max(0, rank - 1).bit_length())


def candidate_features(
    *,
    domain: str,
    context: Sequence[str],
    term: str,
    sources: Mapping[str, int],
) -> list[int]:
    values = [
        f"domain:{domain}",
        "span:2",
        f"term_chars:{min(16, len(term))}",
        f"term:{term}",
    ]
    if context:
        last = context[-1]
        values.extend((f"ctx1:{last}", f"ctx1_term:{last}\0{term}"))
    if len(context) >= 2:
        previous, last = context[-2:]
        values.extend(
            (
                f"ctx2:{previous}\0{last}",
                f"ctx2_term:{previous}\0{last}\0{term}",
            )
        )
    for source in sorted(sources):
        values.append(f"source:{source}")
        values.append(
            f"source_rank:{source}:{rank_bucket(sources[source])}"
        )
    values.append(f"source_count:{min(4, len(sources))}")
    values.append("extension:1")
    return [feature_index(value) for value in values]


def load_inventory(path: Path, schema: str) -> dict[str, object]:
    with path.open("rb") as source:
        value = pickle.load(source)
    if (
        not isinstance(value, dict)
        or value.get("schema") != schema
        or value.get("domain") != "bank-query"
    ):
        raise ValueError(f"{path}: invalid financial inventory")
    return value


def select_section(
    values: Mapping[tuple[str, ...], Sequence[Sequence[object]]],
    *,
    minimum: int,
    cap: int,
) -> dict[tuple[str, ...], list[tuple[str, int, int]]]:
    return {
        key: selected
        for key, entries in values.items()
        if (
            selected := [
                (str(value[0]), int(value[1]), int(value[2]))
                for value in entries
                if int(value[1]) >= minimum
            ][:cap]
        )
    }


def protected_section(
    baseline: Mapping[tuple[str, ...], Sequence[tuple[str, int, int]]],
    combined: Mapping[tuple[str, ...], Sequence[Sequence[object]]],
    *,
    minimum: int,
    cap: int,
) -> dict[tuple[str, ...], list[tuple[str, int, int]]]:
    result = {}
    for key in baseline.keys() | combined.keys():
        old = list(baseline.get(key, ()))
        if len(old) > cap:
            continue
        terms = {value[0] for value in old}
        selected = list(old)
        for value in combined.get(key, ()):
            term, count, span = (
                str(value[0]),
                int(value[1]),
                int(value[2]),
            )
            if count < minimum or term in terms:
                continue
            if len(selected) == cap:
                break
            selected.append((term, count, span))
            terms.add(term)
        if selected:
            result[key] = selected
    return result


def build_overlays(
    r9: Mapping[str, object],
    r10: Mapping[str, object],
    r9_selection: Mapping[str, object],
) -> tuple[dict[str, object], dict[str, object]]:
    baseline_direct = select_section(
        r9["direct"],
        minimum=int(r9_selection["direct_minimum_count"]),
        cap=int(r9_selection["direct_candidates_per_key"]),
    )
    baseline_context = select_section(
        r9["context2"],
        minimum=int(r9_selection["context2_minimum_count"]),
        cap=int(r9_selection["context2_candidates_per_key"]),
    )
    selected = {
        "direct": protected_section(
            baseline_direct,
            r10["direct"],
            minimum=2,
            cap=64,
        ),
        "context2": protected_section(
            baseline_context,
            r10["context2"],
            minimum=2,
            cap=8,
        ),
    }
    raw = {
        "direct": select_section(r10["direct"], minimum=2, cap=256),
        "context2": select_section(r10["context2"], minimum=2, cap=64),
    }
    return selected, raw


def term_first_tokens(
    sentences: Sequence[Sequence[str]],
) -> dict[str, str]:
    result = {}
    for tokens in sentences:
        for position in range(1, len(tokens) - 1):
            result.setdefault(
                "".join(tokens[position : position + 2]),
                tokens[position],
            )
    return result


def add_sources(
    target: dict[str, dict[str, int]],
    entries: Sequence[Sequence[object]],
    source: str,
) -> None:
    for rank, value in enumerate(entries, 1):
        target.setdefault(str(value[0]), {})[source] = rank


def build_case(
    *,
    context: Sequence[str],
    gold: str,
    selected: Mapping[str, object],
    raw: Mapping[str, object],
    first_tokens: Mapping[str, str],
    token_ids: Mapping[str, int],
) -> dict[str, object] | None:
    if not context:
        return None
    selected_sources: dict[str, dict[str, int]] = {}
    direct_key = ("bank-query", context[-1])
    add_sources(
        selected_sources,
        selected["direct"].get(direct_key, ()),
        SOURCE_DIRECT,
    )
    context_key = None
    if len(context) >= 2:
        context_key = ("bank-query", context[-2], context[-1])
        add_sources(
            selected_sources,
            selected["context2"].get(context_key, ()),
            SOURCE_CONTEXT2,
        )
    if gold not in selected_sources:
        return None
    gold_first = first_tokens.get(gold)
    if gold_first is None or token_ids.get(gold_first, 0) <= 2:
        return None

    all_sources = {
        term: dict(sources) for term, sources in selected_sources.items()
    }
    add_sources(
        all_sources,
        raw["direct"].get(direct_key, ()),
        SOURCE_DIRECT,
    )
    if context_key is not None:
        add_sources(
            all_sources,
            raw["context2"].get(context_key, ()),
            SOURCE_CONTEXT2,
        )
    ordered = sorted(
        (
            (
                min(sources.values()),
                -len(sources),
                term,
                sources,
            )
            for term, sources in all_sources.items()
            if term != gold
            and token_ids.get(first_tokens.get(term, ""), 0) > 2
        ),
        key=lambda value: (value[0], value[1], value[2]),
    )[:MAX_HARD_NEGATIVES]
    terms = [gold, *(value[2] for value in ordered)]
    sources = [selected_sources[gold], *(value[3] for value in ordered)]
    first = [token_ids[first_tokens[term]] for term in terms]
    return {
        "context": [
            token_ids.get(value, 0) for value in context[-4:]
        ],
        "terms": terms,
        "first": first,
        "features": [
            candidate_features(
                domain="bank-query",
                context=context,
                term=term,
                sources=source,
            )
            for term, source in zip(terms, sources, strict=True)
        ],
    }


def tensorize(
    cases: Sequence[Mapping[str, object]],
    *,
    pad_id: int,
    max_context: int,
    device: torch.device,
) -> tuple[torch.Tensor, ...]:
    batch = len(cases)
    candidates = max(len(case["first"]) for case in cases)
    feature_width = max(
        len(features)
        for case in cases
        for features in case["features"]
    )
    contexts = torch.full(
        (batch, max_context), pad_id, dtype=torch.long, device=device
    )
    lengths = torch.empty(batch, dtype=torch.long, device=device)
    domains = torch.full(
        (batch,), 5, dtype=torch.long, device=device
    )
    first = torch.zeros(
        (batch, candidates), dtype=torch.long, device=device
    )
    candidate_mask = torch.zeros(
        (batch, candidates), dtype=torch.bool, device=device
    )
    features = torch.zeros(
        (batch, candidates, feature_width),
        dtype=torch.long,
        device=device,
    )
    feature_mask = torch.zeros(
        (batch, candidates, feature_width),
        dtype=torch.float32,
        device=device,
    )
    for row, case in enumerate(cases):
        context = case["context"]
        contexts[row, : len(context)] = torch.tensor(
            context, dtype=torch.long, device=device
        )
        lengths[row] = len(context)
        width = len(case["first"])
        first[row, :width] = torch.tensor(
            case["first"], dtype=torch.long, device=device
        )
        candidate_mask[row, :width] = True
        for column, indices in enumerate(case["features"]):
            features[row, column, : len(indices)] = torch.tensor(
                indices, dtype=torch.long, device=device
            )
            feature_mask[row, column, : len(indices)] = 1.0
    return (
        contexts,
        lengths,
        domains,
        first,
        candidate_mask,
        features,
        feature_mask,
    )


def validation_cases(
    path: Path,
    *,
    split: str,
    selected: Mapping[str, object],
    raw: Mapping[str, object],
    first_tokens: Mapping[str, str],
    token_ids: Mapping[str, int],
) -> list[dict[str, object]]:
    result = []
    with path.open(encoding="utf-8") as source:
        for line_number, line in enumerate(source, 1):
            row = json.loads(line)
            if row.get("split") != split:
                raise ValueError(
                    f"{path}:{line_number}: expected split {split}"
                )
            gold = row["gold"]["two"]
            if gold is None:
                continue
            case = build_case(
                context=row["context_tokens"],
                gold=str(gold),
                selected=selected,
                raw=raw,
                first_tokens=first_tokens,
                token_ids=token_ids,
            )
            if case is not None:
                result.append(case)
    return result


def evaluate_student(
    weights: np.ndarray,
    cases: Sequence[Mapping[str, object]],
) -> dict[str, object]:
    hits = 0
    reciprocal_rank = 0.0
    for case in cases:
        scores = [
            float(weights[np.asarray(features, dtype=np.int64)].sum())
            for features in case["features"]
        ]
        order = sorted(
            range(len(scores)),
            key=lambda index: (-scores[index], str(case["terms"][index])),
        )
        rank = order.index(0) + 1
        hits += int(rank == 1)
        reciprocal_rank += 1.0 / rank
    count = len(cases)
    return {
        "reachable_cases": count,
        "top1": hits / max(count, 1),
        "mean_reciprocal_rank": reciprocal_rank / max(count, 1),
    }


def save_int8_model(path: Path, weights: np.ndarray) -> dict[str, object]:
    maximum = float(np.abs(weights).max())
    scale = maximum / 127.0 if maximum else 1.0
    quantized = np.clip(np.rint(weights / scale), -127, 127).astype(np.int8)
    with path.open("wb") as sink:
        sink.write(MODEL_MAGIC)
        sink.write(struct.pack("<IIffff", MODEL_VERSION, FEATURE_COUNT, scale, 1.0 / 127.0, 0.0, 0.0))
        sink.write(quantized.tobytes())
    return {
        "weight_scale": scale,
        "feature_scale": 1.0 / 127.0,
        "maximum_abs_weight": maximum,
        "nonzero_weights": int(np.count_nonzero(quantized)),
    }


def evidence(path: Path) -> dict[str, object]:
    return {
        "path": str(path.resolve()),
        "bytes": path.stat().st_size,
        "sha256": sha256_file(path),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protocol-lock", type=Path, required=True)
    parser.add_argument("--teacher-model", type=Path, required=True)
    parser.add_argument("--teacher-metrics", type=Path, required=True)
    parser.add_argument("--teacher-config", type=Path, required=True)
    parser.add_argument("--teacher-domains", type=Path, required=True)
    parser.add_argument("--vocab", type=Path, required=True)
    parser.add_argument("--train-tokens", type=Path, required=True)
    parser.add_argument("--r9-inventory", type=Path, required=True)
    parser.add_argument("--r10-inventory", type=Path, required=True)
    parser.add_argument("--r9-index-manifest", type=Path, required=True)
    parser.add_argument("--atec-validation", type=Path, required=True)
    parser.add_argument("--bq-validation", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--batch-size", type=int, default=512)
    parser.add_argument("--checkpoint-every", type=int, default=250)
    args = parser.parse_args()
    if args.batch_size <= 0 or args.checkpoint_every <= 0:
        parser.error("batch and checkpoint bounds must be positive")
    if not torch.cuda.is_available():
        parser.error("R10 shortlist distillation requires CUDA")
    args.out.mkdir(parents=True, exist_ok=True)

    lock = json.loads(args.protocol_lock.read_text(encoding="utf-8"))
    if (
        lock.get("schema")
        != "cnime-nextword-r10-financial-transfer-protocol-lock-v1"
        or lock["student_distillation"]["feature_count"] != FEATURE_COUNT
        or lock["student_distillation"]["hard_negatives_per_positive"]
        != MAX_HARD_NEGATIVES
    ):
        raise ValueError("invalid R10 shortlist protocol lock")
    teacher_metrics = json.loads(
        args.teacher_metrics.read_text(encoding="utf-8")
    )
    if (
        teacher_metrics.get("schema")
        != "cnime-nextword-r10-teacher-selection-v1"
        or teacher_metrics.get("atec_test_read") is not False
        or sha256_file(args.teacher_model)
        != teacher_metrics["outputs"]["model"]["sha256"]
    ):
        raise ValueError("invalid selected R10 teacher")

    r9 = load_inventory(
        args.r9_inventory,
        "cnime-nextword-r9-bank-inventory-v1",
    )
    r10 = load_inventory(
        args.r10_inventory,
        "cnime-nextword-r10-financial-inventory-v1",
    )
    r9_manifest = json.loads(
        args.r9_index_manifest.read_text(encoding="utf-8")
    )
    selected, raw = build_overlays(
        r9, r10, r9_manifest["bank_selection"]
    )
    sentences = [
        line.split()
        for line in args.train_tokens.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    vocabulary, _ = parse_vocabulary(args.vocab)
    token_ids = {token: index for index, token in enumerate(vocabulary)}
    first_tokens = term_first_tokens(sentences)
    atec_validation = validation_cases(
        args.atec_validation,
        split="r10-validation",
        selected=selected,
        raw=raw,
        first_tokens=first_tokens,
        token_ids=token_ids,
    )
    bq_validation = validation_cases(
        args.bq_validation,
        split="r9-validation",
        selected=selected,
        raw=raw,
        first_tokens=first_tokens,
        token_ids=token_ids,
    )

    device = torch.device("cuda")
    config = CausalTeacherConfig.from_dict(
        json.loads(args.teacher_config.read_text(encoding="utf-8"))
    )
    teacher = CausalTransformerTeacher(config).to(device)
    teacher.load_state_dict(
        {
            name: value.to(device)
            for name, value in torch.load(
                args.teacher_model,
                map_location="cpu",
                weights_only=True,
            ).items()
        }
    )
    teacher.eval()
    for parameter in teacher.parameters():
        parameter.requires_grad_(False)
    weights = nn.Parameter(torch.zeros(FEATURE_COUNT, device=device))
    optimizer = torch.optim.Adam([weights], lr=0.01)
    epochs = int(lock["student_distillation"]["epochs"])
    batch_size = args.batch_size
    temperature = 2.0
    seed = int(lock["student_distillation"]["seed"])
    checkpoint_path = args.out / "checkpoint-latest.pt"
    best_path = args.out / "weights.pt"
    cache_path = args.out / "teacher-target-cache.pt"
    start_epoch = 1
    history = []
    best_metric = -math.inf
    best_epoch = 0
    if checkpoint_path.exists():
        checkpoint = torch.load(
            checkpoint_path, map_location=device, weights_only=False
        )
        weights.data.copy_(checkpoint["weights"])
        optimizer.load_state_dict(checkpoint["optimizer"])
        start_epoch = int(checkpoint["epoch"])
        history = list(checkpoint["history"])
        best_metric = float(checkpoint["best_metric"])
        best_epoch = int(checkpoint["best_epoch"])

    started = time.perf_counter()
    if cache_path.exists():
        cache_payload = torch.load(
            cache_path, map_location="cpu", weights_only=False
        )
        if (
            cache_payload.get("schema")
            != "cnime-nextword-r10-teacher-target-cache-v1"
        ):
            raise ValueError("invalid R10 teacher target cache")
        cached_batches = list(cache_payload["batches"])
        training_positions = int(cache_payload["positions"])
        training_reachable = int(cache_payload["reachable"])
        candidate_total = int(cache_payload["candidate_total"])
    else:
        cached_batches = []
        training_positions = 0
        training_reachable = 0
        candidate_total = 0
        pending = []
        cache_started = time.perf_counter()

        def cache_pending() -> None:
            nonlocal training_reachable, candidate_total
            if not pending:
                return
            (
                contexts,
                lengths,
                domains,
                first,
                candidate_mask,
                features,
                feature_mask,
            ) = tensorize(
                pending,
                pad_id=teacher.config.pad_id,
                max_context=teacher.config.max_context,
                device=device,
            )
            with torch.no_grad(), torch.autocast(
                device_type="cuda", dtype=torch.float16
            ):
                teacher_scores = teacher.full_scores(
                    teacher.encode(contexts, lengths, domains)
                )
                teacher_logits = teacher_scores.gather(1, first)
                teacher_logits = teacher_logits.masked_fill(
                    ~candidate_mask, -torch.inf
                )
                targets = torch.softmax(
                    teacher_logits / temperature, dim=1
                )
            cached_batches.append(
                (
                    features.to(device="cpu", dtype=torch.int16),
                    feature_mask.to(device="cpu", dtype=torch.bool),
                    candidate_mask.to(device="cpu"),
                    targets.to(device="cpu", dtype=torch.float32),
                )
            )
            training_reachable += len(pending)
            candidate_total += int(candidate_mask.sum().item())
            pending.clear()
            if len(cached_batches) % args.checkpoint_every == 0:
                print(
                    "teacher-cache "
                    f"batches={len(cached_batches)} "
                    f"reachable={training_reachable}",
                    flush=True,
                )

        for tokens in sentences:
            for position in range(1, len(tokens) - 1):
                training_positions += 1
                gold = "".join(tokens[position : position + 2])
                case = build_case(
                    context=tokens[max(0, position - 4) : position],
                    gold=gold,
                    selected=selected,
                    raw=raw,
                    first_tokens=first_tokens,
                    token_ids=token_ids,
                )
                if case is None:
                    continue
                pending.append(case)
                if len(pending) == batch_size:
                    cache_pending()
        cache_pending()
        cache_payload = {
            "schema": "cnime-nextword-r10-teacher-target-cache-v1",
            "positions": training_positions,
            "reachable": training_reachable,
            "candidate_total": candidate_total,
            "batches": cached_batches,
        }
        torch.save(cache_payload, cache_path)
        print(
            json.dumps(
                {
                    "teacher_cache_complete": True,
                    "positions": training_positions,
                    "reachable": training_reachable,
                    "batches": len(cached_batches),
                    "mean_candidates": (
                        candidate_total / max(training_reachable, 1)
                    ),
                    "seconds": time.perf_counter() - cache_started,
                }
            ),
            flush=True,
        )

    def train_cached_batch(
        compact: Sequence[torch.Tensor],
    ) -> tuple[float, int, int]:
        features = compact[0].to(
            device=device, dtype=torch.long, non_blocking=True
        )
        feature_mask = compact[1].to(
            device=device, dtype=torch.float32, non_blocking=True
        )
        candidate_mask = compact[2].to(
            device=device, non_blocking=True
        )
        targets = compact[3].to(
            device=device, dtype=torch.float32, non_blocking=True
        )
        student_logits = (
            weights[features] * feature_mask
        ).sum(dim=2)
        student_logits = student_logits.masked_fill(
            ~candidate_mask, -torch.inf
        )
        labels = torch.zeros(
            features.shape[0], dtype=torch.long, device=device
        )
        supervised = nn.functional.cross_entropy(
            student_logits, labels
        )
        distillation = nn.functional.kl_div(
            nn.functional.log_softmax(
                student_logits / temperature, dim=1
            ),
            targets,
            reduction="batchmean",
        ) * (temperature * temperature)
        loss = 0.7 * supervised + 0.3 * distillation
        optimizer.zero_grad(set_to_none=True)
        loss.backward()
        optimizer.step()
        return (
            float(loss.detach()) * features.shape[0],
            int((student_logits.argmax(dim=1) == 0).sum().item()),
            int(features.shape[0]),
        )

    for epoch in range(start_epoch, epochs + 1):
        order = list(range(len(cached_batches)))
        random.Random(seed + epoch).shuffle(order)
        batches = 0
        total_loss = 0.0
        top1 = 0
        epoch_started = time.perf_counter()
        trained = 0
        for batch_index in order:
            loss, hits, count = train_cached_batch(
                cached_batches[batch_index]
            )
            total_loss += loss
            top1 += hits
            trained += count
            batches += 1
            if batches % args.checkpoint_every == 0:
                print(
                    f"training epoch={epoch} batches={batches}",
                    flush=True,
                )
        float_weights = weights.detach().cpu().numpy().astype(np.float32)
        validation = {
            "atec": evaluate_student(float_weights, atec_validation),
            "bq": evaluate_student(float_weights, bq_validation),
        }
        selection_metric = (
            float(validation["atec"]["top1"])
            + 0.5 * float(validation["bq"]["top1"])
        )
        row = {
            "epoch": epoch,
            "positions": training_positions,
            "reachable_cases": training_reachable,
            "mean_candidates": (
                candidate_total / max(training_reachable, 1)
            ),
            "batches": batches,
            "loss": total_loss / max(trained, 1),
            "train_top1": top1 / max(trained, 1),
            "validation": validation,
            "selection_metric": selection_metric,
            "seconds": time.perf_counter() - epoch_started,
        }
        history.append(row)
        print(json.dumps(row, ensure_ascii=False), flush=True)
        if selection_metric > best_metric:
            best_metric = selection_metric
            best_epoch = epoch
            torch.save(weights.detach().cpu(), best_path)
        torch.save(
            {
                "schema": "cnime-nextword-r10-shortlist-checkpoint-v1",
                "epoch": epoch + 1,
                "weights": weights.detach(),
                "optimizer": optimizer.state_dict(),
                "history": history,
                "best_metric": best_metric,
                "best_epoch": best_epoch,
            },
            checkpoint_path,
        )

    selected_weights = torch.load(
        best_path, map_location="cpu", weights_only=True
    ).numpy().astype(np.float32)
    model_path = args.out / "shortlist-int8.bin"
    quantization = save_int8_model(model_path, selected_weights)
    quantized = np.frombuffer(
        model_path.read_bytes()[32:], dtype=np.int8
    ).astype(np.float32) * float(quantization["weight_scale"])
    selected_validation = {
        "float": {
            "atec": evaluate_student(selected_weights, atec_validation),
            "bq": evaluate_student(selected_weights, bq_validation),
        },
        "int8": {
            "atec": evaluate_student(quantized, atec_validation),
            "bq": evaluate_student(quantized, bq_validation),
        },
    }
    result = {
        "schema": "cnime-nextword-r10-int8-shortlist-v1",
        "milestone": "M0.8/Q1.5-R10-08",
        "gpu_training_used": True,
        "device_name": torch.cuda.get_device_name(0),
        "full_reachable_train_cases": True,
        "training_position_cap": None,
        "hard_negatives_per_positive": MAX_HARD_NEGATIVES,
        "feature_count": FEATURE_COUNT,
        "batch_size": batch_size,
        "feature_schema":
            "cnime-nextword-r10-sparse-shortlist-features-v1",
        "epochs": epochs,
        "best_epoch": best_epoch,
        "best_selection_metric": best_metric,
        "history": history,
        "validation": selected_validation,
        "atec_test_read": False,
        "seconds": time.perf_counter() - started,
        "quantization": quantization,
        "outputs": {
            "model": evidence(model_path),
            "float_weights": evidence(best_path),
            "checkpoint": evidence(checkpoint_path),
            "teacher_target_cache": evidence(cache_path),
        },
        "inputs": {
            name: evidence(path)
            for name, path in (
                ("protocol_lock", args.protocol_lock),
                ("teacher_model", args.teacher_model),
                ("teacher_metrics", args.teacher_metrics),
                ("train_tokens", args.train_tokens),
                ("r9_inventory", args.r9_inventory),
                ("r10_inventory", args.r10_inventory),
                ("atec_validation", args.atec_validation),
                ("bq_validation", args.bq_validation),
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
