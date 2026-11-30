#!/usr/bin/env python3
"""Distill a masked novel-context teacher over the fixed general candidate pool."""

from __future__ import annotations

import argparse
import json
import math
import random
import statistics
import sys
import time
from collections import Counter, OrderedDict, defaultdict
from pathlib import Path
from typing import Sequence

import numpy as np
import torch
from torch import nn

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.causal_teacher import CausalTeacherConfig, CausalTransformerTeacher
from cnime_train.compact_phrase_index import CompactPhraseIndex
from cnime_train.novel_teacher_distillation import (
    GENERAL_DOMAINS,
    NOVEL_FEATURE_SPLIT,
    ContextPosition,
    VocabularyPolicy,
    expand_schema_one_weights,
    load_vocabulary_policy,
    schema_two_candidate_features,
    select_context_positions,
    split_two_token_term,
)
from cnime_train.phrase_retrieval import sha256_file
from cnime_train.r11_multidomain import (
    FEATURE_COUNT,
    NOVEL_FEATURE_COUNT,
    NOVEL_FEATURE_SCHEMA,
    candidate_pool,
    load_int8_model,
    proxy_heuristic,
    save_int8_model,
)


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


def calibration_scale(calibration: dict[str, object], domain: str) -> float:
    return float(
        calibration.get("domain_residual_scales", {}).get(
            domain, calibration["general_residual_scale"]
        )
    )


def ordered_candidates(
    pool: dict[str, dict[str, int]], maximum: int
) -> list[tuple[str, dict[str, int]]]:
    return [
        (term, sources)
        for _, _, term, sources in sorted(
            (
                (min(sources.values()), -len(sources), term, sources)
                for term, sources in pool.items()
            ),
            key=lambda value: (value[0], value[1], value[2]),
        )[:maximum]
    ]


def build_case(
    index: CompactPhraseIndex,
    row: ContextPosition,
    *,
    domain: str,
    policy: VocabularyPolicy,
    baseline_weights: np.ndarray,
    calibration: dict[str, object],
    maximum_candidates: int,
    split_cache: dict[str, tuple[int, int] | None],
    query_cache: OrderedDict,
) -> dict[str, object] | None:
    if not row.raw_context or any(
        policy.context_id(value) == 0 for value in row.raw_context[-2:]
    ):
        return None
    pool = candidate_pool(
        index,
        domain=domain,
        context=row.raw_context,
        query_cache=query_cache,
    )
    values = []
    for term, sources in ordered_candidates(pool, maximum_candidates * 2):
        if term not in split_cache:
            split_cache[term] = split_two_token_term(term, policy)
        token_pair = split_cache[term]
        if token_pair is None:
            continue
        features = schema_two_candidate_features(
            domain=domain,
            context=row.safe_context,
            term=term,
            sources=sources,
        )
        base_cross = [value for value in features if 4096 <= value < FEATURE_COUNT]
        novel = [value - NOVEL_FEATURE_SPLIT for value in features if value >= NOVEL_FEATURE_SPLIT]
        base_score = proxy_heuristic(sources) + calibration_scale(
            calibration, domain
        ) * float(baseline_weights[np.asarray(base_cross, dtype=np.int64)].sum())
        values.append((term, token_pair, tuple(novel), base_score))
        if len(values) == maximum_candidates:
            break
    if len(values) < 2:
        return None
    gold_index = next(
        (index for index, value in enumerate(values) if value[0] == row.gold_two),
        -1,
    )
    return {
        "context_ids": row.context_ids,
        "candidates": tuple((value[1], value[2], value[3]) for value in values),
        "gold_index": gold_index,
    }


def teacher_phrase_log_probabilities(
    teacher: CausalTransformerTeacher,
    cases: list[dict[str, object]],
    *,
    domain_id: int,
    device: torch.device,
) -> list[torch.Tensor]:
    contexts = torch.full(
        (len(cases), teacher.config.max_context),
        teacher.config.pad_id,
        dtype=torch.long,
        device=device,
    )
    lengths = torch.empty(len(cases), dtype=torch.long, device=device)
    for row, case in enumerate(cases):
        values = tuple(case["context_ids"])[-teacher.config.max_context :]
        contexts[row, : len(values)] = torch.tensor(values, device=device)
        lengths[row] = len(values)
    domains = torch.full(
        (len(cases),), domain_id, dtype=torch.long, device=device
    )
    width = max(len(case["candidates"]) for case in cases)
    first_ids = torch.zeros((len(cases), width), dtype=torch.long, device=device)
    second_ids = torch.zeros_like(first_ids)
    counts = []
    for row, case in enumerate(cases):
        pairs = [value[0] for value in case["candidates"]]
        counts.append(len(pairs))
        first_ids[row, : len(pairs)] = torch.tensor(
            [value[0] for value in pairs], device=device
        )
        second_ids[row, : len(pairs)] = torch.tensor(
            [value[1] for value in pairs], device=device
        )
    with torch.inference_mode(), torch.autocast(
        device_type="cuda", dtype=torch.float16
    ):
        encoded = teacher.encode(contexts, lengths, domains)
        first_scores = teacher.row_candidate_scores(encoded, first_ids)
        second_scores = teacher.row_candidate_scores(encoded, second_ids)
        phrase_scores = first_scores + 0.35 * second_scores
    return [
        phrase_scores[row, :count].float().cpu()
        for row, count in enumerate(counts)
    ]


def tensorize_cached(
    cases: list[dict[str, object]],
    teacher_scores: list[torch.Tensor],
    *,
    temperature: float,
    teacher_weight: float,
    hard_weight: float,
) -> dict[str, torch.Tensor]:
    candidate_width = max(len(case["candidates"]) for case in cases)
    feature_width = max(
        len(value[1]) for case in cases for value in case["candidates"]
    )
    features = torch.zeros(
        (len(cases), candidate_width, feature_width), dtype=torch.int16
    )
    feature_mask = torch.zeros_like(features, dtype=torch.bool)
    candidate_mask = torch.zeros(
        (len(cases), candidate_width), dtype=torch.bool
    )
    base_scores = torch.full(
        (len(cases), candidate_width), -torch.inf, dtype=torch.float32
    )
    targets = torch.zeros_like(base_scores)
    gold = torch.full((len(cases),), -1, dtype=torch.int16)
    for row, (case, scores) in enumerate(zip(cases, teacher_scores, strict=True)):
        count = len(case["candidates"])
        candidate_mask[row, :count] = True
        for column, (_, indices, base_score) in enumerate(case["candidates"]):
            features[row, column, : len(indices)] = torch.tensor(indices)
            feature_mask[row, column, : len(indices)] = True
            base_scores[row, column] = float(base_score)
        teacher_target = torch.softmax(scores / temperature, dim=0)
        baseline_target = torch.softmax(base_scores[row, :count] / temperature, dim=0)
        target = teacher_weight * teacher_target + (1.0 - teacher_weight) * baseline_target
        gold_index = int(case["gold_index"])
        if gold_index >= 0:
            hard = torch.zeros(count)
            hard[gold_index] = 1.0
            target = (1.0 - hard_weight) * target + hard_weight * hard
            gold[row] = gold_index
        targets[row, :count] = target
    return {
        "features": features,
        "feature_mask": feature_mask,
        "candidate_mask": candidate_mask,
        "base_scores": base_scores,
        "targets": targets,
        "gold": gold,
    }


def cache_distillation_cases(
    positions: list[ContextPosition],
    *,
    index: CompactPhraseIndex,
    policy: VocabularyPolicy,
    baseline_weights: np.ndarray,
    calibration: dict[str, object],
    teacher: CausalTransformerTeacher,
    domain_id: int,
    maximum_cases: int,
    maximum_candidates: int,
    batch_cases: int,
    temperature: float,
    teacher_weight: float,
    hard_weight: float,
    device: torch.device,
    cache_root: Path,
    cache_name: str,
) -> tuple[list[Path], dict[str, object]]:
    cache_root.mkdir(parents=True, exist_ok=True)
    manifest_path = cache_root / f"{cache_name}.manifest.json"
    signature = {
        "feature_schema": NOVEL_FEATURE_SCHEMA,
        "feature_count": NOVEL_FEATURE_COUNT,
        "maximum_cases": maximum_cases,
        "maximum_candidates": maximum_candidates,
        "batch_cases": batch_cases,
        "teacher_score_batch_cases": max(batch_cases, 128),
        "temperature": temperature,
        "teacher_weight": teacher_weight,
        "hard_weight": hard_weight,
        "positions": len(positions),
    }
    shards: list[dict[str, object]] = []
    start_position = 0
    counters = Counter()
    if manifest_path.is_file():
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        if (
            manifest.get("schema")
            != "cnime-novel-context-numeric-cache-shards-v1"
            or manifest.get("contains_text") is not False
            or manifest.get("signature") != signature
        ):
            raise ValueError(f"invalid resumable cache manifest: {manifest_path}")
        shards = list(manifest["shards"])
        start_position = int(manifest["next_position"])
        counters.update(
            {name: int(value) for name, value in manifest["counters"].items()}
        )
        for value in shards:
            path = cache_root / str(value["name"])
            if not path.is_file() or sha256_file(path) != value["sha256"]:
                raise ValueError(f"numeric cache shard changed: {path}")
        if manifest.get("complete") is True:
            report = dict(manifest["report"])
            report["resumed"] = True
            return [cache_root / str(value["name"]) for value in shards], report
        print(
            f"resume-{cache_name}-cache position={start_position} "
            f"cases={counters['cases']} shards={len(shards)}",
            flush=True,
        )

    pending = []
    shard_batches: list[dict[str, torch.Tensor]] = []
    split_cache: dict[str, tuple[int, int] | None] = {}
    query_cache: OrderedDict = OrderedDict()
    teacher_score_batch_cases = max(batch_cases, 128)

    def persist(next_position: int, *, complete: bool) -> None:
        nonlocal shard_batches
        if shard_batches:
            shard_path = cache_root / f"{cache_name}-{len(shards):05}.pt"
            temporary = shard_path.with_suffix(".pt.tmp")
            torch.save(shard_batches, temporary)
            temporary.replace(shard_path)
            shards.append(
                {
                    "name": shard_path.name,
                    "bytes": shard_path.stat().st_size,
                    "sha256": sha256_file(shard_path),
                    "batches": len(shard_batches),
                    "cases": sum(
                        int(value["features"].shape[0]) for value in shard_batches
                    ),
                }
            )
            shard_batches = []
        cases = int(counters["cases"])
        report: dict[str, object] = {
            **counters,
            "mean_candidates": int(counters["candidates"]) / max(cases, 1),
            "gold_reachable_fraction": int(counters["gold_reachable"])
            / max(cases, 1),
            "candidate_terms_from_general_index_only": True,
            "text_in_cache": False,
            "shard_count": len(shards),
            "shard_bytes": sum(int(value["bytes"]) for value in shards),
            "resumed": start_position > 0,
        }
        value = {
            "schema": "cnime-novel-context-numeric-cache-shards-v1",
            "contains_text": False,
            "signature": signature,
            "complete": complete,
            "next_position": next_position,
            "counters": dict(counters),
            "shards": shards,
            "report": report,
        }
        temporary_manifest = manifest_path.with_suffix(".json.tmp")
        temporary_manifest.write_text(
            json.dumps(value, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        temporary_manifest.replace(manifest_path)

    def flush() -> None:
        if not pending:
            return
        scores = teacher_phrase_log_probabilities(
            teacher, pending, domain_id=domain_id, device=device
        )
        for start in range(0, len(pending), batch_cases):
            compact = tensorize_cached(
                pending[start : start + batch_cases],
                scores[start : start + batch_cases],
                temperature=temperature,
                teacher_weight=teacher_weight,
                hard_weight=hard_weight,
            )
            shard_batches.append(compact)
            counters["cases"] += int(compact["features"].shape[0])
            counters["candidates"] += int(compact["candidate_mask"].sum())
            counters["gold_reachable"] += int((compact["gold"] >= 0).sum())
        pending.clear()

    next_position = start_position
    for position_index in range(start_position, len(positions)):
        row = positions[position_index]
        domain = GENERAL_DOMAINS[row.priority % len(GENERAL_DOMAINS)]
        case = build_case(
            index,
            row,
            domain=domain,
            policy=policy,
            baseline_weights=baseline_weights,
            calibration=calibration,
            maximum_candidates=maximum_candidates,
            split_cache=split_cache,
            query_cache=query_cache,
        )
        counters["positions_considered"] += 1
        if case is None:
            continue
        pending.append(case)
        if len(pending) == teacher_score_batch_cases:
            flush()
        next_position = position_index + 1
        if len(shard_batches) >= 128:
            persist(next_position, complete=False)
            print(
                f"{cache_name}-cache cases={counters['cases']} "
                f"positions={next_position}/{len(positions)} shards={len(shards)}",
                flush=True,
            )
        if counters["cases"] + len(pending) >= maximum_cases:
            break
    flush()
    persist(next_position, complete=True)
    final_manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    return (
        [cache_root / str(value["name"]) for value in final_manifest["shards"]],
        dict(final_manifest["report"]),
    )


def load_cache_shards(paths: Sequence[Path]) -> list[dict[str, torch.Tensor]]:
    result = []
    for path in paths:
        value = torch.load(path, map_location="cpu", weights_only=False)
        if not isinstance(value, list) or not value:
            raise ValueError(f"invalid numeric cache shard: {path}")
        result.extend(value)
    return result


def train_delta(
    cache: list[dict[str, torch.Tensor]],
    *,
    epochs: int,
    learning_rate: float,
    anchor: float,
    seed: int,
    device: torch.device,
) -> tuple[np.ndarray, list[dict[str, float | int]]]:
    if not cache:
        raise ValueError("cannot train novel residual from an empty cache")
    reachable_masks = [batch["gold"] >= 0 for batch in cache]
    reachable_case_count = sum(int(mask.sum()) for mask in reachable_masks)
    if not reachable_case_count:
        raise ValueError("novel residual cache has no gold-reachable cases")
    gpu_cache: dict[str, torch.Tensor] = {}
    for name, dtype in (
        ("features", torch.long),
        ("feature_mask", torch.float32),
        ("candidate_mask", torch.bool),
        ("base_scores", torch.float32),
        ("targets", torch.float32),
        ("gold", torch.long),
    ):
        # The cache is deliberately persisted as small resumable CPU shards.
        # Consolidating each field once preserves the locked eight-case update
        # order while avoiding five host-to-device copies for every optimizer
        # step.
        values = [
            batch[name][mask]
            for batch, mask in zip(cache, reachable_masks, strict=True)
            if bool(mask.any())
        ]
        shape = list(values[0].shape)
        if name in {"features", "feature_mask"}:
            feature_width = max(value.shape[-1] for value in values)
            values = [
                torch.nn.functional.pad(
                    value, (0, feature_width - value.shape[-1])
                )
                for value in values
            ]
            shape[-1] = feature_width
        merged = torch.cat(values, dim=0)
        gpu_cache[name] = merged.to(device=device, dtype=dtype)
        del merged
    cache.clear()
    batch_ranges = [
        (start, min(start + 8, reachable_case_count))
        for start in range(0, reachable_case_count, 8)
    ]
    delta = nn.Parameter(torch.zeros(NOVEL_FEATURE_COUNT - NOVEL_FEATURE_SPLIT, device=device))
    optimizer = torch.optim.Adam(
        [delta], lr=learning_rate, fused=device.type == "cuda"
    )
    history = []
    for epoch in range(1, epochs + 1):
        order = list(range(len(batch_ranges)))
        random.Random(seed + epoch).shuffle(order)
        total_loss = torch.zeros((), device=device)
        cases = 0
        top1 = torch.zeros((), dtype=torch.long, device=device)
        optimizer_steps = 0
        started = time.perf_counter()
        for index in order:
            start, end = batch_ranges[index]
            features = gpu_cache["features"][start:end]
            feature_mask = gpu_cache["feature_mask"][start:end]
            candidate_mask = gpu_cache["candidate_mask"][start:end]
            bases = gpu_cache["base_scores"][start:end]
            targets = gpu_cache["targets"][start:end]
            scores = bases + (delta[features] * feature_mask).sum(dim=2)
            scores = scores.masked_fill(~candidate_mask, -torch.inf)
            log_probabilities = torch.log_softmax(scores, dim=1)
            # A zero target multiplied by a padded -inf log probability is NaN.
            # Remove padded positions before the multiplication so neither the
            # loss nor its gradient can observe synthetic candidates.
            log_probabilities = log_probabilities.masked_fill(
                ~candidate_mask, 0.0
            )
            loss = -(targets * log_probabilities).sum(dim=1).mean()
            loss = loss + anchor * torch.mean(delta * delta)
            if not torch.isfinite(loss):
                raise FloatingPointError(
                    f"non-finite novel residual loss at epoch {epoch}"
                )
            optimizer.zero_grad(set_to_none=True)
            loss.backward()
            optimizer.step()
            optimizer_steps += 1
            count = features.shape[0]
            total_loss += loss.detach() * count
            cases += count
            top1 += (scores.argmax(dim=1) == targets.argmax(dim=1)).sum()
        row = {
            "epoch": epoch,
            "loss": float(total_loss) / max(cases, 1),
            "teacher_argmax_agreement": int(top1) / max(cases, 1),
            "reachable_cases": cases,
            "optimizer_steps": optimizer_steps,
            "seconds": time.perf_counter() - started,
        }
        history.append(row)
        print(json.dumps(row), flush=True)
    return delta.detach().cpu().numpy().astype(np.float32), history


def evaluate_cache(
    cache: list[dict[str, torch.Tensor]],
    delta: np.ndarray,
    alpha: float,
    activation_margin: float = 0.0,
    maximum_base_margin: float = math.inf,
) -> dict[str, float | int]:
    cases = top1 = top3 = reachable = baseline_top1 = baseline_top3 = 0
    reciprocal = baseline_reciprocal = 0.0
    for batch in cache:
        prepared = batch.get("_evaluation_arrays")
        if prepared is None:
            features = batch["features"].numpy().astype(np.int64)
            mask = batch["feature_mask"].numpy().astype(np.float32)
            prepared = (
                batch["candidate_mask"].numpy(),
                batch["base_scores"].numpy(),
                batch["gold"].numpy(),
                (delta[features] * mask).sum(axis=2),
            )
            batch["_evaluation_arrays"] = prepared
        candidates, bases, gold, residuals = prepared
        scores = bases + alpha * residuals
        for row, gold_index in enumerate(gold):
            if gold_index < 0:
                continue
            width = int(candidates[row].sum())
            if alpha and activation_margin:
                residual_order = np.sort(residuals[row, :width])
                if residual_order[-1] - residual_order[-2] < activation_margin:
                    scores[row, :width] = bases[row, :width]
            if alpha and math.isfinite(maximum_base_margin):
                base_order = np.sort(bases[row, :width])
                if base_order[-1] - base_order[-2] > maximum_base_margin:
                    scores[row, :width] = bases[row, :width]
            reachable += 1
            base_order = np.argsort(-bases[row, :width], kind="stable")
            order = np.argsort(-scores[row, :width], kind="stable")
            base_rank = int(np.where(base_order == gold_index)[0][0]) + 1
            rank = int(np.where(order == gold_index)[0][0]) + 1
            baseline_top1 += int(base_rank == 1)
            baseline_top3 += int(base_rank <= 3)
            baseline_reciprocal += 1.0 / base_rank
            top1 += int(rank == 1)
            top3 += int(rank <= 3)
            reciprocal += 1.0 / rank
            cases += 1
    return {
        "reachable_cases": reachable,
        "baseline_top1": baseline_top1 / max(cases, 1),
        "baseline_top3": baseline_top3 / max(cases, 1),
        "baseline_mrr": baseline_reciprocal / max(cases, 1),
        "top1": top1 / max(cases, 1),
        "top3": top3 / max(cases, 1),
        "mrr": reciprocal / max(cases, 1),
    }


def validation_cases(
    index: CompactPhraseIndex,
    path: Path,
    *,
    policy: VocabularyPolicy,
    baseline_weights: np.ndarray,
    calibration: dict[str, object],
    expected_splits: set[str],
    maximum_cases: int,
) -> list[dict[str, object]]:
    result = []
    split_cache: dict[str, tuple[int, int] | None] = {}
    query_cache: OrderedDict = OrderedDict()
    with path.open(encoding="utf-8") as source:
        for line_number, line in enumerate(source, 1):
            row = json.loads(line)
            if str(row["split"]) not in expected_splits:
                raise ValueError(f"{path}:{line_number}: unexpected split")
            gold = row["gold"].get("two")
            context = tuple(str(value) for value in row["context_tokens"])
            domain = str(row["domain"])
            if gold is None or not context:
                continue
            pool = candidate_pool(
                index,
                domain=domain,
                context=context,
                query_cache=query_cache,
            )
            if str(gold) not in pool:
                continue
            terms = [str(gold), *sorted(term for term in pool if term != gold)]
            candidates = []
            for term in terms:
                sources = pool[term]
                features = schema_two_candidate_features(
                    domain=domain, context=context, term=term, sources=sources
                )
                base_features = [value for value in features if value < FEATURE_COUNT]
                base_cross = [value for value in features if 4096 <= value < FEATURE_COUNT]
                novel = [value - NOVEL_FEATURE_SPLIT for value in features if value >= NOVEL_FEATURE_SPLIT]
                base = (
                    float(
                        baseline_weights[
                            np.asarray(base_features, dtype=np.int64)
                        ].sum()
                    )
                    if domain == "bank-query"
                    else proxy_heuristic(sources)
                    + calibration_scale(calibration, domain)
                    * float(baseline_weights[np.asarray(base_cross, dtype=np.int64)].sum())
                )
                candidates.append((novel, base))
            result.append({"domain": domain, "candidates": candidates})
            if maximum_cases and len(result) >= maximum_cases:
                break
    return result


def evaluate_validation(
    cases: list[dict[str, object]],
    delta: np.ndarray,
    alpha: float,
    activation_margin: float = 0.0,
    maximum_base_margin: float = math.inf,
) -> dict[str, object]:
    domains: dict[str, Counter[str]] = defaultdict(Counter)
    for case in cases:
        domain = str(case["domain"])
        cached_residuals = case.get("_novel_residuals")
        if cached_residuals is None:
            cached_residuals = [
                float(delta[np.asarray(features)].sum())
                for features, _ in case["candidates"]
            ]
            case["_novel_residuals"] = cached_residuals
        residuals = list(cached_residuals)
        active = domain != "bank-query" and alpha != 0.0
        if active and activation_margin:
            residual_order = sorted(residuals, reverse=True)
            active = residual_order[0] - residual_order[1] >= activation_margin
        if active and math.isfinite(maximum_base_margin):
            base_order = sorted(
                (float(base) for _, base in case["candidates"]), reverse=True
            )
            active = base_order[0] - base_order[1] <= maximum_base_margin
        scores = [
            float(base) + (alpha * residual if active else 0.0)
            for residual, (_, base) in zip(
                residuals, case["candidates"], strict=True
            )
        ]
        order = sorted(range(len(scores)), key=lambda value: (-scores[value], value))
        rank = order.index(0) + 1
        domains[domain]["cases"] += 1
        domains[domain]["top1"] += int(rank == 1)
        domains[domain]["top3"] += int(rank <= 3)
        domains[domain]["mrr"] += round(1_000_000 / rank)
    output = {}
    for domain, values in sorted(domains.items()):
        count = values["cases"]
        output[domain] = {
            "reachable_cases": count,
            "top1": values["top1"] / count,
            "top3": values["top3"] / count,
            "mrr": values["mrr"] / 1_000_000 / count,
        }
    macro = {
        metric: statistics.mean(float(value[metric]) for value in output.values())
        for metric in ("top1", "top3", "mrr")
    }
    return {"domains": output, "macro": macro}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--protocol-lock",
        type=Path,
        default=ROOT / "experiments/nextword-novel-distillation/protocol.v2.lock.json",
    )
    parser.add_argument("--teacher", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--maximum-train-cases", type=int)
    parser.add_argument("--maximum-validation-cases", type=int)
    args = parser.parse_args()
    if (args.out / "metrics.json").exists():
        parser.error(f"completed --out already exists: {args.out}")
    if not torch.cuda.is_available():
        parser.error("novel teacher distillation requires CUDA")
    lock = json.loads(args.protocol_lock.read_text(encoding="utf-8"))
    if lock.get("schema") not in {
        "cnime-nextword-novel-context-distillation-protocol-lock-v1",
        "cnime-nextword-novel-context-distillation-protocol-lock-v2",
    }:
        raise ValueError("invalid novel distillation lock")
    teacher_metrics = json.loads((args.teacher / "metrics.json").read_text(encoding="utf-8"))
    if (
        teacher_metrics.get("schema") != "cnime-novel-context-teacher-v1"
        or teacher_metrics["source_policy"].get("novel_test_read") is not False
        or teacher_metrics.get("smoke_mode") != args.smoke
        or sha256_file(args.teacher / "model.pt")
        != teacher_metrics["outputs"]["model"]["sha256"]
    ):
        raise ValueError("unsafe or mismatched novel context teacher")
    inputs = lock["inputs"]
    paths = {
        name: verify_input(ROOT, inputs[name])
        for name in (
            "vocabulary",
            "novel_train",
            "novel_validation",
            "general_phrase_index",
            "baseline_student",
            "baseline_calibration",
            "general_validation",
            "bank_validation",
            "atec_validation",
        )
    }
    student = lock["student_distillation"]
    if (
        int(student["feature_schema"]) != NOVEL_FEATURE_SCHEMA
        or int(student["feature_count"]) != NOVEL_FEATURE_COUNT
        or list(student["novel_residual_partition"])
        != [NOVEL_FEATURE_SPLIT, NOVEL_FEATURE_COUNT]
    ):
        raise ValueError("protocol and compiled schema-2 feature layout disagree")
    teacher_training = lock["teacher_training"]
    maximum_train = 512 if args.smoke else int(student["maximum_train_cases"])
    maximum_validation = 512 if args.smoke else int(student["maximum_validation_cases"])
    if args.maximum_train_cases is not None:
        if args.maximum_train_cases <= 0 or args.maximum_train_cases > maximum_train:
            parser.error("--maximum-train-cases must reduce the locked maximum")
        maximum_train = args.maximum_train_cases
    if args.maximum_validation_cases is not None:
        if (
            args.maximum_validation_cases <= 0
            or args.maximum_validation_cases > maximum_validation
        ):
            parser.error("--maximum-validation-cases must reduce the locked maximum")
        maximum_validation = args.maximum_validation_cases
    research_case_override = (
        args.maximum_train_cases is not None
        or args.maximum_validation_cases is not None
    )
    maximum_candidates = 32 if args.smoke else int(student["maximum_candidates_per_case"])
    position_multiplier = 8
    policy = load_vocabulary_policy(
        paths["vocabulary"],
        minimum_context_count=int(teacher_training["minimum_context_count"]),
        minimum_target_count=int(teacher_training["minimum_target_count"]),
    )
    train_positions, train_sampling = select_context_positions(
        paths["novel_train"],
        policy,
        maximum_positions=maximum_train * position_multiplier,
        max_context=16,
        seed=int(student["seed"]),
        purpose="student-train",
    )
    validation_positions, validation_sampling = select_context_positions(
        paths["novel_validation"],
        policy,
        maximum_positions=maximum_validation * position_multiplier,
        max_context=16,
        seed=int(student["seed"]) + 1,
        purpose="student-validation",
    )
    baseline_weights, baseline_header = load_int8_model(paths["baseline_student"])
    if baseline_header["feature_schema"] != 1 or len(baseline_weights) != FEATURE_COUNT:
        raise ValueError("novel distillation requires the selected R11 schema-1 baseline")
    calibration = json.loads(paths["baseline_calibration"].read_text(encoding="utf-8"))
    teacher_config = CausalTeacherConfig.from_dict(
        json.loads((args.teacher / "config.json").read_text(encoding="utf-8"))
    )
    teacher_domains = json.loads((args.teacher / "domains.json").read_text(encoding="utf-8"))[
        "domain_order"
    ]
    domain_id = teacher_domains.index(teacher_training["new_domain"])
    device = torch.device("cuda")
    teacher = CausalTransformerTeacher(teacher_config).to(device)
    teacher.load_state_dict(
        {
            name: value.to(device)
            for name, value in torch.load(
                args.teacher / "model.pt", map_location="cpu", weights_only=True
            ).items()
        }
    )
    teacher.eval()
    for parameter in teacher.parameters():
        parameter.requires_grad_(False)
    args.out.mkdir(parents=True, exist_ok=True)
    cache_root = args.out / "numeric-cache"
    started = time.perf_counter()
    with CompactPhraseIndex(paths["general_phrase_index"]) as index:
        print("caching-numeric-train-targets", flush=True)
        train_shards, train_cache_report = cache_distillation_cases(
            train_positions,
            index=index,
            policy=policy,
            baseline_weights=baseline_weights,
            calibration=calibration,
            teacher=teacher,
            domain_id=domain_id,
            maximum_cases=maximum_train,
            maximum_candidates=maximum_candidates,
            batch_cases=int(student["batch_cases"]),
            temperature=float(student["teacher_temperature"]),
            teacher_weight=float(student["teacher_soft_weight"]),
            hard_weight=float(student["hard_label_weight"]),
            device=device,
            cache_root=cache_root,
            cache_name="train",
        )
        print("caching-numeric-validation-targets", flush=True)
        validation_shards, validation_cache_report = cache_distillation_cases(
            validation_positions,
            index=index,
            policy=policy,
            baseline_weights=baseline_weights,
            calibration=calibration,
            teacher=teacher,
            domain_id=domain_id,
            maximum_cases=maximum_validation,
            maximum_candidates=maximum_candidates,
            batch_cases=int(student["batch_cases"]),
            temperature=float(student["teacher_temperature"]),
            teacher_weight=float(student["teacher_soft_weight"]),
            hard_weight=float(student["hard_label_weight"]),
            device=device,
            cache_root=cache_root,
            cache_name="validation",
        )
        if not train_shards or not validation_shards:
            raise ValueError("general candidate pool produced no distillation cases")
        train_cache = load_cache_shards(train_shards)
        validation_cache = load_cache_shards(validation_shards)
        delta, history = train_delta(
            train_cache,
            epochs=1 if args.smoke else int(student["epochs"]),
            learning_rate=float(student["learning_rate"]),
            anchor=float(student["anchor"]),
            seed=int(student["seed"]),
            device=device,
        )
        general_limit = 256 if args.smoke else 4096
        general_cases = validation_cases(
            index,
            paths["general_validation"],
            policy=policy,
            baseline_weights=baseline_weights,
            calibration=calibration,
            expected_splits={"validation"},
            maximum_cases=general_limit,
        )
        bank_cases = validation_cases(
            index,
            paths["bank_validation"],
            policy=policy,
            baseline_weights=baseline_weights,
            calibration=calibration,
            expected_splits={"r9-validation"},
            maximum_cases=0 if not args.smoke else 128,
        )
        atec_cases = validation_cases(
            index,
            paths["atec_validation"],
            policy=policy,
            baseline_weights=baseline_weights,
            calibration=calibration,
            expected_splits={"r10-validation"},
            maximum_cases=0 if not args.smoke else 128,
        )
    novel_maximum = float(np.abs(delta).max())
    selection_novel_scale = novel_maximum / 127.0 if novel_maximum else 1.0
    selection_delta = (
        np.clip(np.rint(delta / selection_novel_scale), -127, 127)
        .astype(np.int8)
        .astype(np.float32)
        * selection_novel_scale
    )
    baseline_general = evaluate_validation(general_cases, selection_delta, 0.0)
    baseline_bank = evaluate_validation(bank_cases, selection_delta, 0.0)
    baseline_atec = evaluate_validation(atec_cases, selection_delta, 0.0)
    gate = lock["promotion_gate"]
    grid = []
    calibration_grid = [(0.0, 0.0, math.inf)] + [
        (alpha, activation_margin, maximum_base_margin)
        for alpha in (0.0625, 0.125, 0.25, 0.5, 1.0)
        for activation_margin in (0.5, 0.75, 1.0, 1.25, 1.5)
        for maximum_base_margin in (0.01, 0.025, 0.05, 0.1, 0.25)
    ]
    for alpha, activation_margin, maximum_base_margin in calibration_grid:
        novel = evaluate_cache(
            validation_cache,
            selection_delta,
            alpha,
            activation_margin,
            maximum_base_margin,
        )
        general = evaluate_validation(
            general_cases,
            selection_delta,
            alpha,
            activation_margin,
            maximum_base_margin,
        )
        bank = evaluate_validation(bank_cases, selection_delta, alpha)
        atec = evaluate_validation(atec_cases, selection_delta, alpha)
        domain_deltas = {
            domain: float(general["domains"][domain]["top1"])
            - float(baseline_general["domains"][domain]["top1"])
            for domain in general["domains"]
        }
        checks = {
            "novel_top1": float(novel["top1"]) - float(novel["baseline_top1"])
            >= (0.0 if args.smoke else float(gate["minimum_novel_validation_top1_delta"])),
            "general_macro": float(general["macro"]["top1"])
            - float(baseline_general["macro"]["top1"])
            >= float(gate["minimum_general_macro_top1_delta"]),
            "general_worst": min(domain_deltas.values(), default=0.0)
            >= float(gate["minimum_general_worst_domain_top1_delta"]),
            "bank_exact": bank == baseline_bank,
            "atec": float(atec["macro"]["top1"])
            - float(baseline_atec["macro"]["top1"])
            >= float(gate["minimum_atec_top1_delta"]),
        }
        grid.append(
            {
                "alpha": alpha,
                "activation_margin": activation_margin,
                "maximum_base_margin": (
                    None
                    if not math.isfinite(maximum_base_margin)
                    else maximum_base_margin
                ),
                "novel": novel,
                "general": general,
                "bank": bank,
                "atec": atec,
                "domain_top1_delta": domain_deltas,
                "checks": checks,
                "eligible": all(checks.values()),
            }
        )
    eligible = [value for value in grid if value["eligible"]]
    selected = max(
        eligible,
        key=lambda value: (
            float(value["novel"]["top1"]),
            float(value["novel"]["mrr"]),
            -float(value["alpha"]),
            float(value["activation_margin"]),
            -float(value["maximum_base_margin"] or math.inf),
        ),
        default=grid[0],
    )
    combined = expand_schema_one_weights(baseline_weights)
    combined[NOVEL_FEATURE_SPLIT:] = delta
    model_path = args.out / "shortlist-int8.bin"
    quantization = save_int8_model(
        model_path, combined, feature_schema=NOVEL_FEATURE_SCHEMA
    )
    loaded, header = load_int8_model(model_path)
    base_bytes_match = model_path.read_bytes()[36 : 36 + FEATURE_COUNT] == (
        paths["baseline_student"].read_bytes()[32 : 32 + FEATURE_COUNT]
    )
    calibration_path = args.out / "fusion-calibration.json"
    calibration_path.write_text(
        json.dumps(
            {
                **calibration,
                "milestone": str(lock["milestone"]),
                "feature_schema": NOVEL_FEATURE_SCHEMA,
                "novel_residual_scale": float(selected["alpha"]),
                "novel_activation_margin": float(
                    selected["activation_margin"]
                ),
                "novel_maximum_base_margin": selected[
                    "maximum_base_margin"
                ],
                "domain_novel_residual_scales": {},
                "bank_query_policy": "schema-2 novel partition structurally excluded",
                "ranker_sha256": sha256_file(model_path),
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    release_parameter_gates = {
        "selection_eligible": bool(selected["eligible"]),
        "bank_base_quantized_bytes_match": base_bytes_match,
        "ranker_size": model_path.stat().st_size
        <= int(gate["maximum_ranker_bytes"]),
        "training_loss_finite": all(
            math.isfinite(float(row["loss"])) for row in history
        ),
    }
    status = (
        "promotion-candidate"
        if all(release_parameter_gates.values())
        and not args.smoke
        and not research_case_override
        else "research-only"
    )
    result = {
        "schema": "cnime-novel-context-student-distillation-v2",
        "milestone": str(lock["milestone"]),
        "status": status,
        "smoke_mode": args.smoke,
        "research_case_override": research_case_override,
        "gpu_teacher_scoring_used": True,
        "device_name": torch.cuda.get_device_name(0),
        "candidate_membership_mutation": False,
        "novel_test_read": False,
        "teacher_release_eligible": False,
        "teacher_phrase_scoring": "single-context first-token logit plus 0.35 second-token auxiliary logit",
        "student_training_scope": "gold-reachable candidates from fixed general index only",
        "selection_uses_quantized_delta": True,
        "numeric_student_release_eligible": False,
        "release_parameter_gates": release_parameter_gates,
        "remaining_release_gates": [
            "restricted-content audit",
            "Python/Rust schema-2 parity",
            "Rust resource gate",
            "untouched frozen confirmation",
            "isolated product shadow and rollback",
        ],
        "sampling": {
            "train": train_sampling,
            "validation": validation_sampling,
        },
        "cache": {
            "train": train_cache_report,
            "validation": validation_cache_report,
            "train_manifest": evidence(cache_root / "train.manifest.json"),
            "validation_manifest": evidence(
                cache_root / "validation.manifest.json"
            ),
            "shards": [
                evidence(path) for path in (*train_shards, *validation_shards)
            ],
        },
        "training_history": history,
        "selection_grid": grid,
        "selected": selected,
        "bank_base_quantized_bytes_match": base_bytes_match,
        "model_header": header,
        "quantization": quantization,
        "seconds": time.perf_counter() - started,
        "inputs": {
            **{name: evidence(path) for name, path in paths.items()},
            "teacher_model": evidence(args.teacher / "model.pt"),
            "teacher_metrics": evidence(args.teacher / "metrics.json"),
            "protocol_lock": evidence(args.protocol_lock),
        },
        "outputs": {
            "model": evidence(model_path),
            "calibration": evidence(calibration_path),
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
