"""Independent-source conditional-lift associations for Q1.5 R6."""

from __future__ import annotations

import csv
import hashlib
import json
import math
import pickle
import re
from collections.abc import Iterator, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path

import jieba

from .phrase_retrieval import load_phrase_index, sha256_file


LOCK_SCHEMA = "cnime-nextword-r6-association-source-lock-v1"
OVERLAY_SCHEMA = "cnime-nextword-r6-association-overlay-v1"
CJK_RE = re.compile(r"^[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff]+$")


@dataclass
class CandidateStat:
    mass: float = 0.0
    support: int = 0
    sources: set[str] = field(default_factory=set)


class AssociationAccumulator:
    def __init__(self) -> None:
        self.buckets: dict[
            tuple[str, object, int], dict[str, CandidateStat]
        ] = {}
        self.key_mass: dict[tuple[str, object, int], float] = {}
        self.global_mass: dict[tuple[str, int], float] = {}
        self.total_mass = {2: 0.0, 3: 0.0}
        self.sequences = 0
        self.observations = 0

    def add_sequence(
        self, tokens: Sequence[str], mass: float, source: str
    ) -> None:
        if (
            not 3 <= len(tokens) <= 8
            or not math.isfinite(mass)
            or mass <= 0.0
            or not source
        ):
            raise ValueError("invalid conditional association sequence")
        if any(not CJK_RE.fullmatch(token) for token in tokens):
            raise ValueError("association sequences must contain CJK tokens")
        self.sequences += 1
        for position in range(1, len(tokens)):
            for span in (2, 3):
                if position + span > len(tokens):
                    continue
                term = "".join(tokens[position : position + span])
                self._add("direct", tokens[position - 1], span, term, mass, source)
                if position >= 2:
                    self._add(
                        "context2",
                        tuple(tokens[position - 2 : position]),
                        span,
                        term,
                        mass,
                        source,
                    )

    def _add(
        self,
        kind: str,
        key: object,
        span: int,
        term: str,
        mass: float,
        source: str,
    ) -> None:
        bucket_key = (kind, key, span)
        stat = self.buckets.setdefault(bucket_key, {}).setdefault(
            term, CandidateStat()
        )
        stat.mass += mass
        stat.support += 1
        stat.sources.add(source)
        self.key_mass[bucket_key] = self.key_mass.get(bucket_key, 0.0) + mass
        global_key = (term, span)
        self.global_mass[global_key] = (
            self.global_mass.get(global_key, 0.0) + mass
        )
        self.total_mass[span] += mass
        self.observations += 1

    def finish(
        self,
        *,
        base_direct: Mapping[object, Sequence[tuple[str, int, int]]],
        base_context2: Mapping[object, Sequence[tuple[str, int, int]]],
        direct_capacity: int,
        context_capacity: int,
        prior_strength: float,
        minimum_lift: float,
    ) -> tuple[dict[str, object], dict[str, int]]:
        if min(direct_capacity, context_capacity) <= 0:
            raise ValueError("association capacities must be positive")
        if prior_strength <= 0.0 or minimum_lift < 0.0:
            raise ValueError("association lift bounds are invalid")
        direct: dict[str, list[tuple[str, int, int]]] = {}
        context2: dict[tuple[str, ...], list[tuple[str, int, int]]] = {}
        rejected = {
            "already-in-base": 0,
            "nonpositive-lift": 0,
            "capacity": 0,
        }
        for (kind, key, span), values in self.buckets.items():
            existing_values = (
                base_direct.get(key, ())
                if kind == "direct"
                else base_context2.get(key, ())
            )
            existing = {
                str(term)
                for term, _, existing_span in existing_values
                if int(existing_span) == span
            }
            key_total = self.key_mass[(kind, key, span)]
            scored = []
            for term, stat in values.items():
                if term in existing:
                    rejected["already-in-base"] += 1
                    continue
                global_probability = self.global_mass[(term, span)] / max(
                    self.total_mass[span], 1e-12
                )
                posterior = (
                    stat.mass + prior_strength * global_probability
                ) / (key_total + prior_strength)
                lift = math.log(
                    max(posterior, 1e-12) / max(global_probability, 1e-12)
                )
                if lift < minimum_lift:
                    rejected["nonpositive-lift"] += 1
                    continue
                reliability = stat.mass / (stat.mass + 2.0)
                diversity = 1.0 + 0.12 * (len(stat.sources) - 1)
                score = (
                    lift * reliability * diversity
                    + 0.05 * math.log1p(stat.mass)
                )
                scored.append(
                    (
                        term,
                        max(1, min(2_000_000_000, round(score * 1_000_000))),
                        span,
                        stat.support,
                        len(stat.sources),
                        stat.mass,
                    )
                )
            scored.sort(
                key=lambda row: (-row[1], -row[4], -row[3], -row[5], row[0])
            )
            capacity = direct_capacity if kind == "direct" else context_capacity
            rejected["capacity"] += max(0, len(scored) - capacity)
            packed = [(term, score, candidate_span) for term, score, candidate_span, *_ in scored[:capacity]]
            if not packed:
                continue
            if kind == "direct":
                direct[str(key)] = (
                    direct.get(str(key), []) + packed
                )
            else:
                assert isinstance(key, tuple)
                context2[tuple(str(value) for value in key)] = (
                    context2.get(tuple(str(value) for value in key), []) + packed
                )
        for values in [*direct.values(), *context2.values()]:
            values.sort(key=lambda row: (-row[1], row[2], row[0]))
        overlay = {
            "schema": OVERLAY_SCHEMA,
            "association_direct": direct,
            "association_context": {2: context2},
            "config": {
                "direct_capacity_per_span": direct_capacity,
                "context2_capacity_per_span": context_capacity,
                "prior_strength": prior_strength,
                "minimum_lift": minimum_lift,
            },
        }
        return overlay, rejected


def _tokenize_term(term: str) -> tuple[str, ...] | None:
    if not 4 <= len(term) <= 32 or not CJK_RE.fullmatch(term):
        return None
    tokens = tuple(
        token.strip()
        for token in jieba.cut(term, HMM=False)
        if token.strip()
    )
    if not 3 <= len(tokens) <= 8 or any(
        not CJK_RE.fullmatch(token) for token in tokens
    ):
        return None
    return tokens


def iter_rime_terms(
    path: Path, source_name: str, source_weight: float
) -> Iterator[tuple[tuple[str, ...], float, str]]:
    started = False
    with path.open(encoding="utf-8-sig") as source:
        for raw in source:
            line = raw.rstrip("\r\n")
            if not started:
                started = line == "..."
                continue
            if not line or line.startswith("#"):
                continue
            fields = line.split("\t")
            if len(fields) < 2:
                continue
            tokens = _tokenize_term(fields[0].strip())
            if tokens is None:
                continue
            try:
                raw_weight = float(fields[-1])
            except ValueError:
                raw_weight = 1.0
            mass = source_weight * (
                1.0 + min(20.0, math.log1p(max(0.0, raw_weight))) / 8.0
            )
            yield tokens, mass, source_name


def iter_sogou_terms(
    path: Path, source_weight: float
) -> Iterator[tuple[tuple[str, ...], float, str]]:
    with path.open(encoding="utf-8-sig", newline="") as source:
        reader = csv.DictReader(source, delimiter="\t")
        for row in reader:
            tokens = _tokenize_term(str(row["term"]).strip())
            if tokens is None:
                continue
            raw_score = max(0.0, float(row.get("score", 0.0)))
            source_count = max(1, len(str(row.get("source_ids", "")).split(",")))
            mass = source_weight * (
                1.0 + min(20.0, math.log1p(raw_score)) / 8.0
            ) * (1.0 + 0.08 * (source_count - 1))
            yield tokens, mass, "sogou"


def _lookup(mapping: Mapping[object, object], key: int) -> object:
    if key in mapping:
        return mapping[key]
    return mapping.get(str(key), {})


def build_association_overlay(
    lock_path: Path,
    lmdg_root: Path,
    sogou_candidates: Path,
    base_index_path: Path,
    output_path: Path,
    *,
    direct_capacity: int = 16,
    context_capacity: int = 4,
    prior_strength: float = 8.0,
    minimum_lift: float = 0.15,
) -> dict[str, object]:
    lock = json.loads(lock_path.read_text(encoding="utf-8"))
    if lock.get("schema") != LOCK_SCHEMA:
        raise ValueError("unsupported R6 association source lock")
    if lock.get("release_asset_allowed") is not False:
        raise ValueError("R6 external association assets must stay non-release")
    accumulator = AssociationAccumulator()
    source_rows = []
    rime = lock["rime_lmdg"]
    assert isinstance(rime, Mapping)
    for dictionary in rime["dictionaries"]:
        assert isinstance(dictionary, Mapping)
        relative = str(dictionary["path"]).replace("/", "\\")
        path = lmdg_root / relative
        if (
            path.stat().st_size != int(dictionary["bytes"])
            or sha256_file(path) != str(dictionary["sha256"])
        ):
            raise ValueError(f"RIME-LMDG dictionary integrity mismatch: {path}")
        accepted = 0
        source_name = Path(relative).stem.split(".")[0]
        for tokens, mass, source in iter_rime_terms(
            path, source_name, float(dictionary["source_weight"])
        ):
            accumulator.add_sequence(tokens, mass, source)
            accepted += 1
        source_rows.append(
            {
                "source": source_name,
                "path": str(path.resolve()),
                "sha256": sha256_file(path),
                "accepted_sequences": accepted,
            }
        )
    sogou = lock["sogou"]
    assert isinstance(sogou, Mapping)
    if sha256_file(sogou_candidates) != str(
        sogou["candidate_inventory_sha256"]
    ):
        raise ValueError("Sogou candidate inventory integrity mismatch")
    accepted = 0
    for tokens, mass, source in iter_sogou_terms(
        sogou_candidates, float(sogou["source_weight"])
    ):
        accumulator.add_sequence(tokens, mass, source)
        accepted += 1
    source_rows.append(
        {
            "source": "sogou",
            "path": str(sogou_candidates.resolve()),
            "sha256": sha256_file(sogou_candidates),
            "accepted_sequences": accepted,
        }
    )
    base = load_phrase_index(base_index_path)
    direct = base.get("multi_direct", {})
    contexts = base.get("multi_context", {})
    assert isinstance(direct, Mapping)
    assert isinstance(contexts, Mapping)
    context2 = _lookup(contexts, 2)
    assert isinstance(context2, Mapping)
    overlay, rejected = accumulator.finish(
        base_direct=direct,
        base_context2=context2,
        direct_capacity=direct_capacity,
        context_capacity=context_capacity,
        prior_strength=prior_strength,
        minimum_lift=minimum_lift,
    )
    del base
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with output_path.open("wb") as sink:
        pickle.dump(overlay, sink, protocol=5)
    direct_output = overlay["association_direct"]
    context_output = overlay["association_context"][2]  # type: ignore[index]
    report = {
        "schema": f"{OVERLAY_SCHEMA}-manifest",
        "milestone": "M0.8/Q1.5-R6-02",
        "inventory_sources": "external-independent-from-CLUE",
        "release_asset_allowed": False,
        "validation_used_for_inventory": False,
        "test_read": False,
        "r5_frozen_read": False,
        "r6_frozen_read": False,
        "source_lock_sha256": sha256_file(lock_path),
        "base_index_sha256": sha256_file(base_index_path),
        "sequences": accumulator.sequences,
        "observations": accumulator.observations,
        "source_evidence": source_rows,
        "output_keys": {
            "direct": len(direct_output),
            "context2": len(context_output),
        },
        "entries": {
            "direct": sum(len(values) for values in direct_output.values()),
            "context2": sum(len(values) for values in context_output.values()),
        },
        "rejected": rejected,
        "config": overlay["config"],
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


def load_association_overlay(path: Path) -> dict[str, object]:
    with path.open("rb") as source:
        value = pickle.load(source)
    if not isinstance(value, dict) or value.get("schema") != OVERLAY_SCHEMA:
        raise ValueError(f"{path}: invalid R6 association overlay")
    return value
