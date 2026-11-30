#!/usr/bin/env python3
"""Train the R11 shared multi-domain INT8 shortlist ranker."""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import math
import pickle
import random
import statistics
import subprocess
import sys
import threading
import time
from collections import Counter, defaultdict
from pathlib import Path

import numpy as np
import torch
from torch import nn

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.compact_phrase_index import CompactPhraseIndex
from cnime_train.r11_multidomain import (
    FEATURE_COUNT,
    FEATURE_SCHEMA,
    LEGACY_FEATURE_COUNT,
    TrainingCase,
    build_training_case,
    candidate_features,
    candidate_pool,
    load_int8_model,
    proxy_heuristic,
    residual_features,
    save_int8_model,
    stable_position,
)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


class UtilizationSampler:
    def __init__(self) -> None:
        self.stop = threading.Event()
        self.gpu: list[float] = []
        self.memory: list[float] = []
        self.cpu: list[float] = []
        self.thread = threading.Thread(target=self._run, daemon=True)

    def __enter__(self) -> "UtilizationSampler":
        self.thread.start()
        return self

    def __exit__(self, *_: object) -> None:
        self.stop.set()
        self.thread.join(timeout=15)

    def _run(self) -> None:
        try:
            import psutil
        except ImportError:
            psutil = None
        while not self.stop.wait(10):
            if psutil is not None:
                self.cpu.append(float(psutil.cpu_percent(interval=None)) / 100.0)
            try:
                result = subprocess.run(
                    [
                        "nvidia-smi",
                        "--query-gpu=utilization.gpu,memory.used,memory.total",
                        "--format=csv,noheader,nounits",
                    ],
                    check=True,
                    capture_output=True,
                    text=True,
                    timeout=5,
                )
                values = result.stdout.splitlines()[0].split(",")
                self.gpu.append(float(values[0].strip()) / 100.0)
                used, total = float(values[1]), float(values[2])
                self.memory.append(used / total if total else 0.0)
            except (OSError, subprocess.SubprocessError, ValueError, IndexError):
                pass

    def report(self) -> dict[str, object]:
        def summarize(values: list[float]) -> dict[str, float | int] | None:
            if not values:
                return None
            return {
                "samples": len(values),
                "median": statistics.median(values),
                "maximum": max(values),
            }

        return {
            "gpu_utilization": summarize(self.gpu),
            "gpu_memory_utilization": summarize(self.memory),
            "cpu_utilization": summarize(self.cpu),
        }


def domain_ranges(stage: dict[str, object]) -> list[tuple[int, str]]:
    total = 0
    result = []
    for source in stage["splits"]["train"]["sources"]:
        total += int(source["lines"])
        result.append((total, str(source["domain"])))
    return result


def domain_at(line_index: int, ranges: list[tuple[int, str]]) -> str:
    for upper, domain in ranges:
        if line_index < upper:
            return domain
    raise ValueError("training line exceeds locked domain ranges")


def iter_training_cases(
    index: CompactPhraseIndex,
    *,
    path: Path,
    domains: list[str],
    ranges: list[tuple[int, str]] | None,
    fixed_domain: str | None,
    maximum_sentences: int,
    counters: Counter[str],
):
    with path.open(encoding="utf-8") as source:
        for sentence_index, line in enumerate(source):
            if maximum_sentences and sentence_index >= maximum_sentences:
                break
            counters["sentences"] += 1
            domain = (
                fixed_domain
                if fixed_domain is not None
                else domain_at(sentence_index, ranges or [])
            )
            tokens = line.split()
            position = stable_position(domain, sentence_index, tokens)
            if position is None:
                counters["short_sentences"] += 1
                continue
            counters["sampled_positions"] += 1
            context = tokens[max(0, position - 4) : position]
            case = build_training_case(
                index,
                domains=domains,
                domain=domain,
                context=context,
                gold="".join(tokens[position : position + 2]),
            )
            if case is None:
                counters["unreachable"] += 1
                continue
            counters["reachable"] += 1
            counters["negatives"] += len(case.negatives)
            counters["cross_domain_negatives"] += case.cross_domain_negatives
            counters[f"domain:{domain}"] += 1
            yield case


def prepare_cache_worker(
    index_path: Path,
    train_path: Path,
    domains: list[str],
    domain: str,
    maximum_sentences: int,
    cache_root: Path,
    worker_id: int,
) -> dict[str, object]:
    counters: Counter[str] = Counter()
    files = []
    pending = []
    with CompactPhraseIndex(index_path) as index:
        stream = iter_training_cases(
            index,
            path=train_path,
            domains=domains,
            ranges=None,
            fixed_domain=domain,
            maximum_sentences=maximum_sentences,
            counters=counters,
        )
        for case in stream:
            pending.append(case)
            if len(pending) < 4096:
                continue
            path = cache_root / (
                f"worker-{worker_id:02}-cases-{len(files):05}.pkl"
            )
            with path.open("wb") as sink:
                pickle.dump(pending, sink, protocol=pickle.HIGHEST_PROTOCOL)
            files.append(path)
            pending.clear()
    if pending:
        path = cache_root / (
            f"worker-{worker_id:02}-cases-{len(files):05}.pkl"
        )
        with path.open("wb") as sink:
            pickle.dump(pending, sink, protocol=pickle.HIGHEST_PROTOCOL)
        files.append(path)
    return {
        "domain": domain,
        "counters": dict(counters),
        "files": [str(path) for path in files],
    }


def prepare_cache_parallel(
    *,
    index_path: Path,
    stage: dict[str, object],
    domain_train_root: Path,
    financial_train: Path,
    domains: list[str],
    maximum_general_sentences: int,
    maximum_financial_sentences: int,
    cache_root: Path,
    workers: int,
) -> dict[str, object]:
    tasks = []
    for source in stage["splits"]["train"]["sources"]:
        domain = str(source["domain"])
        tasks.append(
            (
                domain_train_root / f"{domain}.tokens.txt",
                domain,
                maximum_general_sentences,
            )
        )
    tasks.append(
        (financial_train, "bank-query", maximum_financial_sentences)
    )
    for path, _, _ in tasks:
        if not path.is_file():
            raise ValueError(f"missing parallel R11 train source: {path}")
    started = time.perf_counter()
    results = []
    with concurrent.futures.ProcessPoolExecutor(
        max_workers=min(workers, len(tasks))
    ) as executor:
        futures = [
            executor.submit(
                prepare_cache_worker,
                index_path,
                path,
                domains,
                domain,
                maximum,
                cache_root,
                worker_id,
            )
            for worker_id, (path, domain, maximum) in enumerate(tasks)
        ]
        for future in concurrent.futures.as_completed(futures):
            result = future.result()
            results.append(result)
            print(
                "prepared "
                f"domain={result['domain']} "
                f"reachable={result['counters'].get('reachable', 0)} "
                f"files={len(result['files'])}",
                flush=True,
            )
    counters: Counter[str] = Counter()
    paths = []
    for result in results:
        counters.update(result["counters"])
        paths.extend(Path(value) for value in result["files"])
    file_domains = {
        Path(value).name: str(result["domain"])
        for result in results
        for value in result["files"]
    }
    files = [
        {
            "name": path.name,
            "domain": file_domains[path.name],
            "bytes": path.stat().st_size,
            "sha256": sha256_file(path),
        }
        for path in sorted(paths)
    ]
    manifest = {
        "schema": "cnime-nextword-r11-training-case-cache-v1",
        "feature_count": FEATURE_COUNT,
        "feature_schema": FEATURE_SCHEMA,
        "parallel_workers": min(workers, len(tasks)),
        "seconds": time.perf_counter() - started,
        "counters": dict(counters),
        "files": files,
    }
    (cache_root / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return manifest


def tensorize(
    cases: list[TrainingCase], device: torch.device
) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor]:
    candidate_counts = [1 + len(case.negatives) for case in cases]
    width = max(
        len(features)
        for case in cases
        for features in (case.positive, *case.negatives)
    )
    candidate_total = sum(candidate_counts)
    indices = torch.zeros(
        (candidate_total, width), dtype=torch.long, device=device
    )
    mask = torch.zeros(
        (candidate_total, width), dtype=torch.float32, device=device
    )
    base_scores = torch.empty(
        candidate_total, dtype=torch.float32, device=device
    )
    cursor = 0
    for case_index, case in enumerate(cases):
        for features, base_score in zip(
            (case.positive, *case.negatives),
            (case.positive_base, *case.negative_bases),
            strict=True,
        ):
            indices[cursor, : len(features)] = torch.tensor(
                features, dtype=torch.long, device=device
            )
            mask[cursor, : len(features)] = 1.0
            base_scores[cursor] = base_score
            cursor += 1
    return indices, mask, base_scores


def train_batch(
    weights: nn.Parameter,
    optimizer: torch.optim.Optimizer,
    initial: torch.Tensor,
    cases: list[TrainingCase],
    *,
    anchor: float,
) -> tuple[float, int]:
    indices, mask, base_scores = tensorize(cases, weights.device)
    scores = (weights[indices] * mask).sum(dim=1) + base_scores
    losses = []
    cursor = 0
    correct = 0
    for case_index, case in enumerate(cases):
        width = 1 + len(case.negatives)
        values = scores[cursor : cursor + width]
        losses.append(torch.nn.functional.softplus(values[1:] - values[0]).mean())
        correct += int(values[0].detach() >= values[1:].detach().max())
        cursor += width
    loss = torch.stack(losses).mean()
    loss = loss + anchor * torch.mean((weights - initial) ** 2)
    optimizer.zero_grad(set_to_none=True)
    loss.backward()
    optimizer.step()
    return float(loss.detach()), correct


def validation_cases(
    index: CompactPhraseIndex,
    path: Path,
    *,
    expected_splits: set[str],
    maximum_cases: int,
) -> list[tuple[str, list[list[int]], list[float]]]:
    result = []
    with path.open(encoding="utf-8") as source:
        for line_number, line in enumerate(source, 1):
            row = json.loads(line)
            if str(row["split"]) not in expected_splits:
                raise ValueError(f"{path}:{line_number}: unexpected split")
            gold = row["gold"].get("two")
            context = [str(value) for value in row["context_tokens"]]
            domain = str(row["domain"])
            if gold is None or not context:
                continue
            pool = candidate_pool(index, domain=domain, context=context)
            if str(gold) not in pool:
                continue
            ordered = [str(gold), *sorted(term for term in pool if term != gold)]
            result.append(
                (
                    domain,
                    [
                        residual_features(
                            domain,
                            candidate_features(
                                domain=domain,
                                context=context,
                                term=term,
                                sources=pool[term],
                            ),
                        )
                        for term in ordered
                    ],
                    [
                        (
                            0.0
                            if domain == "bank-query"
                            else proxy_heuristic(pool[term])
                        )
                        for term in ordered
                    ],
                )
            )
            if maximum_cases and len(result) >= maximum_cases:
                break
    return result


def evaluate(
    weights: np.ndarray,
    cases: list[tuple[str, list[list[int]], list[float]]],
) -> dict[str, object]:
    domains: dict[str, Counter[str]] = defaultdict(Counter)
    for domain, candidates, bases in cases:
        scores = [
            float(weights[np.asarray(features, dtype=np.int64)].sum())
            + base
            for features, base in zip(candidates, bases, strict=True)
        ]
        order = sorted(range(len(scores)), key=lambda value: (-scores[value], value))
        rank = order.index(0) + 1
        domains[domain]["cases"] += 1
        domains[domain]["top1"] += int(rank == 1)
        domains[domain]["top3"] += int(rank <= 3)
        domains[domain]["mrr_micro"] += round(1_000_000 / rank)
    output = {}
    for domain, values in sorted(domains.items()):
        count = values["cases"]
        output[domain] = {
            "reachable_cases": count,
            "top1": values["top1"] / count,
            "top3": values["top3"] / count,
            "mean_reciprocal_rank": values["mrr_micro"] / 1_000_000 / count,
        }
    macro = {
        metric: statistics.mean(float(value[metric]) for value in output.values())
        for metric in ("top1", "top3", "mean_reciprocal_rank")
    }
    return {"domains": output, "macro": macro}


def evidence(path: Path) -> dict[str, object]:
    return {
        "path": str(path.resolve()),
        "bytes": path.stat().st_size,
        "sha256": sha256_file(path),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--protocol-lock", type=Path, required=True)
    parser.add_argument("--stage-manifest", type=Path, required=True)
    parser.add_argument("--general-train", type=Path, required=True)
    parser.add_argument("--financial-train", type=Path, required=True)
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--baseline-ranker", type=Path, required=True)
    parser.add_argument("--general-validation", type=Path, required=True)
    parser.add_argument("--bq-validation", type=Path, required=True)
    parser.add_argument("--atec-validation", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--device", choices=("auto", "cpu", "cuda"), default="auto")
    parser.add_argument("--epochs", type=int, default=5)
    parser.add_argument("--batch-size", type=int, default=256)
    parser.add_argument("--learning-rate", type=float, default=0.002)
    parser.add_argument("--anchor", type=float, default=0.002)
    parser.add_argument("--maximum-general-sentences", type=int, default=0)
    parser.add_argument("--maximum-financial-sentences", type=int, default=0)
    parser.add_argument("--maximum-validation-cases", type=int, default=0)
    parser.add_argument("--cache-root", type=Path)
    parser.add_argument("--prepare-workers", type=int, default=1)
    parser.add_argument("--domain-train-root", type=Path)
    args = parser.parse_args()
    if args.epochs <= 0 or args.batch_size <= 0:
        parser.error("training bounds must be positive")
    args.out.mkdir(parents=True, exist_ok=True)
    cache_root = args.cache_root or (args.out / "case-cache")
    cache_root.mkdir(parents=True, exist_ok=True)
    lock = json.loads(args.protocol_lock.read_text(encoding="utf-8"))
    if (
        lock.get("schema")
        != "cnime-nextword-r11-multidomain-ranker-protocol-lock-v1"
        or lock["training_contract"]["feature_count"] != FEATURE_COUNT
    ):
        raise ValueError("invalid R11 protocol lock")
    stage = json.loads(args.stage_manifest.read_text(encoding="utf-8"))
    domains = [str(value) for value in stage["domain_order"]]
    domains.append("bank-query")
    ranges = domain_ranges(stage)
    parallel_cache = None
    if args.prepare_workers > 1:
        if args.domain_train_root is None:
            parser.error("--prepare-workers > 1 requires --domain-train-root")
        parallel_cache = prepare_cache_parallel(
            index_path=args.index,
            stage=stage,
            domain_train_root=args.domain_train_root,
            financial_train=args.financial_train,
            domains=domains,
            maximum_general_sentences=args.maximum_general_sentences,
            maximum_financial_sentences=args.maximum_financial_sentences,
            cache_root=cache_root,
            workers=args.prepare_workers,
        )
    baseline_weights, baseline_header = load_int8_model(args.baseline_ranker)
    if (
        baseline_header["feature_count"] != LEGACY_FEATURE_COUNT
        or baseline_header["feature_schema"] != 0
    ):
        raise ValueError("R11 must initialize from the selected legacy R10 ranker")
    requested = args.device
    device = torch.device(
        "cuda"
        if requested == "cuda" or (requested == "auto" and torch.cuda.is_available())
        else "cpu"
    )
    if requested == "cuda" and device.type != "cuda":
        parser.error("CUDA requested but unavailable")
    initial_array = np.zeros(FEATURE_COUNT, dtype=np.float32)
    initial_array[:LEGACY_FEATURE_COUNT] = baseline_weights
    initial = torch.tensor(initial_array, dtype=torch.float32, device=device)
    weights = nn.Parameter(initial.clone())
    optimizer = torch.optim.AdamW([weights], lr=args.learning_rate)
    history = []
    total_started = time.perf_counter()
    best_metric = -math.inf
    best_epoch = 0
    best_weights = initial_array.copy()
    smoke_mode = bool(
        args.maximum_general_sentences or args.maximum_financial_sentences
    )
    with CompactPhraseIndex(args.index) as index, UtilizationSampler() as sampler:
        validation = [
            *validation_cases(
                index,
                args.general_validation,
                expected_splits={"validation"},
                maximum_cases=args.maximum_validation_cases,
            ),
            *validation_cases(
                index,
                args.bq_validation,
                expected_splits={"r9-validation"},
                maximum_cases=args.maximum_validation_cases,
            ),
            *validation_cases(
                index,
                args.atec_validation,
                expected_splits={"r10-validation"},
                maximum_cases=args.maximum_validation_cases,
            ),
        ]
        baseline_validation = evaluate(initial_array, validation)
        cache_manifest = parallel_cache
        for epoch in range(1, args.epochs + 1):
            counters: Counter[str] = (
                Counter()
                if cache_manifest is None
                else Counter(cache_manifest["counters"])
            )
            counters["trained_cases_epoch"] = 0
            pending: list[TrainingCase] = []
            cache_pending: list[TrainingCase] = []
            cache_files = []
            epoch_loss = 0.0
            epoch_batches = 0
            epoch_correct = 0
            epoch_started = time.perf_counter()
            if cache_manifest is None:
                streams = (
                    iter_training_cases(
                        index,
                        path=args.general_train,
                        domains=domains,
                        ranges=ranges,
                        fixed_domain=None,
                        maximum_sentences=args.maximum_general_sentences,
                        counters=counters,
                    ),
                    iter_training_cases(
                        index,
                        path=args.financial_train,
                        domains=domains,
                        ranges=None,
                        fixed_domain="bank-query",
                        maximum_sentences=args.maximum_financial_sentences,
                        counters=counters,
                    ),
                )
            else:
                def cached_stream(path: Path):
                    with path.open("rb") as source:
                        yield from pickle.load(source)

                cached_files = list(cache_manifest["files"])
                if all("domain" in value for value in cached_files):
                    domain_counts = {
                        domain: max(
                            1,
                            int(cache_manifest["counters"].get(
                                f"domain:{domain}", 0
                            )),
                        )
                        for domain in domains
                    }
                    maximum = max(domain_counts.values())
                    balanced = []
                    for value in cached_files:
                        count = domain_counts[str(value["domain"])]
                        repeats = min(
                            8,
                            max(1, math.ceil(math.sqrt(maximum / count))),
                        )
                        balanced.extend([value] * repeats)
                    random.Random(2026072967 + epoch).shuffle(balanced)
                    cached_files = balanced
                streams = tuple(
                    cached_stream(cache_root / str(value["name"]))
                    for value in cached_files
                )
            for stream in streams:
                for case in stream:
                    counters["trained_cases_epoch"] += 1
                    if cache_manifest is None:
                        cache_pending.append(case)
                        if len(cache_pending) >= 4096:
                            cache_path = cache_root / (
                                f"cases-{len(cache_files):05}.pkl"
                            )
                            with cache_path.open("wb") as sink:
                                pickle.dump(
                                    cache_pending,
                                    sink,
                                    protocol=pickle.HIGHEST_PROTOCOL,
                                )
                            cache_files.append(cache_path)
                            cache_pending.clear()
                    pending.append(case)
                    if len(pending) < args.batch_size:
                        continue
                    loss, correct = train_batch(
                        weights,
                        optimizer,
                        initial,
                        pending,
                        anchor=args.anchor,
                    )
                    epoch_loss += loss
                    epoch_correct += correct
                    epoch_batches += 1
                    pending.clear()
                    if epoch_batches % 250 == 0:
                        print(
                            f"epoch={epoch} batches={epoch_batches} "
                            f"reachable={counters['reachable']} "
                            f"loss={epoch_loss / epoch_batches:.6f}",
                            flush=True,
                        )
            if cache_manifest is None and cache_pending:
                cache_path = cache_root / (
                    f"cases-{len(cache_files):05}.pkl"
                )
                with cache_path.open("wb") as sink:
                    pickle.dump(
                        cache_pending,
                        sink,
                        protocol=pickle.HIGHEST_PROTOCOL,
                    )
                cache_files.append(cache_path)
                cache_pending.clear()
            if pending:
                loss, correct = train_batch(
                    weights,
                    optimizer,
                    initial,
                    pending,
                    anchor=args.anchor,
                )
                epoch_loss += loss
                epoch_correct += correct
                epoch_batches += 1
            if cache_manifest is None:
                cache_manifest = {
                    "schema": "cnime-nextword-r11-training-case-cache-v1",
                    "feature_count": FEATURE_COUNT,
                    "feature_schema": FEATURE_SCHEMA,
                    "counters": {
                        name: value
                        for name, value in counters.items()
                        if name != "trained_cases_epoch"
                    },
                    "files": [
                        {
                            "name": path.name,
                            "bytes": path.stat().st_size,
                            "sha256": sha256_file(path),
                        }
                        for path in cache_files
                    ],
                }
                (cache_root / "manifest.json").write_text(
                    json.dumps(
                        cache_manifest,
                        ensure_ascii=False,
                        indent=2,
                    )
                    + "\n",
                    encoding="utf-8",
                )
            float_weights = weights.detach().cpu().numpy()
            metrics = evaluate(float_weights, validation)
            selection_metric = float(metrics["macro"]["top1"])
            if selection_metric > best_metric:
                best_metric = selection_metric
                best_epoch = epoch
                best_weights = float_weights.copy()
            row = {
                "epoch": epoch,
                "counters": dict(counters),
                "batches": epoch_batches,
                "mean_loss": epoch_loss / max(epoch_batches, 1),
                "train_top1": (
                    epoch_correct
                    / max(counters["trained_cases_epoch"], 1)
                ),
                "validation": metrics,
                "selection_metric": selection_metric,
                "seconds": time.perf_counter() - epoch_started,
            }
            history.append(row)
            (args.out / "checkpoint-latest.pt").write_bytes(
                b""
            )
            torch.save(
                {
                    "schema": "cnime-nextword-r11-checkpoint-v1",
                    "epoch": epoch,
                    "weights": weights.detach().cpu(),
                    "optimizer": optimizer.state_dict(),
                    "history": history,
                    "best_metric": best_metric,
                    "best_epoch": best_epoch,
                    "best_weights": torch.from_numpy(best_weights),
                },
                args.out / "checkpoint-latest.pt",
            )
            print(json.dumps(row, ensure_ascii=False), flush=True)
        quantization = save_int8_model(
            args.out / "shortlist-int8.bin",
            best_weights,
            feature_schema=FEATURE_SCHEMA,
        )
        quantized_weights, header = load_int8_model(
            args.out / "shortlist-int8.bin"
        )
        int8_validation = evaluate(quantized_weights, validation)
        utilization = sampler.report()
    gpu_median = (
        utilization["gpu_utilization"]["median"]
        if utilization["gpu_utilization"]
        else None
    )
    memory_median = (
        utilization["gpu_memory_utilization"]["median"]
        if utilization["gpu_memory_utilization"]
        else None
    )
    downgrade = bool(
        device.type == "cuda"
        and gpu_median is not None
        and memory_median is not None
        and (
            gpu_median
            < lock["execution"]["resource_gate"][
                "downgrade_when_gpu_utilization_median_below"
            ]
            or memory_median
            < lock["execution"]["resource_gate"][
                "downgrade_when_gpu_memory_utilization_median_below"
            ]
        )
    )
    metrics = {
        "schema": "cnime-nextword-r11-multidomain-ranker-v1",
        "milestone": "M0.8/Q1.5-R11-02",
        "smoke_mode": smoke_mode,
        "full_general_train_scan": not args.maximum_general_sentences,
        "full_financial_train_scan": not args.maximum_financial_sentences,
        "one_stable_position_per_sentence": True,
        "feature_count": FEATURE_COUNT,
        "feature_schema": FEATURE_SCHEMA,
        "hard_negatives_per_positive": 128,
        "cross_domain_negatives_per_positive": 32,
        "domain_balancing": "inverse-sqrt cache replay capped at 8x",
        "device": str(device),
        "device_name": (
            torch.cuda.get_device_name(0) if device.type == "cuda" else "cpu"
        ),
        "epochs": args.epochs,
        "best_epoch": best_epoch,
        "best_selection_metric": best_metric,
        "baseline_validation": baseline_validation,
        "history": history,
        "int8_validation": int8_validation,
        "quantization": quantization,
        "model_header": header,
        "utilization": utilization,
        "resource_decision": (
            "downgrade_next_run"
            if downgrade
            else "keep_current_or_no_gpu_signal"
        ),
        "seconds": time.perf_counter() - total_started,
        "case_cache": {
            "path": str(cache_root.resolve()),
            "files": len(cache_manifest["files"]) if cache_manifest else 0,
            "bytes": (
                sum(int(value["bytes"]) for value in cache_manifest["files"])
                if cache_manifest
                else 0
            ),
            "persisted_to_cloud": False,
        },
        "forbidden_test_read": False,
        "inputs": {
            name: evidence(path)
            for name, path in (
                ("protocol_lock", args.protocol_lock),
                ("stage_manifest", args.stage_manifest),
                ("general_train", args.general_train),
                ("financial_train", args.financial_train),
                ("index", args.index),
                ("baseline_ranker", args.baseline_ranker),
                ("general_validation", args.general_validation),
                ("bq_validation", args.bq_validation),
                ("atec_validation", args.atec_validation),
            )
        },
        "outputs": {
            "model": evidence(args.out / "shortlist-int8.bin"),
            "checkpoint": evidence(args.out / "checkpoint-latest.pt"),
        },
    }
    (args.out / "metrics.json").write_text(
        json.dumps(metrics, ensure_ascii=False, indent=2, allow_nan=False)
        + "\n",
        encoding="utf-8",
    )
    print(json.dumps(metrics, ensure_ascii=False), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
