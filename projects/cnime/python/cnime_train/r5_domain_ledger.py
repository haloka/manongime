"""Validation-only domain-shift ledger for R5 multi-word retrieval."""

from __future__ import annotations

from collections import Counter, defaultdict
from collections.abc import Mapping, Sequence

from .multiword_error_ledger import TrainingReachability


def frequency_band(count: int) -> str:
    if count <= 0:
        return "unseen"
    if count == 1:
        return "singleton"
    if count <= 4:
        return "count-2-4"
    if count <= 15:
        return "count-5-15"
    return "count-16-plus"


def classify_r5_failure(
    *,
    selected: bool,
    raw_union: bool,
    reachability: TrainingReachability,
) -> str:
    if selected:
        return "recalled"
    if raw_union:
        return "bounded-pool-prune"
    if reachability.train_count == 0:
        return "unseen-boundary-sequence"
    if reachability.maximum_context_order >= 2:
        return "direct-context-coverage"
    if reachability.bridge_count:
        return "bridge-coverage"
    if reachability.domain_count:
        return "domain-long-tail"
    return "cross-domain-long-tail"


def summarize_domain_ledger(
    rows: Sequence[Mapping[str, object]],
) -> dict[str, object]:
    if not rows:
        raise ValueError("R5 domain ledger is empty")
    totals = Counter()
    domains: dict[str, Counter[str]] = defaultdict(Counter)
    failures = Counter()
    frequency = Counter()
    context_order = Counter()
    for row in rows:
        domain = str(row["domain"])
        outcome = str(row["failure"])
        band = str(row["frequency_band"])
        order = int(row["maximum_context_order"])
        totals["eligible"] += 1
        totals["raw_hit"] += int(bool(row["raw_union_hit"]))
        totals["selected_hit"] += int(bool(row["selected_hit"]))
        domains[domain]["eligible"] += 1
        domains[domain]["raw_hit"] += int(bool(row["raw_union_hit"]))
        domains[domain]["selected_hit"] += int(bool(row["selected_hit"]))
        failures[outcome] += 1
        frequency[band] += 1
        context_order[str(order)] += 1

    def rate(numerator: int, denominator: int) -> float:
        return numerator / denominator if denominator else 0.0

    overall = rate(totals["selected_hit"], totals["eligible"])
    domain_metrics = {}
    for domain, values in sorted(domains.items()):
        selected = rate(values["selected_hit"], values["eligible"])
        domain_metrics[domain] = {
            "eligible": values["eligible"],
            "raw_union_recall": rate(
                values["raw_hit"], values["eligible"]
            ),
            "selected_recall": selected,
            "drift_from_overall_percentage_points": 100.0
            * (selected - overall),
        }
    worst_domain, worst = min(
        domain_metrics.items(),
        key=lambda item: (item[1]["selected_recall"], item[0]),
    )
    return {
        "eligible": totals["eligible"],
        "raw_union_recall": rate(totals["raw_hit"], totals["eligible"]),
        "selected_recall": overall,
        "failures": dict(sorted(failures.items())),
        "train_frequency_bands": dict(sorted(frequency.items())),
        "maximum_context_order": dict(sorted(context_order.items())),
        "domains": domain_metrics,
        "worst_domain": {
            "domain": worst_domain,
            **worst,
        },
    }
