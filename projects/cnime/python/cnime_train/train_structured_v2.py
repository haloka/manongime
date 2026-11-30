from __future__ import annotations

import argparse
import hashlib
import json
import random
from collections import Counter
from dataclasses import replace
from pathlib import Path

import numpy as np
import torch
from torch import nn
from torch.utils.data import DataLoader

from .structured_v2 import (
    StructuredCollator,
    StructuredModelConfig,
    build_structured_ranker,
    build_vocab,
    load_structured_cases,
    tensor_inputs,
)
from .structured_calibration import SelectiveRecord, evaluate_selective_gate, fit_selective_gate


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Train the CNIME structured listwise v2 ranker")
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--dataset-manifest", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--epochs", type=int, default=30)
    parser.add_argument("--patience", type=int, default=6)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--learning-rate", type=float, default=1e-3)
    parser.add_argument("--weight-decay", type=float, default=1e-4)
    parser.add_argument("--embedding-dim", type=int, default=96)
    parser.add_argument("--hidden-dim", type=int, default=192)
    parser.add_argument("--layers", type=int, default=2)
    parser.add_argument("--heads", type=int, default=4)
    parser.add_argument("--dropout", type=float, default=0.1)
    parser.add_argument("--max-context", type=int, default=256)
    parser.add_argument("--device", choices=["auto", "cpu", "cuda"], default="auto")
    parser.add_argument("--threads", type=int, default=2)
    parser.add_argument("--seed", type=int, default=20260812)
    parser.add_argument(
        "--architecture",
        choices=["transformer", "transformer-residual-v3"],
        default="transformer",
    )
    parser.add_argument("--baseline-preserve-weight", type=float, default=0.0)
    parser.add_argument("--baseline-preserve-margin", type=float, default=0.25)
    parser.add_argument("--selective-gate-minimum-margin", type=float, default=0.0)
    return parser.parse_args()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def structured_training_objective(
    scores: torch.Tensor,
    targets: torch.Tensor,
    preserve_weight: float,
    preserve_margin: float,
    baseline_indices: torch.Tensor | None = None,
) -> torch.Tensor:
    loss = nn.functional.cross_entropy(scores, targets)
    if baseline_indices is None:
        baseline_indices = torch.zeros_like(targets)
    baseline_correct = targets.eq(baseline_indices) & baseline_indices.ge(0)
    if preserve_weight <= 0.0 or not bool(baseline_correct.any()):
        return loss
    baseline_scores = scores.gather(1, baseline_indices.clamp_min(0).unsqueeze(1)).squeeze(1)
    other_scores = scores.clone()
    other_scores.scatter_(1, baseline_indices.clamp_min(0).unsqueeze(1), float("-inf"))
    strongest_other = other_scores.max(dim=1).values
    preserve = nn.functional.relu(
        strongest_other[baseline_correct]
        - baseline_scores[baseline_correct]
        + preserve_margin
    ).mean()
    return loss + preserve_weight * preserve


def evaluate(
    model: nn.Module,
    loader: DataLoader,
    device: torch.device,
    selective_threshold: float | None = None,
    fit_gate: bool = False,
) -> dict[str, object]:
    model.eval()
    cases = 0
    top1 = 0
    top3 = 0
    reciprocal_rank = 0.0
    baseline_top1 = 0
    baseline_reciprocal_rank = 0.0
    generation_baseline_top1 = 0
    generation_baseline_reciprocal_rank = 0.0
    loss_total = 0.0
    criterion = nn.CrossEntropyLoss()
    records: list[SelectiveRecord] = []
    with torch.no_grad():
        for batch in loader:
            scores = model(*(tensor.to(device) for tensor in tensor_inputs(batch)))
            targets = batch["target_indices"].to(device)
            loss_total += float(criterion(scores, targets)) * scores.shape[0]
            order = scores.argsort(dim=1, descending=True)
            for row, target in enumerate(targets):
                rank = int((order[row] == target).nonzero(as_tuple=False)[0]) + 1
                cases += 1
                top1 += int(rank == 1)
                top3 += int(rank <= 3)
                reciprocal_rank += 1.0 / rank
                baseline_rank = int(batch["baseline_target_ranks"][row])
                baseline_index = int(batch["baseline_indices"][row])
                baseline_top1 += int(baseline_rank == 1)
                baseline_reciprocal_rank += 1.0 / baseline_rank if baseline_rank > 0 else 0.0
                generation_baseline_top1 += int(int(target) == 0)
                generation_baseline_reciprocal_rank += 1.0 / (int(target) + 1)
                model_top_index = int(order[row, 0])
                records.append(
                    SelectiveRecord(
                        baseline_target_rank=baseline_rank,
                        model_target_rank=rank,
                        model_top_index=model_top_index,
                        model_advantage_over_baseline=float(
                            scores[row, model_top_index] - scores[row, max(0, baseline_index)]
                        ),
                        baseline_index=baseline_index,
                        eligible=baseline_index >= 0,
                    )
                )
    gate = fit_selective_gate(records) if fit_gate else evaluate_selective_gate(
        records, selective_threshold
    )
    return {
        "cases": float(cases),
        "loss": loss_total / cases if cases else 0.0,
        "top1": top1 / cases if cases else 0.0,
        "recall_at_3": top3 / cases if cases else 0.0,
        "mrr": reciprocal_rank / cases if cases else 0.0,
        "generation_baseline_top1": generation_baseline_top1 / cases if cases else 0.0,
        "generation_baseline_mrr": generation_baseline_reciprocal_rank / cases if cases else 0.0,
        "baseline_top1": baseline_top1 / cases if cases else 0.0,
        "baseline_mrr": baseline_reciprocal_rank / cases if cases else 0.0,
        "selective_gate": gate,
    }


def main() -> None:
    args = parse_args()
    if (
        min(args.epochs, args.patience, args.batch_size, args.threads) <= 0
        or args.baseline_preserve_weight < 0.0
        or args.baseline_preserve_margin < 0.0
        or not 0.0 <= args.selective_gate_minimum_margin <= 10.0
    ):
        raise ValueError("epochs, patience, batch-size and threads must be positive")
    random.seed(args.seed)
    np.random.seed(args.seed)
    torch.manual_seed(args.seed)
    torch.set_num_threads(args.threads)
    torch.use_deterministic_algorithms(True)
    if args.device == "cuda" and not torch.cuda.is_available():
        raise RuntimeError("CUDA training was requested but is unavailable")
    device = torch.device("cuda" if (args.device == "cuda" or args.device == "auto" and torch.cuda.is_available()) else "cpu")

    cases = load_structured_cases(args.data)
    splits = Counter(case.split for case in cases)
    if any(splits[split] == 0 for split in ("train", "validation", "test")):
        raise ValueError("structured training requires isolated train, validation and test splits")
    vocab = build_vocab(cases)
    config = StructuredModelConfig(
        char_vocab_size=len(vocab.chars),
        pinyin_vocab_size=len(vocab.pinyin),
        embedding_dim=args.embedding_dim,
        hidden_dim=args.hidden_dim,
        layers=args.layers,
        heads=args.heads,
        dropout=args.dropout,
        max_context=args.max_context,
        architecture=args.architecture,
    )
    collator = StructuredCollator(vocab, config)
    loaders = {
        split: DataLoader(
            [case for case in cases if case.split == split],
            batch_size=args.batch_size,
            shuffle=split == "train",
            collate_fn=collator,
            generator=torch.Generator().manual_seed(args.seed),
        )
        for split in ("train", "validation", "test")
    }
    model = build_structured_ranker(config).to(device)
    optimizer = torch.optim.AdamW(
        model.parameters(), lr=args.learning_rate, weight_decay=args.weight_decay
    )
    best_state: dict[str, torch.Tensor] | None = None
    best_validation_mrr = -1.0
    best_validation_top1 = -1.0
    best_validation_threshold: float | None = None
    stale_epochs = 0
    history: list[dict[str, object]] = []
    for epoch in range(1, args.epochs + 1):
        model.train()
        for batch in loaders["train"]:
            optimizer.zero_grad(set_to_none=True)
            scores = model(*(tensor.to(device) for tensor in tensor_inputs(batch)))
            loss = structured_training_objective(
                scores,
                batch["target_indices"].to(device),
                args.baseline_preserve_weight,
                args.baseline_preserve_margin,
                batch["baseline_indices"].to(device),
            )
            loss.backward()
            nn.utils.clip_grad_norm_(model.parameters(), 1.0)
            optimizer.step()
        validation = evaluate(model, loaders["validation"], device, fit_gate=True)
        history.append({"epoch": epoch, "validation": validation})
        print(
            f"epoch={epoch} validation_top1={validation['top1']:.6f} "
            f"validation_mrr={validation['mrr']:.6f} "
            f"baseline_top1={validation['baseline_top1']:.6f} "
            f"selective_top1={validation['selective_gate']['top1']:.6f} "
            f"selective_net={validation['selective_gate']['net_correct_change']}",
            flush=True,
        )
        checkpoint_key = (float(validation["top1"]), float(validation["mrr"]))
        best_key = (best_validation_top1, best_validation_mrr)
        if checkpoint_key > best_key:
            best_validation_mrr = validation["mrr"]
            best_validation_top1 = float(validation["top1"])
            best_validation_threshold = validation["selective_gate"]["threshold"]
            best_state = {name: value.detach().cpu().clone() for name, value in model.state_dict().items()}
            stale_epochs = 0
        else:
            stale_epochs += 1
            if stale_epochs >= args.patience:
                break
    if best_state is None:
        raise RuntimeError("training did not produce a checkpoint")
    model.load_state_dict(best_state)
    fitted_validation = evaluate(model, loaders["validation"], device, fit_gate=True)
    best_validation_threshold = fitted_validation["selective_gate"]["threshold"]
    effective_threshold = 0.0
    if args.architecture == "transformer-residual-v3":
        effective_threshold = max(
            args.selective_gate_minimum_margin,
            float(best_validation_threshold or 0.0),
        )
    final_validation = evaluate(
        model, loaders["validation"], device, selective_threshold=effective_threshold
    )
    test_metrics = evaluate(
        model, loaders["test"], device, selective_threshold=effective_threshold
    )
    export_config = replace(config, selective_gate_threshold=effective_threshold)
    args.out.mkdir(parents=True, exist_ok=True)
    torch.save(best_state, args.out / "model.pt")
    (args.out / "config.json").write_text(
        json.dumps(export_config.to_dict(), ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    (args.out / "vocab.json").write_text(
        json.dumps(vocab.to_dict(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    source_classes = Counter(case.source_class for case in cases)
    report = {
        "schema": "cnime-structured-listwise-training-v2",
        "metrics_scope": "ranking conditional on the target being recalled; not full IME accuracy",
        "full_ime_acceptance_passed": False,
        "seed": args.seed,
        "splits": dict(sorted(splits.items())),
        "source_classes": dict(sorted(source_classes.items())),
        "contains_local_private_data": source_classes["local-private"] > 0,
        "best_validation_mrr": best_validation_mrr,
        "checkpoint_selection": "validation raw top1, then MRR; gate fitted after selection",
        "best_validation_top1": best_validation_top1,
        "best_validation_selective_top1": fitted_validation["selective_gate"]["top1"],
        "selective_gate_threshold": best_validation_threshold,
        "selective_gate_effective_threshold": effective_threshold,
        "fitted_validation": fitted_validation,
        "final_validation": final_validation,
        "test": test_metrics,
        "training_objective": {
            "baseline_preserve_weight": args.baseline_preserve_weight,
            "baseline_preserve_margin": args.baseline_preserve_margin,
        },
        "history": history,
        "dataset": {
            "path": str(args.data.resolve()),
            "sha256": sha256_file(args.data),
            "manifest_path": (
                str(args.dataset_manifest.resolve()) if args.dataset_manifest else None
            ),
            "manifest_sha256": (
                sha256_file(args.dataset_manifest) if args.dataset_manifest else None
            ),
        },
    }
    if args.dataset_manifest:
        dataset_manifest = json.loads(args.dataset_manifest.read_text(encoding="utf-8-sig"))
        if dataset_manifest.get("schema") == "cnime-runtime-dataset-manifest-v1":
            report["runtime_replay_coverage"] = {
                "sampled_cases": dataset_manifest["sampled_cases"],
                "counts": dataset_manifest["counts"],
                "measurement_complete": dataset_manifest["measurement_complete"],
            }
    (args.out / "training-report.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(f"trained best_validation_mrr={best_validation_mrr:.6f} test_top1={test_metrics['top1']:.6f}")


if __name__ == "__main__":
    main()
