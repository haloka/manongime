#!/usr/bin/env python3
"""Summarize CNIME ranking predictions overall and by domain."""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def empty_stats() -> dict[str, float]:
    return {
        "cases": 0,
        "model_top1": 0,
        "model_recall3": 0,
        "model_rr": 0.0,
        "base_top1": 0,
        "base_recall3": 0,
        "base_rr": 0.0,
        "improved": 0,
        "regressed": 0,
        "unchanged": 0,
    }


def add_case(
    stats: dict[str, float],
    model_rank: int,
    base_rank: int,
) -> None:
    stats["cases"] += 1
    stats["model_top1"] += int(model_rank == 1)
    stats["model_recall3"] += int(model_rank <= 3)
    stats["model_rr"] += 1.0 / model_rank
    stats["base_top1"] += int(base_rank == 1)
    stats["base_recall3"] += int(base_rank <= 3)
    stats["base_rr"] += 1.0 / base_rank
    if model_rank < base_rank:
        stats["improved"] += 1
    elif model_rank > base_rank:
        stats["regressed"] += 1
    else:
        stats["unchanged"] += 1


def finish(stats: dict[str, float]) -> dict[str, object]:
    cases = int(stats["cases"])
    if not cases:
        return {"cases": 0}
    return {
        "cases": cases,
        "model": {
            "top1": stats["model_top1"] / cases,
            "recall_at_3": stats["model_recall3"] / cases,
            "mrr": stats["model_rr"] / cases,
        },
        "base": {
            "top1": stats["base_top1"] / cases,
            "recall_at_3": stats["base_recall3"] / cases,
            "mrr": stats["base_rr"] / cases,
        },
        "paired": {
            "improved": int(stats["improved"]),
            "regressed": int(stats["regressed"]),
            "unchanged": int(stats["unchanged"]),
        },
    }


def score_case(
    rows: list[dict[str, str]],
    aggregate: dict[str, dict[str, float]],
) -> None:
    if not rows:
        return
    expected = rows[0]["expected"]
    domain = rows[0]["domain"]
    if any(row["expected"] != expected or row["domain"] != domain for row in rows):
        raise ValueError(f"inconsistent rows for case {rows[0]['case_id']}")
    base_matches = [
        index + 1 for index, row in enumerate(rows) if row["candidate"] == expected
    ]
    if len(base_matches) != 1:
        raise ValueError(f"missing or duplicate target for case {rows[0]['case_id']}")
    ranked = sorted(
        enumerate(rows),
        key=lambda item: (-float(item[1]["score"]), item[0]),
    )
    model_matches = [
        rank
        for rank, (_, row) in enumerate(ranked, 1)
        if row["candidate"] == expected
    ]
    for key in ("overall", domain):
        add_case(aggregate[key], model_matches[0], base_matches[0])


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--predictions", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()

    predictions = args.predictions.resolve()
    output = args.out.resolve()
    aggregate: dict[str, dict[str, float]] = defaultdict(empty_stats)
    with predictions.open(encoding="utf-8", newline="") as source:
        reader = csv.DictReader(source, delimiter="\t")
        if reader.fieldnames != [
            "case_id",
            "domain",
            "expected",
            "candidate",
            "score",
        ]:
            raise ValueError("unexpected prediction TSV header")
        current_id = ""
        rows: list[dict[str, str]] = []
        seen: set[str] = set()
        for row in reader:
            case_id = row["case_id"]
            if current_id and case_id != current_id:
                score_case(rows, aggregate)
                seen.add(current_id)
                rows = []
            if case_id in seen:
                raise ValueError(f"non-contiguous duplicate case: {case_id}")
            current_id = case_id
            rows.append(row)
        score_case(rows, aggregate)

    report = {
        "schema": "cnime-ranking-slice-summary-v1",
        "created_at_utc": datetime.now(timezone.utc).isoformat(),
        "predictions": str(predictions),
        "predictions_sha256": sha256_file(predictions),
        "overall": finish(aggregate.pop("overall", empty_stats())),
        "domains": {
            domain: finish(stats)
            for domain, stats in sorted(aggregate.items())
        },
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    main()
