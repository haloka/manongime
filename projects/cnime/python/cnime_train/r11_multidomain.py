"""R11 multi-domain shortlist features, hard negatives, and INT8 export."""

from __future__ import annotations

import struct
from collections import OrderedDict
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path

import numpy as np

from .compact_phrase_index import CompactCandidate, CompactPhraseIndex

LEGACY_FEATURE_COUNT = 4096
FEATURE_COUNT = 8192
FEATURE_SCHEMA = 1
NOVEL_FEATURE_COUNT = 65535
NOVEL_FEATURE_SCHEMA = 2
NOVEL_FEATURE_SPLIT = FEATURE_COUNT
MODEL_MAGIC = b"CNIMEQS1"
MODEL_VERSION = 1
PAD_FEATURE = np.iinfo(np.uint16).max

SOURCE_SECTIONS = (
    (14, "direct_multi2", "direct"),
    (16, "context2_multi2", "context2"),
    (22, "direct_multi2_assoc", "direct"),
    (24, "context2_multi2_assoc", "context2"),
    (30, "domain_direct_multi2_assoc", "domain_direct"),
    (32, "domain_context2_multi2_assoc", "domain_context2"),
)


def fnv1a(value: str) -> int:
    result = 0xCBF29CE484222325
    for byte in value.encode("utf-8"):
        result ^= byte
        result = (result * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return result


def feature_index(value: str, feature_count: int = FEATURE_COUNT) -> int:
    return fnv1a(value) % feature_count


def rank_bucket(rank: int) -> int:
    return min(256, 1 << max(0, rank - 1).bit_length())


def is_extension(source: str) -> bool:
    return source.endswith("_assoc") or source.endswith("_tail")


def candidate_features(
    *,
    domain: str,
    context: Sequence[str],
    term: str,
    sources: Mapping[str, int],
    feature_schema: int = FEATURE_SCHEMA,
) -> list[int]:
    legacy_values = [
        f"domain:{domain}",
        "span:2",
        f"term_chars:{min(16, len(term))}",
        f"term:{term}",
    ]
    if context:
        last = context[-1]
        legacy_values.extend((f"ctx1:{last}", f"ctx1_term:{last}\0{term}"))
    if len(context) >= 2:
        previous, last = context[-2:]
        legacy_values.extend(
            (
                f"ctx2:{previous}\0{last}",
                f"ctx2_term:{previous}\0{last}\0{term}",
            )
        )
    extension = False
    cross_values = []
    for source in sorted(sources):
        extension |= is_extension(source)
        bucket = rank_bucket(sources[source])
        legacy_values.append(f"source:{source}")
        legacy_values.append(f"source_rank:{source}:{bucket}")
        if feature_schema >= 1:
            cross_values.append(f"domain_source:{domain}:{source}")
            cross_values.append(
                f"domain_source_rank:{domain}:{source}:{bucket}"
            )
    source_count = min(4, len(sources))
    legacy_values.append(f"source_count:{source_count}")
    legacy_values.append(f"extension:{int(extension)}")
    if feature_schema >= 1:
        cross_values.append(f"domain_term:{domain}\0{term}")
        cross_values.append(f"domain_extension:{domain}:{int(extension)}")
        cross_values.append(f"domain_source_count:{domain}:{source_count}")
    result = [
        feature_index(value, LEGACY_FEATURE_COUNT)
        for value in legacy_values
    ]
    if feature_schema >= 1:
        result.extend(
            LEGACY_FEATURE_COUNT
            + feature_index(value, FEATURE_COUNT - LEGACY_FEATURE_COUNT)
            for value in cross_values
        )
    if feature_schema >= NOVEL_FEATURE_SCHEMA:
        first_character = term[0]
        last_character = term[-1]
        novel_values = [
            f"novel_term:{term}",
            f"novel_term_first:{first_character}",
            f"novel_term_last:{last_character}",
            f"novel_term_chars:{min(16, len(term))}",
        ]
        for source in sorted(sources):
            bucket = rank_bucket(sources[source])
            novel_values.append(
                f"novel_source_term:{source}\0{bucket}\0{term}"
            )
        if context:
            last = context[-1]
            novel_values.extend(
                (
                    f"novel_ctx1_term:{last}\0{term}",
                    f"novel_ctx1_first:{last}\0{first_character}",
                    f"novel_ctx1_last:{last}\0{last_character}",
                )
            )
            for source in sorted(sources):
                novel_values.append(
                    "novel_ctx1_source_rank:"
                    f"{last}\0{source}\0{rank_bucket(sources[source])}"
                )
        if len(context) >= 2:
            previous, last = context[-2:]
            novel_values.extend(
                (
                    f"novel_ctx2_term:{previous}\0{last}\0{term}",
                    "novel_ctx2_first:"
                    f"{previous}\0{last}\0{first_character}",
                    "novel_ctx2_last:"
                    f"{previous}\0{last}\0{last_character}",
                )
            )
            for source in sorted(sources):
                novel_values.append(
                    "novel_ctx2_source_rank:"
                    f"{previous}\0{last}\0{source}\0"
                    f"{rank_bucket(sources[source])}"
                )
        result.extend(
            NOVEL_FEATURE_SPLIT
            + feature_index(value, NOVEL_FEATURE_COUNT - NOVEL_FEATURE_SPLIT)
            for value in novel_values
        )
    return result


def query_key(kind: str, domain: str, context: Sequence[str]) -> tuple[str, ...]:
    if kind == "direct":
        return (context[-1],)
    if kind == "context2":
        return tuple(context[-2:])
    if kind == "domain_direct":
        return (domain, context[-1])
    if kind == "domain_context2":
        return (domain, *context[-2:])
    raise ValueError(f"unsupported R11 query kind: {kind}")


def add_candidates(
    target: dict[str, dict[str, int]],
    source: str,
    values: Iterable[CompactCandidate],
) -> None:
    for value in values:
        if value.span == 2:
            target.setdefault(value.term, {})[source] = value.rank


def candidate_pool(
    index: CompactPhraseIndex,
    *,
    domain: str,
    context: Sequence[str],
    query_cache: OrderedDict[
        tuple[int, tuple[str, ...]], tuple[CompactCandidate, ...]
    ]
    | None = None,
    query_cache_limit: int = 4096,
) -> dict[str, dict[str, int]]:
    if not context:
        return {}
    result: dict[str, dict[str, int]] = {}
    for section, source, kind in SOURCE_SECTIONS:
        if section not in index.sections:
            continue
        if kind.endswith("context2") and len(context) < 2:
            continue
        key = query_key(kind, domain, context)
        cache_key = (section, key)
        if query_cache is not None and cache_key in query_cache:
            values: Sequence[CompactCandidate] = query_cache[cache_key]
            query_cache.move_to_end(cache_key)
        else:
            values = tuple(index.query(section, key))
            if query_cache is not None:
                query_cache[cache_key] = values
                query_cache.move_to_end(cache_key)
                while len(query_cache) > query_cache_limit:
                    query_cache.popitem(last=False)
        add_candidates(result, source, values)
    return result


def cross_domain_terms(
    index: CompactPhraseIndex,
    *,
    domains: Sequence[str],
    current_domain: str,
    context: Sequence[str],
) -> set[str]:
    result: set[str] = set()
    if not context:
        return result
    for domain in domains:
        if domain == current_domain:
            continue
        for section, _, kind in SOURCE_SECTIONS[-2:]:
            if section not in index.sections:
                continue
            if kind.endswith("context2") and len(context) < 2:
                continue
            result.update(
                value.term
                for value in index.query(
                    section, query_key(kind, domain, context)
                )
                if value.span == 2
            )
    return result


@dataclass(frozen=True)
class TrainingCase:
    positive: tuple[int, ...]
    negatives: tuple[tuple[int, ...], ...]
    positive_base: float
    negative_bases: tuple[float, ...]
    cross_domain_negatives: int


def proxy_heuristic(sources: Mapping[str, int]) -> float:
    if not sources:
        return 0.0
    strongest = max(1.0 / (4.0 + rank) for rank in sources.values())
    return strongest + 0.025 * max(0, len(sources) - 1)


def residual_features(domain: str, features: Sequence[int]) -> tuple[int, ...]:
    if domain == "bank-query":
        return tuple(features)
    return tuple(value for value in features if value >= LEGACY_FEATURE_COUNT)


def build_training_case(
    index: CompactPhraseIndex,
    *,
    domains: Sequence[str],
    domain: str,
    context: Sequence[str],
    gold: str,
    maximum_negatives: int = 128,
    maximum_cross_domain: int = 32,
) -> TrainingCase | None:
    pool = candidate_pool(index, domain=domain, context=context)
    positive_sources = pool.get(gold)
    if positive_sources is None:
        return None
    cross = cross_domain_terms(
        index,
        domains=domains,
        current_domain=domain,
        context=context,
    )
    ordered = sorted(
        (
            (min(sources.values()), -len(sources), term, sources)
            for term, sources in pool.items()
            if term != gold
        ),
        key=lambda value: (value[0], value[1], value[2]),
    )
    selected: list[tuple[str, Mapping[str, int]]] = []
    seen: set[str] = set()

    def add(term: str, sources: Mapping[str, int]) -> None:
        if term not in seen and len(selected) < maximum_negatives:
            selected.append((term, sources))
            seen.add(term)

    for _, _, term, sources in ordered:
        if term in cross and sum(value[0] in cross for value in selected) < maximum_cross_domain:
            add(term, sources)
    for _, _, term, sources in ordered[: maximum_negatives // 2]:
        add(term, sources)
    prefix = gold[:1]
    for _, _, term, sources in ordered:
        if term.startswith(prefix):
            add(term, sources)
    remaining = maximum_negatives - len(selected)
    if remaining > 0 and ordered:
        step = max(1, len(ordered) // remaining)
        for index_in_pool in range(0, len(ordered), step):
            _, _, term, sources = ordered[index_in_pool]
            add(term, sources)
    for _, _, term, sources in ordered:
        add(term, sources)
    if not selected:
        return None
    return TrainingCase(
        positive=residual_features(
            domain,
            candidate_features(
                domain=domain,
                context=context,
                term=gold,
                sources=positive_sources,
            ),
        ),
        negatives=tuple(
            residual_features(
                domain,
                candidate_features(
                    domain=domain,
                    context=context,
                    term=term,
                    sources=sources,
                )
            )
            for term, sources in selected
        ),
        positive_base=(
            0.0
            if domain == "bank-query"
            else proxy_heuristic(positive_sources)
        ),
        negative_bases=tuple(
            0.0 if domain == "bank-query" else proxy_heuristic(sources)
            for _, sources in selected
        ),
        cross_domain_negatives=sum(term in cross for term, _ in selected),
    )


def stable_position(domain: str, sentence_index: int, tokens: Sequence[str]) -> int | None:
    if len(tokens) < 3:
        return None
    width = len(tokens) - 2
    return 1 + fnv1a(f"{domain}\0{sentence_index}\0{' '.join(tokens)}") % width


def load_int8_model(path: Path) -> tuple[np.ndarray, dict[str, float | int]]:
    payload = path.read_bytes()
    header = struct.Struct("<8sIIfffI")
    if len(payload) < header.size:
        raise ValueError("truncated INT8 shortlist model")
    magic, version, count, weight_scale, feature_scale, bias, schema = header.unpack_from(
        payload
    )
    if magic != MODEL_MAGIC or version != MODEL_VERSION:
        raise ValueError("unsupported INT8 shortlist model")
    offset = header.size
    novel_weight_scale = None
    if schema >= NOVEL_FEATURE_SCHEMA:
        if len(payload) < offset + 4:
            raise ValueError("truncated schema-2 INT8 shortlist model")
        novel_weight_scale = struct.unpack_from("<f", payload, offset)[0]
        offset += 4
        if not np.isfinite(novel_weight_scale) or novel_weight_scale <= 0.0:
            raise ValueError("invalid schema-2 novel residual scale")
    raw = np.frombuffer(payload, dtype=np.int8, offset=offset)
    if len(raw) != count:
        raise ValueError("INT8 shortlist model feature count mismatch")
    weights = raw.astype(np.float32)
    weights[: min(len(weights), LEGACY_FEATURE_COUNT)] *= float(weight_scale)
    cross_weight_scale = (
        float(bias) if schema >= 1 else float(weight_scale)
    )
    if schema >= 1:
        cross_end = min(len(weights), NOVEL_FEATURE_SPLIT)
        weights[LEGACY_FEATURE_COUNT:cross_end] *= cross_weight_scale
    if schema >= NOVEL_FEATURE_SCHEMA:
        if len(weights) != NOVEL_FEATURE_COUNT:
            raise ValueError("schema-2 INT8 shortlist feature count mismatch")
        weights[NOVEL_FEATURE_SPLIT:] *= float(novel_weight_scale)
    return weights, {
        "feature_count": int(count),
        "weight_scale": float(weight_scale),
        "feature_scale": float(feature_scale),
        "bias": 0.0 if schema >= 1 else float(bias),
        "cross_weight_scale": cross_weight_scale,
        "novel_weight_scale": (
            float(novel_weight_scale)
            if novel_weight_scale is not None
            else 0.0
        ),
        "feature_schema": int(schema),
    }


def save_int8_model(
    path: Path,
    weights: np.ndarray,
    *,
    feature_schema: int = FEATURE_SCHEMA,
) -> dict[str, float | int]:
    if feature_schema >= NOVEL_FEATURE_SCHEMA and len(weights) != NOVEL_FEATURE_COUNT:
        raise ValueError("schema-2 INT8 shortlist requires 65535 weights")
    legacy_maximum = float(np.abs(weights[:LEGACY_FEATURE_COUNT]).max())
    cross_end = min(len(weights), NOVEL_FEATURE_SPLIT)
    cross_maximum = float(
        np.abs(weights[LEGACY_FEATURE_COUNT:cross_end]).max()
    )
    novel_maximum = (
        float(np.abs(weights[NOVEL_FEATURE_SPLIT:]).max())
        if feature_schema >= NOVEL_FEATURE_SCHEMA
        else 0.0
    )
    legacy_scale = legacy_maximum / 127.0 if legacy_maximum else 1.0
    cross_scale = cross_maximum / 127.0 if cross_maximum else 1.0
    novel_scale = novel_maximum / 127.0 if novel_maximum else 1.0
    quantized = np.empty(len(weights), dtype=np.int8)
    quantized[:LEGACY_FEATURE_COUNT] = np.clip(
        np.rint(weights[:LEGACY_FEATURE_COUNT] / legacy_scale),
        -127,
        127,
    ).astype(np.int8)
    quantized[LEGACY_FEATURE_COUNT:cross_end] = np.clip(
        np.rint(weights[LEGACY_FEATURE_COUNT:cross_end] / cross_scale),
        -127,
        127,
    ).astype(np.int8)
    if feature_schema >= NOVEL_FEATURE_SCHEMA:
        quantized[NOVEL_FEATURE_SPLIT:] = np.clip(
            np.rint(weights[NOVEL_FEATURE_SPLIT:] / novel_scale),
            -127,
            127,
        ).astype(np.int8)
    header = struct.pack(
        "<8sIIfffI",
        MODEL_MAGIC,
        MODEL_VERSION,
        len(quantized),
        legacy_scale,
        1.0 / 127.0,
        cross_scale if feature_schema >= 1 else 0.0,
        feature_schema,
    )
    extension = (
        struct.pack("<f", novel_scale)
        if feature_schema >= NOVEL_FEATURE_SCHEMA
        else b""
    )
    path.write_bytes(header + extension + quantized.tobytes())
    return {
        "feature_count": len(quantized),
        "feature_schema": feature_schema,
        "weight_scale": legacy_scale,
        "cross_weight_scale": cross_scale,
        "novel_weight_scale": novel_scale,
        "feature_scale": 1.0 / 127.0,
        "maximum_abs_legacy_weight": legacy_maximum,
        "maximum_abs_cross_weight": cross_maximum,
        "maximum_abs_novel_weight": novel_maximum,
        "nonzero_weights": int(np.count_nonzero(quantized)),
    }
