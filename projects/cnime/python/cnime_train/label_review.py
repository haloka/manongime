"""Validation and application of human-reviewed keystroke labels."""

from __future__ import annotations

import csv
import json
from collections.abc import Mapping
from pathlib import Path


def _load_targets(path: Path) -> dict[str, tuple[str, str]]:
    result = {}
    with path.open(encoding="utf-8", newline="") as source:
        reader = csv.DictReader(source, delimiter="\t")
        required = {"case_id", "actions", "target_text"}
        if reader.fieldnames is None or not required.issubset(reader.fieldnames):
            raise ValueError(f"{path}: invalid keystroke case header")
        for row in reader:
            case_id = str(row["case_id"])
            if case_id in result:
                raise ValueError(f"{path}: duplicate case {case_id}")
            result[case_id] = (
                str(row["actions"]).replace("|", ""),
                str(row["target_text"]),
            )
    return result


def load_keystroke_label_review(
    path: Path,
    cases_path: Path,
) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if value.get("schema") != "cnime-keystroke-label-review-v1":
        raise ValueError(f"{path}: unsupported label review schema")
    targets = _load_targets(cases_path)
    if int(value.get("reviewed_case_count", 0)) != len(targets):
        raise ValueError(f"{path}: reviewed case count does not match source")
    corrections = value.get("gold_corrections")
    hard_negatives = value.get("hard_negatives")
    if not isinstance(corrections, list) or not isinstance(hard_negatives, list):
        raise ValueError(f"{path}: review entries are missing")

    seen = set()
    effective = {case_id: target for case_id, (_, target) in targets.items()}
    for entry in corrections:
        if not isinstance(entry, Mapping):
            raise TypeError(f"{path}: correction is not an object")
        case_id = str(entry["case_id"])
        if case_id in seen or case_id not in targets:
            raise ValueError(f"{path}: invalid or duplicate review case {case_id}")
        seen.add(case_id)
        source_input, source_target = targets[case_id]
        if str(entry["input"]) != source_input:
            raise ValueError(f"{path}: input mismatch for {case_id}")
        if str(entry["previous"]) != source_target:
            raise ValueError(f"{path}: previous target mismatch for {case_id}")
        corrected = str(entry["corrected"])
        if not corrected:
            raise ValueError(f"{path}: empty corrected target for {case_id}")
        effective[case_id] = corrected

    negatives = {}
    for entry in hard_negatives:
        if not isinstance(entry, Mapping):
            raise TypeError(f"{path}: hard negative is not an object")
        case_id = str(entry["case_id"])
        if case_id in seen or case_id not in targets:
            raise ValueError(f"{path}: invalid or duplicate review case {case_id}")
        seen.add(case_id)
        source_input, source_target = targets[case_id]
        if str(entry["input"]) != source_input:
            raise ValueError(f"{path}: input mismatch for {case_id}")
        if str(entry["positive"]) != source_target:
            raise ValueError(f"{path}: positive target mismatch for {case_id}")
        negative = str(entry["negative"])
        if not negative or negative == source_target:
            raise ValueError(f"{path}: invalid hard negative for {case_id}")
        negatives[case_id] = {
            "positive": source_target,
            "negative": negative,
            "kind": str(entry["kind"]),
        }
    return {
        "schema": "cnime-keystroke-label-review-applied-v1",
        "reviewed_cases": len(targets),
        "effective_targets": effective,
        "gold_corrections": len(corrections),
        "hard_negatives": negatives,
    }
