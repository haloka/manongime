#!/usr/bin/env python3
"""Build a bounded, domain-labelled neural next-word ranking dataset."""

from __future__ import annotations

import argparse
import csv
import hashlib
import heapq
import json
from itertools import groupby
from pathlib import Path
from typing import Iterator


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--train", type=Path, required=True)
    parser.add_argument("--validation", type=Path, required=True)
    parser.add_argument("--test", type=Path, required=True)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--stage-manifest", type=Path)
    source.add_argument(
        "--domain-map",
        type=Path,
        help="Existing frozen ranking JSONL used only for case_id-to-domain mapping",
    )
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--train-cases", type=int, default=50_000)
    parser.add_argument("--validation-cases", type=int, default=10_000)
    parser.add_argument("--test-cases", type=int, default=10_000)
    return parser.parse_args()


def case_score(case_id: str) -> int:
    return int.from_bytes(
        hashlib.sha256(f"cnime-nextword-neural-v1\0{case_id}".encode()).digest()[:8],
        "big",
    )


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def domain_ranges(manifest: dict[str, object], split: str) -> list[tuple[int, str]]:
    sources = manifest["splits"][split]["sources"]
    total = 0
    result = []
    for source in sources:
        total += int(source["lines"])
        result.append((total, str(source["domain"])))
    return result


def case_domain(case_id: str, ranges: list[tuple[int, str]]) -> str:
    sentence_index = int(case_id.split("-")[-2], 16)
    for upper, domain in ranges:
        if sentence_index < upper:
            return domain
    raise ValueError(f"case sentence index is outside staged split: {case_id}")


def load_domain_map(path: Path) -> dict[str, str]:
    result = {}
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            if not raw.strip():
                continue
            value = json.loads(raw)
            case_id = str(value["case_id"])
            domain = str(value["domain"])
            previous = result.setdefault(case_id, domain)
            if previous != domain:
                raise ValueError(
                    f"{path}:{line_number}: conflicting domain for {case_id}"
                )
    if not result:
        raise ValueError(f"{path}: domain map is empty")
    return result


def grouped_rows(path: Path) -> Iterator[list[dict[str, str]]]:
    with path.open(encoding="utf-8", newline="") as source:
        rows = csv.DictReader(source, delimiter="\t")
        for _, group in groupby(rows, key=lambda row: row["case_id"]):
            yield list(group)


def to_case(rows: list[dict[str, str]], domain: str) -> dict[str, object]:
    first = rows[0]
    target_row = next(
        (row for row in rows if row["candidate"] == first["target"]), None
    )
    if target_row is None:
        raise ValueError(f"case {first['case_id']}: target is absent from candidates")
    return {
        "case_id": first["case_id"],
        "split": first["split"],
        "domain": domain,
        "source_class": first["source_class"],
        "source_group": f"next-word-{domain}-{first['split']}",
        "context": first["context"],
        "pinyin": first["pinyin"],
        "target": first["target"],
        "input_mode": "exact",
        "correction_kind": "none",
        "correction_cost": 0,
        "correction_count": 0,
        "segment_count": int(target_row["segment_count"]),
        "candidates": [
            {
                "term": row["candidate"],
                "stable_id": row["stable_id"],
                "base_weight": float(row["base_weight"]),
                "ngram_scores": [
                    float(row.get(f"ngram_order_{order}", 0.0) or 0.0)
                    for order in range(1, 6)
                ],
                "token_count": int(row["segment_count"]),
            }
            for row in rows
        ],
    }


def select_cases(
    path: Path,
    limit: int,
    ranges: list[tuple[int, str]] | None,
    case_domains: dict[str, str] | None,
) -> list[dict[str, object]]:
    if limit <= 0:
        raise ValueError("case limits must be positive")
    heap: list[tuple[int, str, dict[str, object]]] = []
    for rows in grouped_rows(path):
        case_id = rows[0]["case_id"]
        if case_domains is not None:
            if case_id not in case_domains:
                continue
            domain = case_domains[case_id]
        else:
            assert ranges is not None
            domain = case_domain(case_id, ranges)
        value = to_case(rows, domain)
        score = case_score(case_id)
        item = (-score, case_id, value)
        if len(heap) < limit:
            heapq.heappush(heap, item)
        elif score < -heap[0][0]:
            heapq.heapreplace(heap, item)
    return [item[2] for item in sorted(heap, key=lambda item: (-item[0], item[1]))]


def fingerprint(case: dict[str, object]) -> tuple[str, str, str, str]:
    return (
        str(case["domain"]),
        str(case["context"]),
        str(case["pinyin"]),
        str(case["target"]),
    )


def main() -> int:
    args = parse_args()
    manifest = (
        json.loads(args.stage_manifest.read_text(encoding="utf-8"))
        if args.stage_manifest
        else None
    )
    case_domains = load_domain_map(args.domain_map) if args.domain_map else None
    selected = {
        "test": select_cases(
            args.test,
            args.test_cases,
            domain_ranges(manifest, "test") if manifest else None,
            case_domains,
        ),
        "validation": select_cases(
            args.validation,
            args.validation_cases,
            domain_ranges(manifest, "validation") if manifest else None,
            case_domains,
        ),
        "train": select_cases(
            args.train,
            args.train_cases,
            domain_ranges(manifest, "train") if manifest else None,
            case_domains,
        ),
    }
    seen = set()
    dropped = {}
    for split in ("test", "validation", "train"):
        kept = []
        for case in selected[split]:
            key = fingerprint(case)
            if key in seen:
                continue
            seen.add(key)
            kept.append(case)
        dropped[split] = len(selected[split]) - len(kept)
        selected[split] = kept

    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("w", encoding="utf-8", newline="\n") as sink:
        for split in ("test", "validation", "train"):
            for case in selected[split]:
                sink.write(
                    json.dumps(case, ensure_ascii=False, separators=(",", ":")) + "\n"
                )
    report = {
        "schema": "cnime-nextword-neural-dataset-v2",
        "base_feature_dim": 9,
        "release_asset_allowed": False,
        "heldout_used_for_training": False,
        "domain_map_source": str(args.domain_map) if args.domain_map else None,
        "domain_map_source_sha256": (
            sha256_file(args.domain_map) if args.domain_map else None
        ),
        "counts": {split: len(cases) for split, cases in selected.items()},
        "cross_split_duplicates_dropped": dropped,
        "domains": sorted(
            {str(case["domain"]) for cases in selected.values() for case in cases}
        ),
        "sha256": sha256_file(args.out),
    }
    args.out.with_suffix(".manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
