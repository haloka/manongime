"""Train-only direct/context tail overlay for R5 compact retrieval."""

from __future__ import annotations

import hashlib
import json
import pickle
from collections.abc import Mapping
from pathlib import Path

from .phrase_retrieval import (
    BoundedBucket,
    domain_ranges,
    iter_token_sentences,
    load_phrase_index,
    load_stage_manifest,
    sha256_file,
    valid_gold,
)


OVERLAY_SCHEMA = "cnime-nextword-r5-longtail-overlay-v1"


def _fingerprint(key: object, term: str, span: int) -> int:
    value = json.dumps(
        [key, term, span],
        ensure_ascii=False,
        separators=(",", ":"),
    )
    return int.from_bytes(
        hashlib.blake2b(value.encode(), digest_size=8).digest(), "little"
    )


def _span_count(
    values: list[tuple[str, int, int]], span: int
) -> int:
    return sum(candidate_span == span for _, _, candidate_span in values)


def build_longtail_overlay(
    stage_manifest: Path,
    base_index_path: Path,
    output_path: Path,
    *,
    direct_tail_capacities: Mapping[int, int] | None = None,
    context_tail_capacities: Mapping[int, int] | None = None,
    maximum_sentences: int = 0,
) -> dict[str, object]:
    if direct_tail_capacities is None:
        direct_tail_capacities = {2: 4, 3: 4}
    if context_tail_capacities is None:
        context_tail_capacities = {2: 1, 3: 1}
    for name, capacities in (
        ("direct", direct_tail_capacities),
        ("context", context_tail_capacities),
    ):
        if set(capacities) != {2, 3} or min(capacities.values()) <= 0:
            raise ValueError(f"{name} tail capacities must define spans 2 and 3")
    stage = load_stage_manifest(stage_manifest)
    train_path = Path(str(stage["splits"]["train"]["output"]))
    base = load_phrase_index(base_index_path)
    config = base.get("config", {})
    assert isinstance(config, Mapping)
    direct_caps = {
        int(key): int(value)
        for key, value in config["multi_direct_bucket_capacities"].items()
    }
    context_caps = {
        int(key): int(value)
        for key, value in config["multi_context_bucket_capacities"].items()
    }
    direct = base["multi_direct"]
    contexts = base["multi_context"]
    assert isinstance(direct, Mapping)
    assert isinstance(contexts, Mapping)
    context_two = contexts.get(2, contexts.get("2", {}))
    assert isinstance(context_two, Mapping)

    direct_allowed = {
        str(key)
        for key, values in direct.items()
        if any(
            _span_count(values, span) >= direct_caps[span]
            for span in (2, 3)
        )
    }
    context_allowed = {
        tuple(str(value) for value in key)
        for key, values in context_two.items()
        if any(
            _span_count(values, span) >= context_caps[span]
            for span in (2, 3)
        )
    }
    base_fingerprints = set()
    for key in direct_allowed:
        for term, _, span in direct[key]:
            base_fingerprints.add(_fingerprint(("d", key), term, span))
    for key in context_allowed:
        for term, _, span in context_two[key]:
            base_fingerprints.add(_fingerprint(("c2", key), term, span))
    del base

    direct_tails: dict[str, BoundedBucket] = {}
    context_tails: dict[tuple[str, ...], BoundedBucket] = {}
    scanned_sentences = 0
    scanned_positions = 0
    tail_observations = 0
    for sentence_index, tokens in enumerate(iter_token_sentences(train_path)):
        if maximum_sentences and sentence_index >= maximum_sentences:
            break
        scanned_sentences += 1
        for position in range(1, len(tokens)):
            scanned_positions += 1
            previous = tokens[position - 1]
            context_key = (
                tuple(tokens[position - 2 : position])
                if position >= 2
                else None
            )
            for span in (2, 3):
                term = valid_gold(tokens, position, span)
                if term is None:
                    continue
                if previous in direct_allowed and _fingerprint(
                    ("d", previous), term, span
                ) not in base_fingerprints:
                    direct_tails.setdefault(
                        previous, BoundedBucket(direct_tail_capacities)
                    ).add(term, span)
                    tail_observations += 1
                if (
                    context_key in context_allowed
                    and _fingerprint(("c2", context_key), term, span)
                    not in base_fingerprints
                ):
                    context_tails.setdefault(
                        context_key, BoundedBucket(context_tail_capacities)
                    ).add(term, span)
                    tail_observations += 1

    packed_direct = {
        key: bucket.finish()
        for key, bucket in direct_tails.items()
        if bucket.counts
    }
    packed_context = {
        key: bucket.finish()
        for key, bucket in context_tails.items()
        if bucket.counts
    }
    overlay = {
        "schema": OVERLAY_SCHEMA,
        "longtail_direct": packed_direct,
        "longtail_context": {2: packed_context},
        "config": {
            "direct_tail_capacities": dict(direct_tail_capacities),
            "context_tail_capacities": dict(context_tail_capacities),
            "maximum_sentences": maximum_sentences,
        },
    }
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with output_path.open("wb") as sink:
        pickle.dump(overlay, sink, protocol=5)
    entries = {
        "direct": sum(len(values) for values in packed_direct.values()),
        "context2": sum(len(values) for values in packed_context.values()),
    }
    report = {
        "schema": f"{OVERLAY_SCHEMA}-manifest",
        "milestone": "M0.8/Q1.5-R5-02",
        "train_only": True,
        "validation_used_for_inventory": False,
        "test_read": False,
        "new_frozen_read": False,
        "stage_manifest_sha256": sha256_file(stage_manifest),
        "base_index_sha256": sha256_file(base_index_path),
        "scanned_sentences": scanned_sentences,
        "scanned_positions": scanned_positions,
        "tail_observations": tail_observations,
        "eligible_keys": {
            "direct": len(direct_allowed),
            "context2": len(context_allowed),
        },
        "output_keys": {
            "direct": len(packed_direct),
            "context2": len(packed_context),
        },
        "entries": entries,
        "bytes": output_path.stat().st_size,
        "sha256": sha256_file(output_path),
        "config": overlay["config"],
    }
    output_path.with_suffix(".manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


def load_longtail_overlay(path: Path) -> dict[str, object]:
    with path.open("rb") as source:
        value = pickle.load(source)
    if not isinstance(value, dict) or value.get("schema") != OVERLAY_SCHEMA:
        raise ValueError(f"{path}: invalid R5 long-tail overlay")
    return value
