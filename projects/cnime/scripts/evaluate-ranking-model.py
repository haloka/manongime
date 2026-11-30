#!/usr/bin/env python3
"""Evaluate a frozen CNIME ranking checkpoint on a different frozen candidate pool."""

from __future__ import annotations

import argparse
import json
from pathlib import Path

import torch
from torch import nn
from torch.utils.data import DataLoader

from cnime_train.data import (
    CaseDataset,
    Collator,
    load_cases,
    load_vocabularies,
    sha256_file,
)
from cnime_train.model import ModelConfig, Ranker, parameter_count
from cnime_train.train import evaluate


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--model-dir", type=Path, required=True)
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--batch-size", type=int, default=256)
    parser.add_argument("--threads", type=int, default=18)
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    if args.batch_size <= 0 or args.threads <= 0:
        raise ValueError("batch-size and threads must be positive")
    torch.set_num_threads(args.threads)
    cases = load_cases(args.data)
    model_vocabulary = load_vocabularies(args.model_dir / "vocab.json")
    observed_chars: set[str] = set()
    observed_pinyin: set[str] = set()
    for case in cases:
        observed_chars.update(case.context)
        observed_pinyin.update(case.pinyin.split())
        for candidate in case.candidates:
            observed_chars.update(candidate.term)
    missing_chars = sorted(observed_chars - set(model_vocabulary.chars))
    missing_pinyin = sorted(observed_pinyin - set(model_vocabulary.pinyin))
    config = ModelConfig.from_dict(
        json.loads((args.model_dir / "config.json").read_text(encoding="utf-8"))
    )
    model = Ranker(config)
    model.load_state_dict(
        torch.load(args.model_dir / "model.pt", map_location="cpu", weights_only=True)
    )
    model.eval()
    collator = Collator(
        model_vocabulary,
        config.max_context,
        config.max_pinyin,
        config.max_candidate_chars,
        config.max_candidates,
        config.base_feature_dim,
    )
    criterion = nn.CrossEntropyLoss()
    splits = {}
    for split in ("validation", "test"):
        dataset = CaseDataset(cases, split)
        if not len(dataset):
            continue
        loader = DataLoader(
            dataset,
            batch_size=min(args.batch_size, len(dataset)),
            shuffle=False,
            collate_fn=collator,
            num_workers=0,
        )
        splits[split] = evaluate(model, loader, criterion)
    if "test" not in splits:
        raise ValueError("evaluation dataset contains no test split")
    result = {
        "schema": "cnime-frozen-ranking-evaluation-v2",
        "release_asset_allowed": False,
        "parameter_count": parameter_count(model),
        "model_checkpoint_sha256": sha256_file(args.model_dir / "model.pt"),
        "source_metrics_sha256": sha256_file(args.model_dir / "metrics.json"),
        "dataset_sha256": sha256_file(args.data),
        "vocabulary_coverage": {
            "observed_chars": len(observed_chars),
            "missing_chars": missing_chars,
            "observed_pinyin": len(observed_pinyin),
            "missing_pinyin": missing_pinyin,
        },
        "splits": splits,
    }
    args.out.mkdir(parents=True, exist_ok=False)
    (args.out / "metrics.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    test = splits["test"]
    print(
        "evaluated",
        f"test_cases={test['cases']}",
        f"test_top1={test['top1']:.4f}",
        f"test_top3={test['recall_at_3']:.4f}",
        f"test_mrr={test['mrr']:.4f}",
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
