from __future__ import annotations

import argparse
import json
import math
import os
import platform
import random
import sys
import time
from collections import Counter, defaultdict
from pathlib import Path

import numpy as np
import torch
from torch import nn
from torch.utils.data import DataLoader

from .data import (
    CaseDataset,
    Collator,
    build_vocabularies,
    load_cases,
    save_vocabularies,
    sha256_file,
    tensor_inputs,
)
from .model import ModelConfig, Ranker, parameter_count


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Train a CNIME listwise candidate ranker")
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--architecture", choices=["gru", "transformer"], required=True)
    parser.add_argument("--epochs", type=int, default=30)
    parser.add_argument("--patience", type=int, default=8)
    parser.add_argument("--batch-size", type=int, default=32)
    parser.add_argument("--learning-rate", type=float, default=2e-3)
    parser.add_argument("--weight-decay", type=float, default=1e-4)
    parser.add_argument("--embedding-dim", type=int, default=128)
    parser.add_argument("--hidden-dim", type=int, default=256)
    parser.add_argument("--layers", type=int, default=2)
    parser.add_argument("--heads", type=int, default=4)
    parser.add_argument("--dropout", type=float, default=0.1)
    parser.add_argument("--max-context", type=int, default=64)
    parser.add_argument("--max-pinyin", type=int, default=16)
    parser.add_argument("--max-candidate-chars", type=int, default=8)
    parser.add_argument("--max-candidates", type=int, default=16)
    parser.add_argument("--base-feature-dim", type=int, choices=[2, 9], default=2)
    parser.add_argument("--threads", type=int, default=2)
    parser.add_argument(
        "--device",
        choices=["auto", "cpu", "cuda"],
        default="auto",
    )
    parser.add_argument("--seed", type=int, default=20260722)
    parser.add_argument("--distillation-hard-weight", type=float, default=0.3)
    parser.add_argument("--distillation-temperature", type=float, default=2.0)
    parser.add_argument("--progress-every", type=int, default=100)
    parser.add_argument("--init-model-dir", type=Path)
    parser.add_argument(
        "--evaluate-train",
        action=argparse.BooleanOptionalAction,
        default=False,
    )
    return parser.parse_args()


def set_reproducible(seed: int, threads: int) -> None:
    if threads <= 0:
        raise ValueError("threads must be positive")
    random.seed(seed)
    np.random.seed(seed)
    torch.manual_seed(seed)
    torch.set_num_threads(threads)
    torch.use_deterministic_algorithms(True)


def evaluate(
    model: Ranker,
    loader: DataLoader,
    criterion: nn.Module,
    device: torch.device,
) -> dict[str, object]:
    model.eval()
    total_loss = 0.0
    cases = 0
    top1 = 0
    recall3 = 0
    reciprocal_rank = 0.0
    target_char_total = 0
    top1_accepted_chars = 0
    top3_accepted_chars = 0
    top1_saved_followup_tokens = 0
    top3_saved_followup_tokens = 0
    domain_stats: dict[str, dict[str, float]] = defaultdict(
        lambda: {"cases": 0, "top1": 0, "recall3": 0, "rr": 0.0}
    )
    span_stats: dict[int, dict[str, float]] = defaultdict(
        lambda: {"cases": 0, "top1": 0, "recall3": 0, "rr": 0.0}
    )
    with torch.no_grad():
        for batch in loader:
            scores = model(
                *(tensor.to(device) for tensor in tensor_inputs(batch))
            )
            targets = batch["target_indices"].to(device)
            loss = criterion(scores, targets)
            total_loss += float(loss) * scores.shape[0]
            order = scores.argsort(dim=1, descending=True)
            for index in range(scores.shape[0]):
                target = int(targets[index])
                rank = int((order[index] == target).nonzero(as_tuple=False)[0]) + 1
                domain = batch["domains"][index]
                target_chars = int(batch["target_chars"][index])
                target_tokens = int(batch["target_token_counts"][index])
                cases += 1
                top1 += int(rank == 1)
                recall3 += int(rank <= 3)
                reciprocal_rank += 1.0 / rank
                target_char_total += target_chars
                top1_accepted_chars += target_chars if rank == 1 else 0
                top3_accepted_chars += target_chars if rank <= 3 else 0
                saved_followup_tokens = max(0, target_tokens - 1)
                top1_saved_followup_tokens += (
                    saved_followup_tokens if rank == 1 else 0
                )
                top3_saved_followup_tokens += (
                    saved_followup_tokens if rank <= 3 else 0
                )
                stats = domain_stats[domain]
                stats["cases"] += 1
                stats["top1"] += int(rank == 1)
                stats["recall3"] += int(rank <= 3)
                stats["rr"] += 1.0 / rank
                span = span_stats[target_tokens]
                span["cases"] += 1
                span["top1"] += int(rank == 1)
                span["recall3"] += int(rank <= 3)
                span["rr"] += 1.0 / rank
    domains = {}
    for domain, stats in sorted(domain_stats.items()):
        count = int(stats["cases"])
        domains[domain] = {
            "cases": count,
            "top1": stats["top1"] / count,
            "recall_at_3": stats["recall3"] / count,
            "mrr": stats["rr"] / count,
        }
    target_spans = {}
    for token_count, stats in sorted(span_stats.items()):
        count = int(stats["cases"])
        target_spans[str(token_count)] = {
            "cases": count,
            "top1": stats["top1"] / count,
            "recall_at_3": stats["recall3"] / count,
            "mrr": stats["rr"] / count,
        }
    return {
        "cases": cases,
        "loss": total_loss / cases if cases else 0.0,
        "top1": top1 / cases if cases else 0.0,
        "recall_at_3": recall3 / cases if cases else 0.0,
        "mrr": reciprocal_rank / cases if cases else 0.0,
        "domains": domains,
        "target_spans": target_spans,
        "average_target_chars": target_char_total / cases if cases else 0.0,
        "top1_accepted_chars_per_case": (
            top1_accepted_chars / cases if cases else 0.0
        ),
        "top3_accepted_chars_per_case": (
            top3_accepted_chars / cases if cases else 0.0
        ),
        "top1_saved_followup_tokens_per_case": (
            top1_saved_followup_tokens / cases if cases else 0.0
        ),
        "top3_saved_followup_tokens_per_case": (
            top3_saved_followup_tokens / cases if cases else 0.0
        ),
    }


def training_objective(
    scores: torch.Tensor,
    batch: dict[str, object],
    criterion: nn.Module,
    hard_weight: float,
    temperature: float,
) -> tuple[torch.Tensor, int]:
    targets = batch["target_indices"]
    hard_loss = criterion(scores, targets)
    teacher_scores = batch["teacher_scores"]
    candidate_mask = batch["candidate_mask"]
    finite_teacher_scores = torch.isfinite(teacher_scores) & candidate_mask
    distilled_rows = finite_teacher_scores.sum(dim=1) == candidate_mask.sum(dim=1)
    if not bool(distilled_rows.any()):
        return hard_loss, 0
    safe_teacher = torch.nan_to_num(teacher_scores, nan=-10_000.0).masked_fill(
        ~candidate_mask, -10_000.0
    )
    student_log_probabilities = nn.functional.log_softmax(
        scores[distilled_rows] / temperature, dim=1
    )
    teacher_probabilities = nn.functional.softmax(
        safe_teacher[distilled_rows] / temperature, dim=1
    )
    distillation_loss = nn.functional.kl_div(
        student_log_probabilities,
        teacher_probabilities,
        reduction="batchmean",
    )
    loss = (
        hard_weight * hard_loss
        + (1.0 - hard_weight) * temperature * temperature * distillation_loss
    )
    return loss, int(distilled_rows.sum())


def warm_start_model(
    model: Ranker,
    source_dir: Path,
    target_vocabulary: dict[str, object],
) -> dict[str, object]:
    source_config = ModelConfig.from_dict(
        json.loads((source_dir / "config.json").read_text(encoding="utf-8"))
    )
    source_vocabulary = json.loads(
        (source_dir / "vocab.json").read_text(encoding="utf-8")
    )
    if source_vocabulary != target_vocabulary:
        raise ValueError("warm-start vocabulary mapping is incompatible")
    target_config = model.config
    for field in (
        "architecture",
        "char_vocab_size",
        "pinyin_vocab_size",
        "embedding_dim",
        "hidden_dim",
        "layers",
        "heads",
        "dropout",
        "max_context",
        "max_pinyin",
        "max_candidate_chars",
        "max_candidates",
    ):
        if getattr(source_config, field) != getattr(target_config, field):
            raise ValueError(f"warm-start model has incompatible {field}")
    source_state = torch.load(
        source_dir / "model.pt", map_location="cpu", weights_only=True
    )
    target_state = model.state_dict()
    for name, source_value in source_state.items():
        target_value = target_state.get(name)
        if target_value is None:
            raise ValueError(f"warm-start model has unexpected tensor {name}")
        if source_value.shape == target_value.shape:
            target_state[name] = source_value
            continue
        if (
            name != "scorer.0.weight"
            or source_config.base_feature_dim >= target_config.base_feature_dim
            or source_value.shape[0] != target_value.shape[0]
        ):
            raise ValueError(f"warm-start tensor shape mismatch for {name}")
        source_prefix = source_value.shape[1] - source_config.base_feature_dim
        target_prefix = target_value.shape[1] - target_config.base_feature_dim
        if source_prefix != target_prefix:
            raise ValueError("warm-start scorer feature prefix is incompatible")
        expanded = torch.zeros_like(target_value)
        expanded[:, :target_prefix] = source_value[:, :source_prefix]
        expanded[
            :, target_prefix : target_prefix + source_config.base_feature_dim
        ] = source_value[:, source_prefix:]
        target_state[name] = expanded
    model.load_state_dict(target_state)
    return {
        "source_dir": str(source_dir),
        "source_checkpoint_sha256": sha256_file(source_dir / "model.pt"),
        "source_vocabulary_sha256": sha256_file(source_dir / "vocab.json"),
        "source_base_feature_dim": source_config.base_feature_dim,
        "target_base_feature_dim": target_config.base_feature_dim,
    }


def main() -> None:
    args = parse_args()
    if args.epochs <= 0 or args.patience <= 0 or args.batch_size <= 0:
        raise ValueError("epochs, patience, and batch-size must be positive")
    if not 0.0 <= args.distillation_hard_weight <= 1.0:
        raise ValueError("distillation-hard-weight must be in [0, 1]")
    if not math.isfinite(args.distillation_temperature) or args.distillation_temperature <= 0:
        raise ValueError("distillation-temperature must be finite and positive")
    set_reproducible(args.seed, args.threads)
    if args.device == "cuda" and not torch.cuda.is_available():
        raise RuntimeError("CUDA training was requested but is unavailable")
    device = torch.device(
        "cuda"
        if args.device == "cuda"
        or (args.device == "auto" and torch.cuda.is_available())
        else "cpu"
    )
    args.out.mkdir(parents=True, exist_ok=True)
    cases = load_cases(args.data)
    source_classes = Counter(case.source_class for case in cases)
    domains = Counter(case.domain for case in cases)
    split_cases = Counter(case.split for case in cases)
    source_groups = {case.source_group for case in cases}
    promotion_blockers: list[str] = []
    if source_classes.get("synthetic", 0):
        promotion_blockers.append("dataset contains synthetic cases")
    if len(domains) < 5:
        promotion_blockers.append("fewer than five evaluated domains")
    if split_cases.get("train", 0) < 10_000:
        promotion_blockers.append("fewer than 10000 training cases")
    if split_cases.get("test", 0) < 1_000:
        promotion_blockers.append("fewer than 1000 frozen test cases")
    vocabularies = build_vocabularies(cases)
    save_vocabularies(args.out / "vocab.json", vocabularies)
    config = ModelConfig(
        architecture=args.architecture,
        char_vocab_size=len(vocabularies.chars),
        pinyin_vocab_size=len(vocabularies.pinyin),
        embedding_dim=args.embedding_dim,
        hidden_dim=args.hidden_dim,
        layers=args.layers,
        heads=args.heads,
        dropout=args.dropout,
        max_context=args.max_context,
        max_pinyin=args.max_pinyin,
        max_candidate_chars=args.max_candidate_chars,
        max_candidates=args.max_candidates,
        base_feature_dim=args.base_feature_dim,
    )
    config.validate()
    (args.out / "config.json").write_text(
        json.dumps(config.to_dict(), ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    collator = Collator(
        vocabularies,
        config.max_context,
        config.max_pinyin,
        config.max_candidate_chars,
        config.max_candidates,
        config.base_feature_dim,
    )
    generator = torch.Generator().manual_seed(args.seed)
    loaders: dict[str, DataLoader] = {}
    for split in ["train", "validation", "test"]:
        dataset = CaseDataset(cases, split)
        if len(dataset):
            loaders[split] = DataLoader(
                dataset,
                batch_size=min(args.batch_size, len(dataset)),
                shuffle=split == "train",
                collate_fn=collator,
                generator=generator,
                num_workers=0,
            )
    if "train" not in loaders:
        raise ValueError("dataset contains no train split")
    validation_name = "validation" if "validation" in loaders else "train"
    model = Ranker(config).to(device)
    warm_start = (
        warm_start_model(model, args.init_model_dir, vocabularies.to_dict())
        if args.init_model_dir is not None
        else None
    )
    criterion = nn.CrossEntropyLoss()
    optimizer = torch.optim.AdamW(
        model.parameters(), lr=args.learning_rate, weight_decay=args.weight_decay
    )
    started = time.perf_counter()
    best_metric = float("-inf")
    best_epoch = 0
    epochs_without_improvement = 0
    history: list[dict[str, object]] = []
    distilled_cases = 0
    checkpoint = args.out / "model.pt"
    for epoch in range(1, args.epochs + 1):
        model.train()
        epoch_loss = 0.0
        epoch_cases = 0
        for batch_index, batch in enumerate(loaders["train"], 1):
            optimizer.zero_grad(set_to_none=True)
            scores = model(
                *(tensor.to(device) for tensor in tensor_inputs(batch))
            )
            batch["target_indices"] = batch["target_indices"].to(device)
            batch["teacher_scores"] = batch["teacher_scores"].to(device)
            batch["candidate_mask"] = batch["candidate_mask"].to(device)
            loss, distilled = training_objective(
                scores,
                batch,
                criterion,
                args.distillation_hard_weight,
                args.distillation_temperature,
            )
            loss.backward()
            torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
            optimizer.step()
            epoch_loss += float(loss.detach()) * scores.shape[0]
            epoch_cases += scores.shape[0]
            distilled_cases += distilled
            if args.progress_every > 0 and batch_index % args.progress_every == 0:
                print(
                    "progress",
                    f"epoch={epoch}",
                    f"batch={batch_index}/{len(loaders['train'])}",
                    f"loss={epoch_loss / epoch_cases:.6f}",
                    flush=True,
                )
        validation = evaluate(
            model,
            loaders[validation_name],
            criterion,
            device,
        )
        history.append(
            {
                "epoch": epoch,
                "train_loss": epoch_loss / epoch_cases,
                "validation": validation,
            }
        )
        print(
            "epoch",
            f"{epoch}/{args.epochs}",
            f"train_loss={epoch_loss / epoch_cases:.6f}",
            f"validation_loss={float(validation['loss']):.6f}",
            f"validation_top1={float(validation['top1']):.4f}",
            f"validation_mrr={float(validation['mrr']):.4f}",
            flush=True,
        )
        selection_metric = float(validation["mrr"]) - 0.01 * float(validation["loss"])
        if selection_metric > best_metric + 1e-9:
            best_metric = selection_metric
            best_epoch = epoch
            epochs_without_improvement = 0
            torch.save(model.state_dict(), checkpoint)
        else:
            epochs_without_improvement += 1
            if epochs_without_improvement >= args.patience:
                break
    model.load_state_dict(
        torch.load(checkpoint, map_location=device, weights_only=True)
    )
    split_metrics = {
        split: evaluate(model, loader, criterion, device)
        for split, loader in loaders.items()
        if split != "train" or args.evaluate_train
    }
    elapsed = time.perf_counter() - started
    metrics = {
        "schema_version": 1,
        "architecture": config.architecture,
        "seed": args.seed,
        "threads": args.threads,
        "parameter_count": parameter_count(model),
        "best_epoch": best_epoch,
        "epochs_ran": len(history),
        "training_seconds": elapsed,
        "dataset_sha256": sha256_file(args.data),
        "dataset_governance": {
            "source_classes": dict(sorted(source_classes.items())),
            "domains": dict(sorted(domains.items())),
            "split_cases": dict(sorted(split_cases.items())),
            "source_groups": len(source_groups),
            "eligible_for_product_quality_claim": not promotion_blockers,
            "promotion_blockers": promotion_blockers,
        },
        "splits": split_metrics,
        "history": history,
        "warm_start": warm_start,
        "distillation": {
            "teacher_scores_present": distilled_cases > 0,
            "distilled_case_visits": distilled_cases,
            "hard_weight": args.distillation_hard_weight,
            "temperature": args.distillation_temperature,
        },
        "environment": {
            "python": sys.version.split()[0],
            "pytorch": torch.__version__,
            "platform": platform.platform(),
            "processor": platform.processor(),
            "pid": os.getpid(),
            "device": str(device),
            "cuda_available": torch.cuda.is_available(),
            "cuda_device": (
                torch.cuda.get_device_name(device)
                if device.type == "cuda"
                else None
            ),
        },
    }
    (args.out / "metrics.json").write_text(
        json.dumps(metrics, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    write_model_card(args.out / "model-card.md", config, metrics, checkpoint)
    test = split_metrics.get("test", {})
    print(
        "trained",
        f"architecture={config.architecture}",
        f"parameters={parameter_count(model)}",
        f"best_epoch={best_epoch}",
        f"seconds={elapsed:.3f}",
        f"test_top1={float(test.get('top1', 0.0)):.4f}",
        f"test_mrr={float(test.get('mrr', 0.0)):.4f}",
    )


def write_model_card(
    path: Path, config: ModelConfig, metrics: dict[str, object], checkpoint: Path
) -> None:
    splits = metrics["splits"]
    governance = metrics["dataset_governance"]
    promotion = (
        "eligible"
        if governance["eligible_for_product_quality_claim"]
        else "blocked: " + "; ".join(governance["promotion_blockers"])
    )
    rows = []
    for split in ["train", "validation", "test"]:
        if split not in splits:
            continue
        value = splits[split]
        rows.append(
            f"| {split} | {value['cases']} | {value['top1']:.4f} | "
            f"{value['recall_at_3']:.4f} | {value['mrr']:.4f} |"
        )
    path.write_text(
        "\n".join(
            [
                f"# CNIME {config.architecture.upper()} 候选重排模型卡",
                "",
                f"- 参数量：{metrics['parameter_count']}",
                f"- 权重文件：{checkpoint.stat().st_size} bytes",
                f"- 最佳 epoch：{metrics['best_epoch']}",
                f"- 训练耗时：{metrics['training_seconds']:.3f} s",
                f"- 数据 SHA-256：`{metrics['dataset_sha256']}`",
                f"- 产品质量晋升：**{promotion}**",
                "- 来源类别：`"
                + json.dumps(
                    governance["source_classes"],
                    ensure_ascii=False,
                    sort_keys=True,
                )
                + "`",
                "- 领域：`"
                + json.dumps(
                    governance["domains"], ensure_ascii=False, sort_keys=True
                )
                + "`",
                f"- PyTorch：{metrics['environment']['pytorch']}",
                f"- CPU 线程：{metrics['threads']}",
                "",
                "| split | cases | Top-1 | Recall@3 | MRR |",
                "|---|---:|---:|---:|---:|",
                *rows,
                "",
                "> 当前原型夹具只验证训练和部署闭环，不代表真实中文输入质量。",
                "",
            ]
        ),
        encoding="utf-8",
    )


if __name__ == "__main__":
    main()
