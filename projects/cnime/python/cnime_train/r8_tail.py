"""Train-only R8 context evidence for direct long-tail candidates."""

from __future__ import annotations

import json
import pickle
from collections.abc import Mapping
from pathlib import Path

from .phrase_retrieval import (
    BoundedBucket,
    context_key,
    iter_token_sentences,
    load_stage_manifest,
    sha256_file,
    valid_gold,
)
from .r7_boundary import load_boundary_overlay


LOCK_SCHEMA = "cnime-nextword-r8-tail-context-lock-v1"
INVENTORY_SCHEMA = "cnime-nextword-r8-tail-context-inventory-v1"


def load_lock(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if value.get("schema") != LOCK_SCHEMA:
        raise ValueError(f"{path}: unsupported R8 tail-context lock")
    candidate = value.get("candidate_contract")
    isolation = value.get("isolation")
    if not isinstance(candidate, Mapping) or not isinstance(
        isolation, Mapping
    ):
        raise ValueError("R8 lock is missing candidate or isolation contract")
    if (
        isolation.get("train_only_inventory") is not True
        or isolation.get("validation_used_for_inventory_terms") is not False
        or isolation.get("r7_frozen_read_for_generation") is not False
    ):
        raise ValueError("R8 train/frozen isolation contract is invalid")
    orders = tuple(int(value) for value in candidate["context_orders"])
    if not orders or any(order not in {2, 3, 4} for order in orders):
        raise ValueError("R8 context orders are invalid")
    return value


def _resolve_locked_path(
    root: Path, evidence: Mapping[str, object]
) -> Path:
    path = root / str(evidence["path"])
    if sha256_file(path) != str(evidence["sha256"]):
        raise ValueError(f"R8 locked source changed: {path}")
    return path


def _head_and_tail(
    boundary: Mapping[str, object],
    *,
    head_limits: Mapping[int, int],
    head_minimum_counts: Mapping[int, int],
    maximum_ranks: Mapping[int, int],
) -> tuple[
    dict[str, list[tuple[str, int, int]]],
    dict[str, list[tuple[str, int, int]]],
]:
    head: dict[str, list[tuple[str, int, int]]] = {}
    tail: dict[str, list[tuple[str, int, int]]] = {}
    direct = boundary.get("association_direct")
    if not isinstance(direct, Mapping):
        raise ValueError("R8 boundary inventory has no direct candidates")
    for raw_key, raw_values in direct.items():
        key = str(raw_key)
        head_values = []
        tail_values = []
        for span in (2, 3):
            values = [
                (str(term), int(count), int(candidate_span))
                for term, count, candidate_span in raw_values
                if int(candidate_span) == span
            ][: maximum_ranks[span]]
            selected_head = [
                value
                for value in values
                if value[1] >= head_minimum_counts[span]
            ][: head_limits[span]]
            selected_terms = {value[0] for value in selected_head}
            head_values.extend(selected_head)
            tail_values.extend(
                value for value in values if value[0] not in selected_terms
            )
        if head_values:
            head[key] = sorted(
                head_values, key=lambda value: (-value[1], value[2], value[0])
            )
        if tail_values:
            tail[key] = sorted(
                tail_values, key=lambda value: (-value[1], value[2], value[0])
            )
    return head, tail


def build_tail_context_inventory(
    lock_path: Path, output_path: Path
) -> dict[str, object]:
    if output_path.exists():
        raise FileExistsError(f"R8 inventory already exists: {output_path}")
    lock = load_lock(lock_path)
    root = lock_path.resolve().parents[2]
    sources = lock["source_contract"]
    assert isinstance(sources, Mapping)
    _resolve_locked_path(root, sources["r7_train_lock"])
    stage_path = _resolve_locked_path(root, sources["stage_manifest"])
    boundary_path = _resolve_locked_path(root, sources["boundary_inventory"])
    _resolve_locked_path(root, sources["base_index"])
    stage = load_stage_manifest(stage_path)
    train_path = Path(str(stage["splits"]["train"]["output"]))
    boundary = load_boundary_overlay(boundary_path)
    contract = lock["candidate_contract"]
    assert isinstance(contract, Mapping)
    head_limits = {
        int(span): int(limit)
        for span, limit in contract["head_limit_per_span"].items()
    }
    minimum_counts = {
        int(span): int(count)
        for span, count in contract["head_minimum_train_count"].items()
    }
    maximum_ranks = {
        int(span): int(rank)
        for span, rank in contract[
            "maximum_direct_rank_per_span"
        ].items()
    }
    if set(head_limits) != {2, 3} or set(minimum_counts) != {2, 3}:
        raise ValueError("R8 head profile must define two and three spans")
    head, tail = _head_and_tail(
        boundary,
        head_limits=head_limits,
        head_minimum_counts=minimum_counts,
        maximum_ranks=maximum_ranks,
    )
    allowed = {
        key: {
            span: {
                term
                for term, _, candidate_span in values
                if candidate_span == span
            }
            for span in (2, 3)
        }
        for key, values in tail.items()
    }
    orders = tuple(int(value) for value in contract["context_orders"])
    capacity = int(contract["inventory_context_candidates_per_span"])
    bucket_capacities = {2: capacity, 3: capacity}
    tables: dict[
        int, dict[tuple[str, ...], BoundedBucket]
    ] = {order: {} for order in orders}
    scanned_sentences = 0
    scanned_positions = 0
    matched_positions = 0
    for tokens in iter_token_sentences(train_path):
        scanned_sentences += 1
        for position in range(1, len(tokens)):
            scanned_positions += 1
            candidates = allowed.get(tokens[position - 1])
            if candidates is None:
                continue
            phrases = []
            for span in (2, 3):
                term = valid_gold(tokens, position, span)
                if term is not None and term in candidates[span]:
                    phrases.append((term, span))
            if not phrases:
                continue
            matched_positions += 1
            for order in orders:
                if position < order:
                    continue
                key = context_key(tokens, position, order)
                bucket = tables[order].get(key)
                if bucket is None:
                    bucket = BoundedBucket(bucket_capacities)
                    tables[order][key] = bucket
                for term, span in phrases:
                    bucket.add(term, span)
    packed = {
        order: {key: bucket.finish() for key, bucket in table.items()}
        for order, table in tables.items()
    }
    inventory = {
        "schema": INVENTORY_SCHEMA,
        "head_direct": head,
        "tail_direct": tail,
        "tail_context": packed,
        "config": {
            "head_limits": head_limits,
            "head_minimum_counts": minimum_counts,
            "maximum_ranks": maximum_ranks,
            "context_orders": list(orders),
            "inventory_context_candidates_per_span": capacity,
        },
    }
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with output_path.open("wb") as sink:
        pickle.dump(inventory, sink, protocol=5)
    report = {
        "schema": f"{INVENTORY_SCHEMA}-manifest",
        "milestone": "M0.8/Q1.5-R8-02",
        "train_only": True,
        "validation_used_for_inventory_terms": False,
        "r7_frozen_read_for_generation": False,
        "source_lock_sha256": sha256_file(lock_path),
        "stage_manifest_sha256": sha256_file(stage_path),
        "boundary_inventory_sha256": sha256_file(boundary_path),
        "train_path": str(train_path.resolve()),
        "scanned_sentences": scanned_sentences,
        "scanned_positions": scanned_positions,
        "matched_positions": matched_positions,
        "head_entries": sum(len(values) for values in head.values()),
        "tail_direct_entries": sum(len(values) for values in tail.values()),
        "context_keys": {
            str(order): len(table) for order, table in packed.items()
        },
        "context_entries": {
            str(order): {
                str(span): sum(
                    candidate_span == span
                    for values in table.values()
                    for _, _, candidate_span in values
                )
                for span in (2, 3)
            }
            for order, table in packed.items()
        },
        "output": {
            "path": str(output_path.resolve()),
            "bytes": output_path.stat().st_size,
            "sha256": sha256_file(output_path),
        },
    }
    output_path.with_suffix(".manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


def load_tail_context_inventory(path: Path) -> dict[str, object]:
    with path.open("rb") as source:
        value = pickle.load(source)
    if not isinstance(value, dict) or value.get("schema") != INVENTORY_SCHEMA:
        raise ValueError(f"{path}: invalid R8 tail-context inventory")
    return value


def select_tail_context_overlay(
    inventory: Mapping[str, object],
    *,
    context_minimum_count: int,
    context_candidates_per_span: int,
    include_tail_direct: bool,
) -> dict[str, object]:
    if context_minimum_count <= 0 or context_candidates_per_span <= 0:
        raise ValueError("R8 context selection bounds must be positive")
    config = inventory["config"]
    assert isinstance(config, Mapping)
    if context_candidates_per_span > int(
        config["inventory_context_candidates_per_span"]
    ):
        raise ValueError("R8 selection exceeds context inventory capacity")
    head = inventory["head_direct"]
    tail = inventory["tail_direct"]
    assert isinstance(head, Mapping) and isinstance(tail, Mapping)
    direct = {
        str(key): list(values) for key, values in head.items()
    }
    if include_tail_direct:
        for key, values in tail.items():
            combined = direct.setdefault(str(key), [])
            combined.extend(values)
            combined.sort(
                key=lambda value: (-int(value[1]), int(value[2]), str(value[0]))
            )
    selected_context = {}
    for order, table in inventory["tail_context"].items():
        selected_table = {}
        for key, values in table.items():
            selected = []
            for span in (2, 3):
                selected.extend(
                    [
                        value
                        for value in values
                        if int(value[2]) == span
                        and int(value[1]) >= context_minimum_count
                    ][:context_candidates_per_span]
                )
            if selected:
                selected_table[key] = selected
        selected_context[int(order)] = selected_table
    return {
        "association_direct": direct,
        "association_context": selected_context,
        "selection": {
            "context_minimum_count": context_minimum_count,
            "context_candidates_per_span": context_candidates_per_span,
            "include_tail_direct": include_tail_direct,
            "direct_entries": sum(len(values) for values in direct.values()),
            "context_keys": {
                str(order): len(table)
                for order, table in selected_context.items()
            },
            "context_entries": {
                str(order): sum(len(values) for values in table.values())
                for order, table in selected_context.items()
            },
        },
    }
