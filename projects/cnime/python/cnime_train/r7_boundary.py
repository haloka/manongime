"""Train-only deeper direct-boundary overlay for Q1.5 R7."""

from __future__ import annotations

import json
import pickle
from collections.abc import Mapping
from pathlib import Path

from .phrase_retrieval import (
    BoundedBucket,
    context_key,
    iter_token_sentences,
    load_phrase_index,
    load_stage_manifest,
    sha256_file,
    valid_gold,
)


LOCK_SCHEMA = "cnime-nextword-r7-boundary-source-lock-v1"
OVERLAY_SCHEMA = "cnime-nextword-r7-boundary-overlay-v1"


def _lookup(mapping: Mapping[object, object], key: int) -> object:
    if key in mapping:
        return mapping[key]
    return mapping.get(str(key), {})


def build_boundary_overlay(
    lock_path: Path,
    output_path: Path,
) -> dict[str, object]:
    lock = json.loads(lock_path.read_text(encoding="utf-8"))
    if lock.get("schema") != LOCK_SCHEMA:
        raise ValueError("unsupported R7 boundary source lock")
    if (
        lock.get("release_asset_allowed") is not False
        or lock.get("test_read") is not False
    ):
        raise ValueError("R7 boundary inventory must remain train-only")
    root = lock_path.resolve().parents[2]
    stage_manifest_path = root / str(lock["stage_manifest"]["path"])
    base_index_path = root / str(lock["base_index"]["path"])
    if (
        sha256_file(stage_manifest_path)
        != lock["stage_manifest"]["sha256"]
        or sha256_file(base_index_path) != lock["base_index"]["sha256"]
    ):
        raise ValueError("R7 locked train inventory sources changed")
    stage_manifest = load_stage_manifest(stage_manifest_path)
    train_path = Path(str(stage_manifest["splits"]["train"]["output"]))
    maximum_rank = {
        int(span): int(capacity)
        for span, capacity in lock["inventory_contract"][
            "maximum_rank_per_span"
        ].items()
    }
    additional = {
        int(span): int(capacity)
        for span, capacity in lock["inventory_contract"][
            "additional_candidates_per_span"
        ].items()
    }
    if (
        set(maximum_rank) != {2, 3}
        or set(additional) != {2, 3}
        or any(maximum_rank[span] <= additional[span] for span in (2, 3))
    ):
        raise ValueError("R7 direct inventory capacities are invalid")

    buckets: dict[str, BoundedBucket] = {}
    scanned_sentences = 0
    scanned_positions = 0
    for tokens in iter_token_sentences(train_path):
        scanned_sentences += 1
        for position in range(1, len(tokens)):
            scanned_positions += 1
            key = tokens[position - 1]
            bucket = buckets.get(key)
            if bucket is None:
                bucket = BoundedBucket(maximum_rank)
                buckets[key] = bucket
            for span in (2, 3):
                term = valid_gold(tokens, position, span)
                if term is not None:
                    bucket.add(term, span)

    base = load_phrase_index(base_index_path)
    base_direct = base.get("multi_direct")
    if not isinstance(base_direct, Mapping):
        raise ValueError("R7 locked base index has no multi-direct layer")
    packed: dict[str, list[tuple[str, int, int]]] = {}
    for key, bucket in buckets.items():
        existing = {
            (str(term), int(span))
            for term, _, span in base_direct.get(key, ())
        }
        selected = []
        for span in (2, 3):
            values = [
                (term, count, candidate_span)
                for term, count, candidate_span in bucket.finish()
                if candidate_span == span
                and (term, candidate_span) not in existing
            ][: additional[span]]
            selected.extend(values)
        if selected:
            packed[key] = sorted(
                selected,
                key=lambda value: (-value[1], value[2], value[0]),
            )
    overlay = {
        "schema": OVERLAY_SCHEMA,
        "association_direct": packed,
        "association_context": {},
        "config": {
            "maximum_rank_per_span": maximum_rank,
            "additional_candidates_per_span": additional,
        },
    }
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with output_path.open("wb") as sink:
        pickle.dump(overlay, sink, protocol=5)
    entries = {
        str(span): sum(
            candidate_span == span
            for values in packed.values()
            for _, _, candidate_span in values
        )
        for span in (2, 3)
    }
    report = {
        "schema": f"{OVERLAY_SCHEMA}-manifest",
        "milestone": "M0.8/Q1.5-R7-02",
        "train_only": True,
        "release_asset_allowed": False,
        "validation_used_for_inventory_terms": False,
        "test_read": False,
        "r5_frozen_read": False,
        "r6_frozen_read": False,
        "source_lock_sha256": sha256_file(lock_path),
        "stage_manifest_sha256": sha256_file(stage_manifest_path),
        "base_index_sha256": sha256_file(base_index_path),
        "train_path": str(train_path.resolve()),
        "scanned_sentences": scanned_sentences,
        "scanned_positions": scanned_positions,
        "keys": len(packed),
        "entries": entries,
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


def load_boundary_overlay(path: Path) -> dict[str, object]:
    with path.open("rb") as source:
        value = pickle.load(source)
    if not isinstance(value, dict) or value.get("schema") != OVERLAY_SCHEMA:
        raise ValueError(f"{path}: invalid R7 boundary overlay")
    return value


def build_contextual_replacement_overlay(
    lock_path: Path,
    boundary_overlay_path: Path,
    output_path: Path,
    *,
    direct_limits: Mapping[int, int],
    minimum_counts: Mapping[int, int],
    context_orders: tuple[int, ...] = (2, 3, 4),
    context_candidates_per_span: int = 4,
) -> dict[str, object]:
    """Learn exact train-only contexts for locked deep-direct candidates."""

    if (
        set(direct_limits) != {2, 3}
        or set(minimum_counts) != {2, 3}
        or any(value <= 0 for value in direct_limits.values())
        or any(value <= 0 for value in minimum_counts.values())
        or not context_orders
        or any(order not in {2, 3, 4} for order in context_orders)
        or context_candidates_per_span <= 0
    ):
        raise ValueError("invalid R7 contextual replacement capacities")
    lock = json.loads(lock_path.read_text(encoding="utf-8"))
    if lock.get("schema") != LOCK_SCHEMA or lock.get("test_read") is not False:
        raise ValueError("unsupported R7 contextual replacement source lock")
    root = lock_path.resolve().parents[2]
    stage_manifest_path = root / str(lock["stage_manifest"]["path"])
    if sha256_file(stage_manifest_path) != lock["stage_manifest"]["sha256"]:
        raise ValueError("R7 locked stage manifest changed")
    stage_manifest = load_stage_manifest(stage_manifest_path)
    train_path = Path(str(stage_manifest["splits"]["train"]["output"]))
    boundary = load_boundary_overlay(boundary_overlay_path)

    selected_direct: dict[str, list[tuple[str, int, int]]] = {}
    allowed: dict[str, dict[int, set[str]]] = {}
    for key, values in boundary["association_direct"].items():
        selected = []
        by_span: dict[int, set[str]] = {}
        for span in (2, 3):
            span_values = [
                (str(term), int(count), int(candidate_span))
                for term, count, candidate_span in values
                if int(candidate_span) == span
                and int(count) >= minimum_counts[span]
            ][: direct_limits[span]]
            selected.extend(span_values)
            by_span[span] = {term for term, _, _ in span_values}
        if selected:
            selected_direct[str(key)] = selected
            allowed[str(key)] = by_span

    tables: dict[
        int, dict[tuple[str, ...], BoundedBucket]
    ] = {order: {} for order in context_orders}
    scanned_sentences = 0
    scanned_positions = 0
    matched_positions = 0
    bucket_capacities = {
        2: context_candidates_per_span,
        3: context_candidates_per_span,
    }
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
            for order in context_orders:
                if position < order:
                    continue
                key = context_key(tokens, position, order)
                bucket = tables[order].get(key)
                if bucket is None:
                    bucket = BoundedBucket(bucket_capacities)
                    tables[order][key] = bucket
                for term, span in phrases:
                    bucket.add(term, span)

    packed_context = {
        order: {
            key: bucket.finish()
            for key, bucket in table.items()
        }
        for order, table in tables.items()
    }
    overlay = {
        "schema": OVERLAY_SCHEMA,
        "association_direct": selected_direct,
        "association_context": packed_context,
        "config": {
            "direct_limits": dict(direct_limits),
            "minimum_counts": dict(minimum_counts),
            "context_orders": list(context_orders),
            "context_candidates_per_span": context_candidates_per_span,
        },
    }
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with output_path.open("wb") as sink:
        pickle.dump(overlay, sink, protocol=5)
    entries = {
        str(order): {
            str(span): sum(
                candidate_span == span
                for values in table.values()
                for _, _, candidate_span in values
            )
            for span in (2, 3)
        }
        for order, table in packed_context.items()
    }
    report = {
        "schema": f"{OVERLAY_SCHEMA}-contextual-manifest",
        "milestone": "M0.8/Q1.5-R7-04",
        "train_only": True,
        "validation_used_for_inventory_terms": False,
        "test_read": False,
        "r5_frozen_read": False,
        "r6_frozen_read": False,
        "source_lock_sha256": sha256_file(lock_path),
        "boundary_overlay_sha256": sha256_file(boundary_overlay_path),
        "stage_manifest_sha256": sha256_file(stage_manifest_path),
        "scanned_sentences": scanned_sentences,
        "scanned_positions": scanned_positions,
        "matched_positions": matched_positions,
        "direct_entries": sum(
            len(values) for values in selected_direct.values()
        ),
        "context_keys": {
            str(order): len(table)
            for order, table in packed_context.items()
        },
        "context_entries": entries,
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
