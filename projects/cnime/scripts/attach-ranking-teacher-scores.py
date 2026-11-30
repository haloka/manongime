#!/usr/bin/env python3
"""Attach listwise teacher logits to a frozen CNIME ranking dataset."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path

import torch

from cnime_train.data import Collator, load_cases, load_vocabularies, tensor_inputs
from cnime_train.model import ModelConfig, Ranker


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--teacher", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--batch-size", type=int, default=128)
    parser.add_argument("--threads", type=int, default=18)
    parser.add_argument("--progress-every", type=int, default=100)
    return parser.parse_args()


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> int:
    args = parse_args()
    if args.batch_size <= 0 or args.threads <= 0:
        raise ValueError("batch-size and threads must be positive")
    torch.set_num_threads(args.threads)
    cases = load_cases(args.data)
    config = ModelConfig.from_dict(
        json.loads((args.teacher / "config.json").read_text(encoding="utf-8"))
    )
    vocabularies = load_vocabularies(args.teacher / "vocab.json")
    collator = Collator(
        vocabularies,
        config.max_context,
        config.max_pinyin,
        config.max_candidate_chars,
        config.max_candidates,
        config.base_feature_dim,
    )
    model = Ranker(config)
    model.load_state_dict(
        torch.load(args.teacher / "model.pt", map_location="cpu", weights_only=True)
    )
    model.eval()
    args.out.parent.mkdir(parents=True, exist_ok=True)
    split_counts: dict[str, int] = {}
    with args.out.open("w", encoding="utf-8", newline="\n") as sink:
        with torch.no_grad():
            for batch_index, start in enumerate(
                range(0, len(cases), args.batch_size), 1
            ):
                selected = cases[start : start + args.batch_size]
                batch = collator(selected)
                scores = model(*tensor_inputs(batch))
                for row, case in enumerate(selected):
                    candidates = []
                    for column, candidate in enumerate(
                        case.candidates[: config.max_candidates]
                    ):
                        candidates.append(
                            {
                                "term": candidate.term,
                                "stable_id": candidate.stable_id,
                                "base_weight": candidate.base_weight,
                                "teacher_score": float(scores[row, column]),
                                "ngram_scores": list(candidate.ngram_scores),
                                "token_count": candidate.token_count,
                            }
                        )
                    value = {
                        "case_id": case.case_id,
                        "split": case.split,
                        "domain": case.domain,
                        "source_class": case.source_class,
                        "source_group": case.source_group,
                        "context": case.context,
                        "pinyin": case.pinyin,
                        "target": case.target,
                        "input_mode": case.input_mode,
                        "correction_kind": case.correction_kind,
                        "correction_cost": case.correction_cost,
                        "correction_count": case.correction_count,
                        "segment_count": case.segment_count,
                        "candidates": candidates,
                    }
                    sink.write(
                        json.dumps(value, ensure_ascii=False, separators=(",", ":"))
                        + "\n"
                    )
                    split_counts[case.split] = split_counts.get(case.split, 0) + 1
                if (
                    args.progress_every > 0
                    and batch_index % args.progress_every == 0
                ):
                    print(
                        "progress",
                        f"batch={batch_index}",
                        f"cases={min(start + args.batch_size, len(cases))}/{len(cases)}",
                        flush=True,
                    )
    manifest = {
        "schema": "cnime-distilled-ranking-dataset-v1",
        "release_asset_allowed": False,
        "source_sha256": sha256(args.data),
        "teacher_metrics_sha256": sha256(args.teacher / "metrics.json"),
        "teacher_checkpoint_sha256": sha256(args.teacher / "model.pt"),
        "counts": dict(sorted(split_counts.items())),
        "sha256": sha256(args.out),
    }
    args.out.with_suffix(".manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(json.dumps(manifest, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
