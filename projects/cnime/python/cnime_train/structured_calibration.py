from __future__ import annotations

from dataclasses import dataclass
from typing import Sequence


@dataclass(frozen=True)
class SelectiveRecord:
    baseline_target_rank: int
    model_target_rank: int
    model_top_index: int
    model_advantage_over_baseline: float
    baseline_index: int = 0
    eligible: bool = True


def evaluate_selective_gate(
    records: Sequence[SelectiveRecord], threshold: float | None
) -> dict[str, float | int | None]:
    correct = 0
    reciprocal_rank = 0.0
    accepted = 0
    improved = 0
    harmed = 0
    neutral = 0
    for record in records:
        use_model = (
            threshold is not None
            and record.eligible
            and record.model_top_index != record.baseline_index
            and record.model_advantage_over_baseline >= threshold
        )
        rank = record.model_target_rank if use_model else record.baseline_target_rank
        correct += int(rank == 1)
        reciprocal_rank += 1.0 / rank if rank > 0 else 0.0
        if use_model:
            accepted += 1
            baseline_correct = record.baseline_target_rank == 1
            model_correct = record.model_target_rank == 1
            improved += int(model_correct and not baseline_correct)
            harmed += int(baseline_correct and not model_correct)
            neutral += int(model_correct == baseline_correct)
    cases = len(records)
    return {
        "threshold": threshold,
        "cases": cases,
        "accepted": accepted,
        "coverage": accepted / cases if cases else 0.0,
        "top1": correct / cases if cases else 0.0,
        "mrr": reciprocal_rank / cases if cases else 0.0,
        "improved": improved,
        "harmed": harmed,
        "neutral": neutral,
        "net_correct_change": improved - harmed,
    }


def fit_selective_gate(records: Sequence[SelectiveRecord]) -> dict[str, float | int | None]:
    best = evaluate_selective_gate(records, None)
    decisions = sorted(
        (
            record
            for record in records
            if record.eligible and record.model_top_index != record.baseline_index
        ),
        key=lambda record: record.model_advantage_over_baseline,
        reverse=True,
    )
    index = 0
    while index < len(decisions):
        threshold = decisions[index].model_advantage_over_baseline
        index += 1
        while (
            index < len(decisions)
            and decisions[index].model_advantage_over_baseline == threshold
        ):
            index += 1
        current = evaluate_selective_gate(records, threshold)
        current_key = (
            int(current["net_correct_change"]),
            -int(current["harmed"]),
            -int(current["accepted"]),
        )
        best_key = (
            int(best["net_correct_change"]),
            -int(best["harmed"]),
            -int(best["accepted"]),
        )
        if current_key > best_key:
            best = current
    return best
