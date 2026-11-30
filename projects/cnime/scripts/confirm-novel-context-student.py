#!/usr/bin/env python3
"""Open one author-disjoint novel test seal for a fixed numeric student."""

from __future__ import annotations

import argparse
import json
import math
import runpy
import sys
import time
from collections import Counter, OrderedDict
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.compact_phrase_index import CompactPhraseIndex
from cnime_train.novel_teacher_distillation import (
    GENERAL_DOMAINS,
    load_vocabulary_policy,
    select_context_positions,
)
from cnime_train.phrase_retrieval import sha256_file
from cnime_train.r11_multidomain import (
    FEATURE_COUNT,
    NOVEL_FEATURE_COUNT,
    NOVEL_FEATURE_SCHEMA,
    NOVEL_FEATURE_SPLIT,
    load_int8_model,
)


def verify_input(entry: dict[str, object]) -> Path:
    path = ROOT / str(entry["path"])
    if (
        not path.is_file()
        or path.stat().st_size != int(entry["bytes"])
        or sha256_file(path) != str(entry["sha256"])
    ):
        raise ValueError(f"sealed input changed: {entry['path']}")
    return path


def evidence(path: Path) -> dict[str, object]:
    return {
        "path": str(path.resolve()),
        "bytes": path.stat().st_size,
        "sha256": sha256_file(path),
    }


def rank(scores: list[float], gold: int) -> int:
    order = sorted(range(len(scores)), key=lambda value: (-scores[value], value))
    return order.index(gold) + 1


def summarize(values: Counter[str]) -> dict[str, float | int]:
    cases = int(values["cases"])
    return {
        "cases": cases,
        "top1": int(values["top1"]) / max(cases, 1),
        "top3": int(values["top3"]) / max(cases, 1),
        "mrr": int(values["reciprocal_micro"]) / 1_000_000 / max(cases, 1),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--lock", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    lock = json.loads(args.lock.read_text(encoding="utf-8"))
    if (
        lock.get("schema")
        != "cnime-novel-context-untouched-confirmation-lock-v1"
        or lock.get("sealed_before_test_read") is not True
        or lock.get("author_group_disjoint") is not True
        or lock.get("test_previously_read_by_r15") is not False
    ):
        raise ValueError("invalid untouched novel confirmation lock")
    paths = {name: verify_input(value) for name, value in lock["inputs"].items()}
    model, header = load_int8_model(paths["candidate_model"])
    if (
        header["feature_schema"] != NOVEL_FEATURE_SCHEMA
        or len(model) != NOVEL_FEATURE_COUNT
    ):
        raise ValueError("sealed student has an incompatible feature layout")
    baseline, baseline_header = load_int8_model(paths["baseline_student"])
    if baseline_header["feature_schema"] != 1 or len(baseline) != FEATURE_COUNT:
        raise ValueError("sealed baseline is incompatible")
    if paths["candidate_model"].read_bytes()[36 : 36 + FEATURE_COUNT] != paths[
        "baseline_student"
    ].read_bytes()[32 : 32 + FEATURE_COUNT]:
        raise ValueError("candidate changed immutable base quantized bytes")
    calibration = json.loads(paths["candidate_calibration"].read_text(encoding="utf-8"))
    if (
        int(calibration["feature_schema"]) != NOVEL_FEATURE_SCHEMA
        or calibration["ranker_sha256"] != sha256_file(paths["candidate_model"])
    ):
        raise ValueError("sealed calibration and candidate model disagree")
    alpha = float(calibration["novel_residual_scale"])
    activation_margin = float(calibration["novel_activation_margin"])
    maximum_base_margin = float(calibration["novel_maximum_base_margin"])
    if not (
        math.isfinite(alpha)
        and math.isfinite(activation_margin)
        and math.isfinite(maximum_base_margin)
        and maximum_base_margin >= 0.0
    ):
        raise ValueError("sealed calibration is non-finite")

    policy = load_vocabulary_policy(
        paths["vocabulary"],
        minimum_context_count=int(lock["sampling"]["minimum_context_count"]),
        minimum_target_count=int(lock["sampling"]["minimum_target_count"]),
    )
    positions, sampling = select_context_positions(
        paths["novel_test"],
        policy,
        maximum_positions=int(lock["sampling"]["maximum_positions"]),
        max_context=int(lock["sampling"]["maximum_context"]),
        seed=int(lock["sampling"]["seed"]),
        purpose="untouched-student-confirmation",
    )
    helpers = runpy.run_path(str(ROOT / "scripts/distill-novel-context-teacher.py"))
    build_case = helpers["build_case"]
    split_cache: dict[str, tuple[int, int] | None] = {}
    query_cache: OrderedDict = OrderedDict()
    baseline_metrics: Counter[str] = Counter()
    candidate_metrics: Counter[str] = Counter()
    counters: Counter[str] = Counter()
    delta = model[NOVEL_FEATURE_SPLIT:]
    baseline_calibration = json.loads(
        paths["baseline_calibration"].read_text(encoding="utf-8")
    )
    started = time.perf_counter()
    with CompactPhraseIndex(paths["general_phrase_index"]) as index:
        for row in positions:
            domain = GENERAL_DOMAINS[row.priority % len(GENERAL_DOMAINS)]
            case = build_case(
                index,
                row,
                domain=domain,
                policy=policy,
                baseline_weights=baseline,
                calibration=baseline_calibration,
                maximum_candidates=int(lock["sampling"]["maximum_candidates"]),
                split_cache=split_cache,
                query_cache=query_cache,
            )
            if case is None:
                counters["unusable_positions"] += 1
                continue
            counters["candidate_cases"] += 1
            gold = int(case["gold_index"])
            if gold < 0:
                counters["retrieval_misses"] += 1
            else:
                bases = [float(value[2]) for value in case["candidates"]]
                residuals = [
                    float(delta[np.asarray(value[1], dtype=np.int64)].sum())
                    for value in case["candidates"]
                ]
                residual_order = sorted(residuals, reverse=True)
                base_order = sorted(bases, reverse=True)
                active = (
                    alpha != 0.0
                    and residual_order[0] - residual_order[1]
                    >= activation_margin
                    and base_order[0] - base_order[1] <= maximum_base_margin
                )
                scores = [
                    base + (alpha * residual if active else 0.0)
                    for base, residual in zip(bases, residuals, strict=True)
                ]
                baseline_rank = rank(bases, gold)
                candidate_rank = rank(scores, gold)
                counters["activated_cases"] += int(active)
                for target, observed in (
                    (baseline_metrics, baseline_rank),
                    (candidate_metrics, candidate_rank),
                ):
                    target["cases"] += 1
                    target["top1"] += int(observed == 1)
                    target["top3"] += int(observed <= 3)
                    target["reciprocal_micro"] += round(1_000_000 / observed)
            if counters["candidate_cases"] >= int(lock["sampling"]["maximum_cases"]):
                break
    baseline_result = summarize(baseline_metrics)
    candidate_result = summarize(candidate_metrics)
    deltas = {
        name: float(candidate_result[name]) - float(baseline_result[name])
        for name in ("top1", "top3", "mrr")
    }
    gate = lock["promotion_gate"]
    checks = {
        "minimum_reachable_cases": int(candidate_result["cases"])
        >= int(gate["minimum_reachable_cases"]),
        "top1": deltas["top1"] >= float(gate["minimum_top1_delta"]),
        "top3": deltas["top3"] >= float(gate["minimum_top3_delta"]),
        "mrr": deltas["mrr"] >= float(gate["minimum_mrr_delta"]),
        "candidate_membership_unchanged": True,
        "base_quantized_bytes_match": True,
    }
    result = {
        "schema": "cnime-novel-context-untouched-confirmation-v1",
        "milestone": "M0.8/Q1.5-R15-06",
        "status": "passed" if all(checks.values()) else "failed",
        "opened_once": True,
        "closed_permanently": True,
        "test_text_emitted": False,
        "candidate_membership_mutation": False,
        "sampling": sampling,
        "counters": dict(counters),
        "baseline": baseline_result,
        "candidate": candidate_result,
        "delta": deltas,
        "checks": checks,
        "seconds": time.perf_counter() - started,
        "inputs": {name: evidence(path) for name, path in paths.items()},
        "lock": evidence(args.lock),
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result["status"] == "passed" else 2


if __name__ == "__main__":
    raise SystemExit(main())
