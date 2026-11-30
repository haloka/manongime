"""Candidate-independent next-word labels and bounded phrase retrieval.

The module deliberately keeps the experiment offline.  It builds phrase tables
from the train split only, labels validation/test positions without consulting a
candidate pool, and exposes a small FTRL ranker for source fusion.
"""

from __future__ import annotations

import csv
import hashlib
import json
import math
import pickle
from collections import Counter
from dataclasses import dataclass, field
from itertools import groupby
from pathlib import Path
from typing import Iterator, Mapping, Sequence

import numpy as np


SPECIAL_TOKENS = {"<pad>", "<unk>", "<bos>", "<eos>", "<s>", "</s>"}
SOURCE_WEIGHTS = {
    "word4": 1.00,
    "word3": 0.96,
    "word2": 0.91,
    "word1": 0.78,
    "char16": 0.74,
    "char12": 0.72,
    "char8": 0.68,
    "char6": 0.65,
    "char4": 0.60,
    "char3": 0.56,
    "char2": 0.50,
    "char1": 0.42,
    "domain": 0.34,
    "global": 0.16,
    "ngram": 0.88,
    "ngram_multi": 0.86,
    "teacher": 0.82,
    "subword": 0.70,
    "chain2": 0.92,
    "chain3": 0.86,
    "bridge2": 1.00,
    "bridge3": 0.96,
    "direct_multi2": 1.02,
    "direct_multi3": 0.98,
    "context2_multi2": 1.08,
    "context2_multi3": 1.04,
    "context3_multi2": 1.12,
    "context3_multi3": 1.08,
    "context4_multi2": 1.16,
    "context4_multi3": 1.12,
    "direct_multi2_tail": 0.84,
    "direct_multi3_tail": 0.80,
    "context2_multi2_tail": 0.88,
    "context2_multi3_tail": 0.84,
    "direct_multi2_assoc": 0.92,
    "direct_multi3_assoc": 0.88,
    "context2_multi2_assoc": 0.96,
    "context2_multi3_assoc": 0.92,
    "context3_multi2_assoc": 1.00,
    "context3_multi3_assoc": 0.96,
    "context4_multi2_assoc": 1.04,
    "context4_multi3_assoc": 1.00,
    "hybrid": 0.90,
}


def source_family(source: str) -> str:
    return source.split("@", 1)[0]


def source_weight(source: str) -> float:
    return SOURCE_WEIGHTS.get(source_family(source), 0.5)


def stable_hash(value: str) -> int:
    """Return the FNV-1a hash used by cnime-ngram sampling."""

    result = 0xCBF29CE484222325
    for byte in value.encode("utf-8"):
        result ^= byte
        result = (result * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return result


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def load_stage_manifest(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if value.get("schema") != "cnime-local-ceiling-ngram-stage-v1":
        raise ValueError(f"{path}: unsupported stage manifest")
    return value


def domain_ranges(
    manifest: Mapping[str, object], split: str
) -> list[tuple[int, str]]:
    split_value = manifest["splits"][split]  # type: ignore[index]
    sources = split_value["sources"]  # type: ignore[index]
    total = 0
    result = []
    for source in sources:
        total += int(source["lines"])
        result.append((total, str(source["domain"])))
    return result


def domain_for_sentence(sentence_index: int, ranges: Sequence[tuple[int, str]]) -> str:
    for upper, domain in ranges:
        if sentence_index < upper:
            return domain
    raise ValueError(f"sentence index {sentence_index} is outside the staged split")


def iter_token_sentences(path: Path) -> Iterator[list[str]]:
    with path.open(encoding="utf-8") as source:
        for raw in source:
            tokens = raw.strip().split()
            if tokens:
                yield tokens


def valid_gold(tokens: Sequence[str], position: int, span: int) -> str | None:
    end = position + span
    if end > len(tokens):
        return None
    values = tokens[position:end]
    if any(token in SPECIAL_TOKENS for token in values):
        return None
    return "".join(values)


def context_key(tokens: Sequence[str], position: int, order: int) -> tuple[str, ...]:
    return tuple(tokens[max(0, position - order) : position])


def char_context(tokens: Sequence[str], position: int, width: int) -> str:
    return "".join(tokens[max(0, position - 4) : position])[-width:]


def case_id(split: str, sentence_index: int, position: int) -> str:
    return f"NW-{split}-{sentence_index:08x}-{position:04x}"


def sampled_gold_cases(
    token_path: Path,
    split: str,
    ranges: Sequence[tuple[int, str]],
    sample_modulus: int,
    maximum_cases: int,
) -> list[dict[str, object]]:
    if sample_modulus <= 0 or maximum_cases <= 0:
        raise ValueError("sample_modulus and maximum_cases must be positive")
    result: list[dict[str, object]] = []
    for sentence_index, tokens in enumerate(iter_token_sentences(token_path)):
        domain = domain_for_sentence(sentence_index, ranges)
        for position in range(len(tokens)):
            gold1 = valid_gold(tokens, position, 1)
            if gold1 is None:
                continue
            # SentenceReader injects BOS at binary position zero.  Text corpus
            # positions therefore map to the Rust evaluator with a +1 offset.
            encoded_position = position + 1
            identity = f"{split}\0{sentence_index}\0{encoded_position}"
            if stable_hash(identity) % sample_modulus:
                continue
            gold = {
                "one": gold1,
                "two": valid_gold(tokens, position, 2),
                "three": valid_gold(tokens, position, 3),
            }
            context_tokens = list(tokens[max(0, position - 4) : position])
            result.append(
                {
                    "schema": "cnime-nextword-case-v2",
                    "case_id": case_id(split, sentence_index, encoded_position),
                    "split": split,
                    "domain": domain,
                    "source_group": f"next-word-{domain}-{split}",
                    "sentence_index": sentence_index,
                    "position": encoded_position,
                    "context_tokens": context_tokens,
                    "context": " ".join(context_tokens),
                    "gold": gold,
                    "references": [
                        value for value in gold.values() if value is not None
                    ],
                    "reference_context_order": 4,
                }
            )
            if len(result) >= maximum_cases:
                return result
    return result


def attach_observed_references(
    cases: list[dict[str, object]],
    token_path: Path,
    maximum_references: int = 24,
) -> None:
    """Attach held-out observed alternatives without using candidate output."""

    wanted: dict[int, set[tuple[str, ...]]] = {order: set() for order in range(1, 5)}
    for case in cases:
        context = case["context_tokens"]
        assert isinstance(context, list)
        for order in range(1, min(4, len(context)) + 1):
            wanted[order].add(tuple(context[-order:]))

    observed: dict[tuple[int, tuple[str, ...]], Counter[str]] = {}
    for tokens in iter_token_sentences(token_path):
        for position in range(len(tokens)):
            if valid_gold(tokens, position, 1) is None:
                continue
            spans = [
                value
                for span in range(1, 4)
                if (value := valid_gold(tokens, position, span)) is not None
            ]
            for order in range(1, min(4, position) + 1):
                key = context_key(tokens, position, order)
                if key not in wanted[order]:
                    continue
                bucket = observed.setdefault((order, key), Counter())
                bucket.update(spans)

    for case in cases:
        context = case["context_tokens"]
        assert isinstance(context, list)
        chosen: Counter[str] | None = None
        chosen_order = 1
        for order in range(min(4, len(context)), 0, -1):
            bucket = observed.get((order, tuple(context[-order:])))
            if bucket and sum(bucket.values()) >= 2:
                chosen = bucket
                chosen_order = order
                break
        exact = [
            value
            for value in case["gold"].values()  # type: ignore[union-attr]
            if value is not None
        ]
        references = list(exact)
        if chosen:
            for term, _ in chosen.most_common(maximum_references):
                if term not in references:
                    references.append(term)
                if len(references) == maximum_references:
                    break
        case["references"] = references
        case["reference_context_order"] = chosen_order


def write_gold_cases(
    manifest_path: Path,
    output_directory: Path,
    moduli: Mapping[str, int],
    maximum_cases: Mapping[str, int],
) -> dict[str, object]:
    manifest = load_stage_manifest(manifest_path)
    output_directory.mkdir(parents=True, exist_ok=True)
    report: dict[str, object] = {
        "schema": "cnime-nextword-case-v2-manifest",
        "source_manifest": str(manifest_path.resolve()),
        "source_manifest_sha256": sha256_file(manifest_path),
        "heldout_used_for_training": False,
        "candidate_independent": True,
        "splits": {},
    }
    for split in ("train", "validation", "test"):
        split_value = manifest["splits"][split]  # type: ignore[index]
        token_path = Path(str(split_value["output"]))  # type: ignore[index]
        cases = sampled_gold_cases(
            token_path,
            split,
            domain_ranges(manifest, split),
            moduli[split],
            maximum_cases[split],
        )
        attach_observed_references(cases, token_path)
        output = output_directory / f"{split}.jsonl"
        with output.open("w", encoding="utf-8", newline="\n") as sink:
            for case in cases:
                sink.write(
                    json.dumps(case, ensure_ascii=False, separators=(",", ":"))
                    + "\n"
                )
        eligible = {
            name: sum(case["gold"][name] is not None for case in cases)  # type: ignore[index]
            for name in ("one", "two", "three")
        }
        report["splits"][split] = {  # type: ignore[index]
            "path": str(output.resolve()),
            "sha256": sha256_file(output),
            "sample_modulus": moduli[split],
            "cases": len(cases),
            "eligible": eligible,
            "domains": dict(Counter(str(case["domain"]) for case in cases)),
        }
    manifest_output = output_directory / "manifest.json"
    manifest_output.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    return report


class FrequentItems:
    """Bounded Misra-Gries candidate inventory."""

    def __init__(self, capacity: int) -> None:
        self.capacity = capacity
        self.counts: dict[object, int] = {}

    def add(self, value: object) -> None:
        if value in self.counts:
            self.counts[value] += 1
        else:
            self.counts[value] = 1
        if len(self.counts) > self.capacity * 2:
            self._compress()

    def _compress(self) -> None:
        reduced = {
            key: count - 1 for key, count in self.counts.items() if count > 1
        }
        self.counts = reduced

    def finish(self) -> set[object]:
        while len(self.counts) > self.capacity:
            self._compress()
        return set(self.counts)


class BoundedBucket:
    def __init__(self, capacity: int | Mapping[int, int]) -> None:
        if isinstance(capacity, int):
            if capacity <= 0:
                raise ValueError("bucket capacity must be positive")
            self.capacity = capacity
            self.span_capacities: dict[int, int] | None = None
        else:
            self.span_capacities = dict(capacity)
            if (
                not self.span_capacities
                or not set(self.span_capacities).issubset({1, 2, 3})
                or any(
                value <= 0 for value in self.span_capacities.values()
                )
            ):
                raise ValueError(
                    "span bucket capacities must define positive valid spans"
                )
            self.capacity = sum(self.span_capacities.values())
        self.counts: dict[tuple[str, int], int] = {}

    def add(self, term: str, span: int) -> None:
        key = (term, span)
        self.counts[key] = self.counts.get(key, 0) + 1
        if len(self.counts) > self.capacity * 2:
            self._trim()

    def _trim(self) -> None:
        if self.span_capacities is None:
            self.counts = dict(
                sorted(
                    self.counts.items(),
                    key=lambda item: (-item[1], item[0]),
                )[: self.capacity]
            )
            return
        selected: dict[tuple[str, int], int] = {}
        for span, capacity in self.span_capacities.items():
            selected.update(
                sorted(
                    (
                        (key, count)
                        for key, count in self.counts.items()
                        if key[1] == span
                    ),
                    key=lambda item: (-item[1], item[0]),
                )[:capacity]
            )
        self.counts = selected

    def finish(self) -> list[tuple[str, int, int]]:
        self._trim()
        return [
            (term, count, span)
            for (term, span), count in sorted(
                self.counts.items(), key=lambda item: (-item[1], item[0])
            )
        ]


def _add_bucket(
    table: dict[object, BoundedBucket],
    key: object,
    term: str,
    span: int,
    bucket_capacity: int | Mapping[int, int],
) -> None:
    bucket = table.get(key)
    if bucket is None:
        bucket = BoundedBucket(bucket_capacity)
        table[key] = bucket
    bucket.add(term, span)


def build_phrase_index(
    manifest_path: Path,
    output_path: Path,
    *,
    phrase_capacity: int = 500_000,
    phrase_capacities: Mapping[int, int] | None = None,
    context_capacities: Mapping[int, int] | None = None,
    char_capacity: int = 10_000,
    bucket_capacity: int = 12,
    bucket_capacities: Mapping[int, int] | None = None,
    chain_bucket_capacities: Mapping[int, int] | None = None,
    bridge_capacity: int = 600_000,
    bridge_bucket_capacities: Mapping[int, int] | None = None,
    maximum_sentences: int = 0,
) -> dict[str, object]:
    """Build a bounded train-only direct and chained phrase index."""

    if context_capacities is None:
        context_capacities = {2: 25_000, 3: 15_000, 4: 10_000}
    if phrase_capacities is None:
        phrase_capacities = {
            1: min(phrase_capacity, 200_000),
            2: min(phrase_capacity, 350_000),
            3: min(phrase_capacity, 300_000),
        }
    if chain_bucket_capacities is None:
        chain_bucket_capacities = {2: 24, 3: 16}
    if bridge_bucket_capacities is None:
        bridge_bucket_capacities = {2: 12, 3: 8}
    direct_bucket_capacity: int | Mapping[int, int] = (
        bucket_capacities if bucket_capacities is not None else bucket_capacity
    )
    if set(phrase_capacities) != {1, 2, 3}:
        raise ValueError("phrase capacities must define spans 1, 2, and 3")
    if set(chain_bucket_capacities) != {2, 3}:
        raise ValueError("chain bucket capacities must define spans 2 and 3")
    if set(bridge_bucket_capacities) != {2, 3}:
        raise ValueError("bridge bucket capacities must define spans 2 and 3")
    manifest = load_stage_manifest(manifest_path)
    train_value = manifest["splits"]["train"]  # type: ignore[index]
    train_path = Path(str(train_value["output"]))  # type: ignore[index]
    ranges = domain_ranges(manifest, "train")

    phrase_inventories = {
        span: FrequentItems(capacity)
        for span, capacity in phrase_capacities.items()
    }
    contexts = {
        order: FrequentItems(capacity)
        for order, capacity in context_capacities.items()
    }
    char_widths = (4, 8, 16)
    chars = {width: FrequentItems(char_capacity) for width in char_widths}
    bridges = FrequentItems(bridge_capacity) if bridge_capacity > 0 else None
    scanned_sentences = 0
    scanned_positions = 0
    for sentence_index, tokens in enumerate(iter_token_sentences(train_path)):
        if maximum_sentences and sentence_index >= maximum_sentences:
            break
        scanned_sentences += 1
        for position in range(len(tokens)):
            if valid_gold(tokens, position, 1) is None:
                continue
            scanned_positions += 1
            for span in range(1, 4):
                if (term := valid_gold(tokens, position, span)) is not None:
                    phrase_inventories[span].add(term)
            for order, counter in contexts.items():
                if position >= order:
                    counter.add(context_key(tokens, position, order))
            for width, counter in chars.items():
                key = char_context(tokens, position, width)
                if key:
                    counter.add(key)
            if bridges is not None and position >= 1:
                bridges.add((tokens[position - 1], tokens[position]))

    allowed_phrases = {
        span: inventory.finish()
        for span, inventory in phrase_inventories.items()
    }
    allowed_contexts = {
        order: counter.finish() for order, counter in contexts.items()
    }
    allowed_chars = {width: counter.finish() for width, counter in chars.items()}
    allowed_bridges = bridges.finish() if bridges is not None else set()

    word_tables: dict[int, dict[object, BoundedBucket]] = {
        order: {} for order in range(1, 5)
    }
    char_tables: dict[int, dict[object, BoundedBucket]] = {
        width: {} for width in char_widths
    }
    domain_tables: dict[str, BoundedBucket] = {}
    global_bucket = BoundedBucket(direct_bucket_capacity)
    chain_tables: dict[int, dict[str, BoundedBucket]] = {
        span: {} for span in (2, 3)
    }
    bridge_tables: dict[
        int, dict[tuple[str, str], BoundedBucket]
    ] = {span: {} for span in (2, 3)}
    for sentence_index, tokens in enumerate(iter_token_sentences(train_path)):
        if maximum_sentences and sentence_index >= maximum_sentences:
            break
        domain = domain_for_sentence(sentence_index, ranges)
        domain_bucket = domain_tables.setdefault(
            domain, BoundedBucket(direct_bucket_capacity)
        )
        for position in range(len(tokens)):
            if valid_gold(tokens, position, 1) is None:
                continue
            phrases = [
                (term, span)
                for span in range(1, 4)
                if (term := valid_gold(tokens, position, span)) is not None
                and term in allowed_phrases[span]
            ]
            if not phrases:
                continue
            word_keys: list[tuple[int, tuple[str, ...]]] = []
            if position >= 1:
                word_keys.append((1, context_key(tokens, position, 1)))
            for order in range(2, 5):
                if position >= order:
                    key = context_key(tokens, position, order)
                    if key in allowed_contexts[order]:
                        word_keys.append((order, key))
            char_keys = []
            for width in char_widths:
                key = char_context(tokens, position, width)
                if key in allowed_chars[width]:
                    char_keys.append((width, key))
            bridge_key = (
                (tokens[position - 1], tokens[position])
                if position >= 1
                else None
            )
            for term, span in phrases:
                for order, key in word_keys:
                    _add_bucket(
                        word_tables[order],
                        key,
                        term,
                        span,
                        direct_bucket_capacity,
                    )
                for width, key in char_keys:
                    _add_bucket(
                        char_tables[width],
                        key,
                        term,
                        span,
                        direct_bucket_capacity,
                    )
                domain_bucket.add(term, span)
                global_bucket.add(term, span)
                if span >= 2:
                    _add_bucket(
                        chain_tables[span],
                        tokens[position],
                        term,
                        span,
                        chain_bucket_capacities[span],
                    )
                    if bridge_capacity > 0 and bridge_key in allowed_bridges:
                        _add_bucket(
                            bridge_tables[span],
                            bridge_key,
                            term,
                            span,
                            bridge_bucket_capacities[span],
                        )

    packed = {
        "schema": "cnime-phrase-index-v2",
        "word": {
            order: {key: bucket.finish() for key, bucket in table.items()}
            for order, table in word_tables.items()
        },
        "char": {
            width: {key: bucket.finish() for key, bucket in table.items()}
            for width, table in char_tables.items()
        },
        "domain": {
            domain: bucket.finish() for domain, bucket in domain_tables.items()
        },
        "global": global_bucket.finish(),
        "chain": {
            span: {key: bucket.finish() for key, bucket in table.items()}
            for span, table in chain_tables.items()
        },
        "bridge": {
            span: {key: bucket.finish() for key, bucket in table.items()}
            for span, table in bridge_tables.items()
        },
        "config": {
            "phrase_capacity": phrase_capacity,
            "phrase_capacities": dict(phrase_capacities),
            "context_capacities": dict(context_capacities),
            "char_capacity": char_capacity,
            "char_widths": list(char_widths),
            "bucket_capacity": bucket_capacity,
            "bucket_capacities": (
                dict(bucket_capacities)
                if bucket_capacities is not None
                else None
            ),
            "chain_bucket_capacities": dict(chain_bucket_capacities),
            "bridge_capacity": bridge_capacity,
            "bridge_bucket_capacities": dict(bridge_bucket_capacities),
            "maximum_sentences": maximum_sentences,
        },
    }
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with output_path.open("wb") as sink:
        pickle.dump(packed, sink, protocol=5)
    table_counts = {
        f"word{order}": len(table) for order, table in packed["word"].items()
    }
    table_counts.update(
        {f"char{width}": len(table) for width, table in packed["char"].items()}
    )
    table_counts.update(
        {f"chain{span}": len(table) for span, table in packed["chain"].items()}
    )
    table_counts.update(
        {
            f"bridge{span}": len(table)
            for span, table in packed["bridge"].items()
        }
    )
    entries = sum(
        len(bucket)
        for table in packed["word"].values()
        for bucket in table.values()
    ) + sum(
        len(bucket)
        for table in packed["char"].values()
        for bucket in table.values()
    ) + sum(
        len(bucket)
        for table in packed["chain"].values()
        for bucket in table.values()
    ) + sum(
        len(bucket)
        for table in packed["bridge"].values()
        for bucket in table.values()
    )
    unique_phrases = set().union(*allowed_phrases.values())
    report = {
        "schema": "cnime-phrase-index-v2-manifest",
        "source_manifest": str(manifest_path.resolve()),
        "source_manifest_sha256": sha256_file(manifest_path),
        "train_only": True,
        "heldout_used_for_training": False,
        "scanned_sentences": scanned_sentences,
        "scanned_positions": scanned_positions,
        "phrase_inventory": len(unique_phrases),
        "phrase_inventory_by_span": {
            str(span): len(values) for span, values in allowed_phrases.items()
        },
        "table_counts": table_counts,
        "entries": entries,
        "bytes": output_path.stat().st_size,
        "sha256": sha256_file(output_path),
        "config": packed["config"],
    }
    output_path.with_suffix(".manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    return report


def build_phrase_bridge_index(
    manifest_path: Path,
    base_index_path: Path,
    output_path: Path,
    *,
    bridge_capacity: int = 150_000,
    bridge_bucket_capacities: Mapping[int, int] | None = None,
    bridge_seed_limit: int = 16,
    maximum_sentences: int = 0,
) -> dict[str, object]:
    """Attach a bounded (previous token, first token) phrase bridge table."""

    if bridge_capacity <= 0:
        raise ValueError("bridge capacity must be positive")
    if bridge_bucket_capacities is None:
        bridge_bucket_capacities = {2: 6, 3: 4}
    if set(bridge_bucket_capacities) != {2, 3}:
        raise ValueError("bridge bucket capacities must define spans 2 and 3")
    if bridge_seed_limit <= 0:
        raise ValueError("bridge seed limit must be positive")

    manifest = load_stage_manifest(manifest_path)
    train_value = manifest["splits"]["train"]  # type: ignore[index]
    train_path = Path(str(train_value["output"]))  # type: ignore[index]
    bridges = FrequentItems(bridge_capacity)
    scanned_sentences = 0
    scanned_positions = 0
    for sentence_index, tokens in enumerate(iter_token_sentences(train_path)):
        if maximum_sentences and sentence_index >= maximum_sentences:
            break
        scanned_sentences += 1
        scanned_positions += len(tokens)
        for position in range(1, len(tokens)):
            if valid_gold(tokens, position, 1) is not None:
                bridges.add((tokens[position - 1], tokens[position]))
    allowed_bridges = bridges.finish()

    bridge_tables: dict[
        int, dict[tuple[str, str], BoundedBucket]
    ] = {span: {} for span in (2, 3)}
    for sentence_index, tokens in enumerate(iter_token_sentences(train_path)):
        if maximum_sentences and sentence_index >= maximum_sentences:
            break
        for position in range(1, len(tokens)):
            bridge_key = (tokens[position - 1], tokens[position])
            if bridge_key not in allowed_bridges:
                continue
            for span in (2, 3):
                term = valid_gold(tokens, position, span)
                if term is not None:
                    _add_bucket(
                        bridge_tables[span],
                        bridge_key,
                        term,
                        span,
                        bridge_bucket_capacities[span],
                    )

    base = load_phrase_index(base_index_path)
    packed_bridge = {
        span: {key: bucket.finish() for key, bucket in table.items()}
        for span, table in bridge_tables.items()
    }
    base["schema"] = "cnime-phrase-index-v3"
    base["bridge"] = packed_bridge
    config = dict(base.get("config", {}))
    config.update(
        {
            "bridge_capacity": bridge_capacity,
            "bridge_bucket_capacities": dict(bridge_bucket_capacities),
            "bridge_seed_limit": bridge_seed_limit,
            "bridge_maximum_sentences": maximum_sentences,
        }
    )
    base["config"] = config
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with output_path.open("wb") as sink:
        pickle.dump(base, sink, protocol=5)

    table_counts = {
        f"bridge{span}": len(table)
        for span, table in packed_bridge.items()
    }
    entries = sum(
        len(bucket)
        for table in packed_bridge.values()
        for bucket in table.values()
    )
    report = {
        "schema": "cnime-phrase-bridge-index-v1-manifest",
        "source_manifest": str(manifest_path.resolve()),
        "source_manifest_sha256": sha256_file(manifest_path),
        "base_index": str(base_index_path.resolve()),
        "base_index_sha256": sha256_file(base_index_path),
        "train_only": True,
        "heldout_used_for_training": False,
        "scanned_sentences": scanned_sentences,
        "scanned_positions": scanned_positions,
        "allowed_bridge_keys": len(allowed_bridges),
        "table_counts": table_counts,
        "entries": entries,
        "bytes": output_path.stat().st_size,
        "sha256": sha256_file(output_path),
        "config": {
            "bridge_capacity": bridge_capacity,
            "bridge_bucket_capacities": dict(bridge_bucket_capacities),
            "bridge_seed_limit": bridge_seed_limit,
            "maximum_sentences": maximum_sentences,
        },
    }
    output_path.with_suffix(".manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


def build_multiword_direct_index(
    manifest_path: Path,
    base_index_path: Path,
    output_path: Path,
    *,
    bucket_capacities: Mapping[int, int] | None = None,
    maximum_sentences: int = 0,
) -> dict[str, object]:
    """Attach seed-free multi-word continuations keyed by the previous token."""

    if bucket_capacities is None:
        bucket_capacities = {2: 32, 3: 24}
    if set(bucket_capacities) != {2, 3} or any(
        value <= 0 for value in bucket_capacities.values()
    ):
        raise ValueError(
            "multi-direct bucket capacities must define positive spans 2 and 3"
        )
    manifest = load_stage_manifest(manifest_path)
    train_value = manifest["splits"]["train"]  # type: ignore[index]
    train_path = Path(str(train_value["output"]))  # type: ignore[index]
    tables: dict[str, BoundedBucket] = {}
    scanned_sentences = 0
    scanned_positions = 0
    for sentence_index, tokens in enumerate(iter_token_sentences(train_path)):
        if maximum_sentences and sentence_index >= maximum_sentences:
            break
        scanned_sentences += 1
        for position in range(1, len(tokens)):
            scanned_positions += 1
            previous = tokens[position - 1]
            for span in (2, 3):
                term = valid_gold(tokens, position, span)
                if term is not None:
                    _add_bucket(
                        tables,
                        previous,
                        term,
                        span,
                        bucket_capacities,
                    )
    packed_table = {
        key: [
            value
            for value in bucket.finish()
            if value[2] in {2, 3}
        ]
        for key, bucket in tables.items()
    }
    base = load_phrase_index(base_index_path)
    base["schema"] = "cnime-phrase-index-v4"
    base["multi_direct"] = packed_table
    config = dict(base.get("config", {}))
    config.update(
        {
            "multi_direct_bucket_capacities": dict(bucket_capacities),
            "multi_direct_maximum_sentences": maximum_sentences,
        }
    )
    base["config"] = config
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with output_path.open("wb") as sink:
        pickle.dump(base, sink, protocol=5)
    entries_by_span = {
        str(span): sum(
            candidate_span == span
            for bucket in packed_table.values()
            for _, _, candidate_span in bucket
        )
        for span in (2, 3)
    }
    report = {
        "schema": "cnime-multiword-direct-index-v1-manifest",
        "source_manifest": str(manifest_path.resolve()),
        "source_manifest_sha256": sha256_file(manifest_path),
        "base_index": str(base_index_path.resolve()),
        "base_index_sha256": sha256_file(base_index_path),
        "train_only": True,
        "heldout_used_for_training": False,
        "scanned_sentences": scanned_sentences,
        "scanned_positions": scanned_positions,
        "contexts": len(packed_table),
        "entries_by_span": entries_by_span,
        "entries": sum(entries_by_span.values()),
        "bytes": output_path.stat().st_size,
        "sha256": sha256_file(output_path),
        "config": {
            "bucket_capacities": dict(bucket_capacities),
            "maximum_sentences": maximum_sentences,
        },
    }
    output_path.with_suffix(".manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


def build_multiword_context_index(
    manifest_path: Path,
    base_index_path: Path,
    output_path: Path,
    *,
    context_capacities: Mapping[int, int] | None = None,
    bucket_capacities: Mapping[int, int] | None = None,
    maximum_sentences: int = 0,
) -> dict[str, object]:
    """Attach seed-free multi-word continuations keyed by longer contexts."""

    if context_capacities is None:
        context_capacities = {2: 500_000}
    if bucket_capacities is None:
        bucket_capacities = {2: 16, 3: 12}
    if (
        not context_capacities
        or not set(context_capacities).issubset({2, 3, 4})
        or any(value <= 0 for value in context_capacities.values())
    ):
        raise ValueError(
            "multi-context capacities must define positive orders from 2 to 4"
        )
    if set(bucket_capacities) != {2, 3} or any(
        value <= 0 for value in bucket_capacities.values()
    ):
        raise ValueError(
            "multi-context bucket capacities must define positive spans 2 and 3"
        )

    manifest = load_stage_manifest(manifest_path)
    train_value = manifest["splits"]["train"]  # type: ignore[index]
    train_path = Path(str(train_value["output"]))  # type: ignore[index]
    contexts = {
        order: FrequentItems(capacity)
        for order, capacity in context_capacities.items()
    }
    scanned_sentences = 0
    scanned_positions = 0
    for sentence_index, tokens in enumerate(iter_token_sentences(train_path)):
        if maximum_sentences and sentence_index >= maximum_sentences:
            break
        scanned_sentences += 1
        for position in range(1, len(tokens)):
            scanned_positions += 1
            for order, inventory in contexts.items():
                if position >= order:
                    inventory.add(context_key(tokens, position, order))

    allowed_contexts = {
        order: inventory.finish()
        for order, inventory in contexts.items()
    }
    tables: dict[int, dict[tuple[str, ...], BoundedBucket]] = {
        order: {} for order in context_capacities
    }
    for sentence_index, tokens in enumerate(iter_token_sentences(train_path)):
        if maximum_sentences and sentence_index >= maximum_sentences:
            break
        for position in range(1, len(tokens)):
            phrases = [
                (term, span)
                for span in (2, 3)
                if (term := valid_gold(tokens, position, span)) is not None
            ]
            if not phrases:
                continue
            for order, allowed in allowed_contexts.items():
                if position < order:
                    continue
                key = context_key(tokens, position, order)
                if key not in allowed:
                    continue
                for term, span in phrases:
                    _add_bucket(
                        tables[order],
                        key,
                        term,
                        span,
                        bucket_capacities,
                    )

    packed_tables = {
        order: {
            key: bucket.finish()
            for key, bucket in table.items()
        }
        for order, table in tables.items()
    }
    base = load_phrase_index(base_index_path)
    base["schema"] = "cnime-phrase-index-v5"
    base["multi_context"] = packed_tables
    config = dict(base.get("config", {}))
    config.update(
        {
            "multi_context_capacities": dict(context_capacities),
            "multi_context_bucket_capacities": dict(bucket_capacities),
            "multi_context_maximum_sentences": maximum_sentences,
        }
    )
    base["config"] = config
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with output_path.open("wb") as sink:
        pickle.dump(base, sink, protocol=5)
    entries_by_order_and_span = {
        str(order): {
            str(span): sum(
                candidate_span == span
                for bucket in table.values()
                for _, _, candidate_span in bucket
            )
            for span in (2, 3)
        }
        for order, table in packed_tables.items()
    }
    report = {
        "schema": "cnime-multiword-context-index-v1-manifest",
        "source_manifest": str(manifest_path.resolve()),
        "source_manifest_sha256": sha256_file(manifest_path),
        "base_index": str(base_index_path.resolve()),
        "base_index_sha256": sha256_file(base_index_path),
        "train_only": True,
        "heldout_used_for_training": False,
        "scanned_sentences": scanned_sentences,
        "scanned_positions": scanned_positions,
        "contexts_by_order": {
            str(order): len(table)
            for order, table in packed_tables.items()
        },
        "entries_by_order_and_span": entries_by_order_and_span,
        "entries": sum(
            count
            for spans in entries_by_order_and_span.values()
            for count in spans.values()
        ),
        "bytes": output_path.stat().st_size,
        "sha256": sha256_file(output_path),
        "config": {
            "context_capacities": dict(context_capacities),
            "bucket_capacities": dict(bucket_capacities),
            "maximum_sentences": maximum_sentences,
        },
    }
    output_path.with_suffix(".manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


def load_phrase_index(path: Path) -> dict[str, object]:
    with path.open("rb") as source:
        value = pickle.load(source)
    if not isinstance(value, dict) or value.get("schema") not in {
        "cnime-phrase-index-v1",
        "cnime-phrase-index-v2",
        "cnime-phrase-index-v3",
        "cnime-phrase-index-v4",
        "cnime-phrase-index-v5",
    }:
        raise ValueError(f"{path}: invalid phrase index")
    value.setdefault("chain", {2: {}, 3: {}})
    value.setdefault("bridge", {2: {}, 3: {}})
    value.setdefault("multi_direct", {})
    value.setdefault("multi_context", {})
    return value


def compose_phrase_index_layers(
    base_index_path: Path,
    overlay_index_path: Path,
    output_path: Path,
    *,
    layers: Sequence[str],
) -> dict[str, object]:
    """Copy selected retrieval layers into a base index without rescanning data."""

    allowed_layers = {"multi_direct", "multi_context"}
    selected_layers = tuple(dict.fromkeys(layers))
    if not selected_layers or not set(selected_layers).issubset(allowed_layers):
        raise ValueError(
            "phrase index composition requires multi_direct and/or multi_context"
        )
    base = load_phrase_index(base_index_path)
    overlay = load_phrase_index(overlay_index_path)
    for layer in selected_layers:
        value = overlay.get(layer)
        if not value:
            raise ValueError(f"overlay index has no {layer} layer")
        base[layer] = value
    base["schema"] = "cnime-phrase-index-v5"
    base_config = dict(base.get("config", {}))
    overlay_config = dict(overlay.get("config", {}))
    for layer in selected_layers:
        prefix = f"{layer}_"
        base_config.update(
            {
                key: value
                for key, value in overlay_config.items()
                if str(key).startswith(prefix)
            }
        )
    base["config"] = base_config
    output_path.parent.mkdir(parents=True, exist_ok=True)
    with output_path.open("wb") as sink:
        pickle.dump(base, sink, protocol=5)
    report = {
        "schema": "cnime-phrase-index-composition-v1-manifest",
        "base_index": str(base_index_path.resolve()),
        "base_index_sha256": sha256_file(base_index_path),
        "overlay_index": str(overlay_index_path.resolve()),
        "overlay_index_sha256": sha256_file(overlay_index_path),
        "layers": list(selected_layers),
        "train_only": True,
        "heldout_used_for_training": False,
        "bytes": output_path.stat().st_size,
        "sha256": sha256_file(output_path),
    }
    output_path.with_suffix(".manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


@dataclass
class RetrievedCandidate:
    term: str
    span: int = 1
    heuristic_score: float = 0.0
    sources: dict[str, float] = field(default_factory=dict)
    source_ranks: dict[str, int] = field(default_factory=dict)
    source_spans: dict[str, int] = field(default_factory=dict)
    pool_spans: set[int] = field(default_factory=set)

    def add(self, source: str, score: float, rank: int, span: int) -> None:
        if span not in {1, 2, 3}:
            raise ValueError("candidate span must be one, two, or three")
        self.sources[source] = max(self.sources.get(source, 0.0), score)
        self.source_ranks[source] = min(self.source_ranks.get(source, rank), rank)
        self.source_spans[source] = max(self.source_spans.get(source, 1), span)
        self.pool_spans.add(span)
        self.span = max(self.span, span)
        weighted = source_weight(source) * score
        self.heuristic_score = max(self.heuristic_score, weighted)

    def finish(self) -> None:
        families = {source_family(source) for source in self.sources}
        self.heuristic_score += 0.025 * max(0, len(families) - 1)


def _merge_bucket(
    result: dict[str, RetrievedCandidate],
    source: str,
    bucket: Sequence[tuple[str, int, int]],
) -> None:
    if not bucket:
        return
    maximum = max(count for _, count, _ in bucket)
    denominator = math.log1p(maximum)
    for rank, (term, count, span) in enumerate(bucket, 1):
        score = math.log1p(count) / denominator if denominator else 0.0
        candidate = result.setdefault(term, RetrievedCandidate(term=term))
        candidate.add(source, score, rank, span)


def _merge_chain_bucket(
    result: dict[str, RetrievedCandidate],
    source: str,
    bucket: Sequence[tuple[str, int, int]],
    seed_score: float,
) -> None:
    if not bucket:
        return
    maximum = max(count for _, count, _ in bucket)
    denominator = math.log1p(maximum)
    seed_factor = 0.55 + 0.45 * max(0.0, min(1.0, seed_score))
    for rank, (term, count, span) in enumerate(bucket, 1):
        conditional = math.log1p(count) / denominator if denominator else 0.0
        candidate = result.setdefault(term, RetrievedCandidate(term=term))
        candidate.add(source, conditional * seed_factor, rank, span)


def collect_candidates(
    index: Mapping[str, object],
    context_tokens: Sequence[str],
    domain: str,
    baseline: Sequence[Mapping[str, object]] = (),
    limit: int = 128,
    subword: object | None = None,
) -> list[RetrievedCandidate]:
    result: dict[str, RetrievedCandidate] = {}
    word = index["word"]
    for order in range(min(4, len(context_tokens)), 0, -1):
        key = tuple(context_tokens[-order:])
        bucket = word.get(order, {}).get(key, [])  # type: ignore[union-attr]
        _merge_bucket(result, f"word{order}", bucket)
    context_chars = "".join(context_tokens[-4:])
    chars = index["char"]
    for width in sorted((int(value) for value in chars), reverse=True):
        key = context_chars[-width:]
        bucket = chars.get(width, {}).get(key, [])  # type: ignore[union-attr]
        _merge_bucket(result, f"char{width}", bucket)
    domains = index["domain"]
    _merge_bucket(result, "domain", domains.get(domain, []))  # type: ignore[union-attr]
    _merge_bucket(result, "global", index["global"])  # type: ignore[arg-type]
    if context_tokens:
        multi_direct = index.get("multi_direct", {})
        bucket = multi_direct.get(str(context_tokens[-1]), [])  # type: ignore[union-attr]
        config = index.get("config", {})
        stored_limits = config.get(  # type: ignore[union-attr]
            "multi_direct_bucket_capacities",
            {2: 128, 3: 128},
        )
        query_limits = config.get(  # type: ignore[union-attr]
            "multi_direct_query_capacities",
            stored_limits,
        )
        for span in (2, 3):
            selected = [
                value
                for value in bucket
                if int(value[2]) == span
            ][: int(query_limits.get(span, query_limits.get(str(span), 128)))]
            _merge_bucket(
                result,
                f"direct_multi{span}",
                selected,
            )
        multi_context = index.get("multi_context", {})
        context_orders = sorted(
            (int(value) for value in multi_context),
            reverse=True,
        )
        for order in context_orders:
            if len(context_tokens) < order:
                continue
            context_bucket = multi_context.get(order, {}).get(  # type: ignore[union-attr]
                tuple(context_tokens[-order:]),
                [],
            )
            if not context_bucket:
                context_bucket = multi_context.get(str(order), {}).get(  # type: ignore[union-attr]
                    tuple(context_tokens[-order:]),
                    [],
                )
            for span in (2, 3):
                selected = [
                    value
                    for value in context_bucket
                    if int(value[2]) == span
                ]
                _merge_bucket(
                    result,
                    f"context{order}_multi{span}",
                    selected,
                )
    if baseline:
        maximum = max(float(row.get("base_weight", 0.0)) for row in baseline) or 1.0
        for row in baseline:
            term = str(row["term"])
            score = max(0.0, float(row.get("base_weight", 0.0)) / maximum)
            span = int(row.get("span", 1))
            rank = int(row.get("rank", limit))
            source = str(row.get("source", "ngram"))
            candidate = result.setdefault(term, RetrievedCandidate(term=term))
            candidate.add(source, score, rank, span)
    if subword is not None:
        for row in subword.search(context_tokens, limit=64):
            term = str(row["term"])
            candidate = result.setdefault(term, RetrievedCandidate(term=term))
            candidate.add(
                "subword",
                float(row["score"]),
                int(row["rank"]),
                int(row["span"]),
            )
    chain = index.get("chain", {})
    bridge = index.get("bridge", {})
    if chain or bridge:
        config = index.get("config", {})
        chain_seed_limit = int(config.get("chain_seed_limit", 24))  # type: ignore[union-attr]
        bridge_seed_limit = int(config.get("bridge_seed_limit", 16))  # type: ignore[union-attr]
        seeds = sorted(
            (candidate for candidate in result.values() if candidate.span == 1),
            key=lambda candidate: (-candidate.heuristic_score, candidate.term),
        )[: max(chain_seed_limit, bridge_seed_limit)]
        for seed_index, seed in enumerate(seeds):
            for span in (2, 3):
                if context_tokens:
                    bridge_key = (str(context_tokens[-1]), seed.term)
                    if seed_index < bridge_seed_limit:
                        bridge_bucket = bridge.get(span, {}).get(  # type: ignore[union-attr]
                            bridge_key, []
                        )
                        _merge_chain_bucket(
                            result,
                            f"bridge{span}@{seed_index}",
                            bridge_bucket,
                            seed.heuristic_score,
                        )
                if seed_index < chain_seed_limit:
                    bucket = chain.get(span, {}).get(  # type: ignore[union-attr]
                        seed.term, []
                    )
                    _merge_chain_bucket(
                        result,
                        f"chain{span}@{seed_index}",
                        bucket,
                        seed.heuristic_score,
                    )
    values = list(result.values())
    for value in values:
        value.finish()
    values.sort(key=lambda value: (-value.heuristic_score, value.term))
    return values


def retrieve_candidates(
    index: Mapping[str, object],
    context_tokens: Sequence[str],
    domain: str,
    baseline: Sequence[Mapping[str, object]] = (),
    limit: int = 128,
    subword: object | None = None,
) -> list[RetrievedCandidate]:
    values = collect_candidates(
        index,
        context_tokens,
        domain,
        baseline,
        limit,
        subword,
    )
    if limit < 128:
        return values[:limit]

    selected: list[RetrievedCandidate] = []
    selected_terms: set[str] = set()

    def take(pool: Sequence[RetrievedCandidate], quota: int) -> None:
        if len(selected_terms) >= quota:
            return
        for candidate in pool:
            if candidate.term in selected_terms:
                continue
            selected.append(candidate)
            selected_terms.add(candidate.term)
            if len(selected_terms) >= quota:
                break

    ngram = sorted(
        (value for value in values if "ngram" in value.sources),
        key=lambda value: (value.source_ranks["ngram"], value.term),
    )
    ngram_multi = sorted(
        (
            value
            for value in values
            if value.source_spans.get("ngram_multi", 1) > 1
        ),
        key=lambda value: (value.source_ranks["ngram_multi"], value.term),
    )
    direct_sources = {
        "word4",
        "word3",
        "word2",
        "word1",
        "char16",
        "char12",
        "char8",
        "char6",
        "char4",
        "char3",
        "char2",
        "char1",
        "domain",
        "global",
    }
    direct = [
        value
        for value in values
        if direct_sources.intersection(value.sources)
    ]
    direct.sort(key=lambda value: (-value.heuristic_score, value.term))
    chain_sources = {"chain2", "chain3", "bridge2", "bridge3"}
    chained = [
        value for value in values if chain_sources.intersection(value.sources)
    ]
    chained.sort(key=lambda value: (-value.heuristic_score, value.term))
    semantic = sorted(
        (value for value in values if "subword" in value.sources),
        key=lambda value: (value.source_ranks["subword"], value.term),
    )

    default_quotas = (
        {"ngram": 64, "multi": 24, "direct": 20, "chain": 12, "semantic": 8}
        if ngram_multi
        else {"ngram": 64, "multi": 0, "direct": 32, "chain": 24, "semantic": 8}
    )
    config = index.get("config", {})
    quotas = dict(
        config.get("retrieval_quotas", default_quotas)  # type: ignore[union-attr]
    )
    if set(quotas) != {"ngram", "multi", "direct", "chain", "semantic"}:
        raise ValueError("retrieval quotas must define all five source classes")
    if any(int(value) < 0 for value in quotas.values()):
        raise ValueError("retrieval quotas must be non-negative")
    if sum(int(value) for value in quotas.values()) > limit:
        raise ValueError("retrieval quotas exceed candidate limit")

    take(ngram, int(quotas["ngram"]))
    multi_target = len(selected) + int(quotas["multi"])
    take(ngram_multi, multi_target)
    direct_target = len(selected) + int(quotas["direct"])
    take(direct, direct_target)
    chain_target = len(selected) + int(quotas["chain"])
    take(chained, chain_target)
    semantic_target = len(selected) + int(quotas["semantic"])
    take(semantic, semantic_target)
    take(values, limit)
    selected.sort(key=lambda value: (-value.heuristic_score, value.term))
    return selected[:limit]


def load_gold(path: Path) -> list[dict[str, object]]:
    result = []
    with path.open(encoding="utf-8") as source:
        for raw in source:
            if raw.strip():
                value = json.loads(raw)
                if value.get("schema") != "cnime-nextword-case-v2":
                    raise ValueError(f"{path}: invalid case schema")
                result.append(value)
    return result


def load_baseline_tsv(
    path: Path,
    wanted_case_ids: set[str],
    source_name: str = "ngram",
) -> dict[str, list[dict[str, object]]]:
    if source_name not in {"ngram", "ngram_multi"}:
        raise ValueError("unsupported baseline source")
    result: dict[str, list[dict[str, object]]] = {}
    with path.open(encoding="utf-8", newline="") as source_handle:
        rows = csv.DictReader(source_handle, delimiter="\t")
        for case, group in groupby(rows, key=lambda row: row["case_id"]):
            if case not in wanted_case_ids:
                continue
            result[case] = [
                {
                    "term": row["candidate"],
                    "base_weight": float(row["base_weight"]),
                    "rank": int(row["base_rank"]),
                    "span": int(row["segment_count"]),
                    "source": source_name,
                }
                for row in group
            ]
    return result


class FtrlFusion:
    """Small sparse FTRL-Proximal source-fusion ranker."""

    def __init__(
        self,
        dimension: int = 1 << 18,
        alpha: float = 0.08,
        beta: float = 1.0,
        l1: float = 0.05,
        l2: float = 1.0,
    ) -> None:
        if dimension <= 0 or dimension & (dimension - 1):
            raise ValueError("dimension must be a positive power of two")
        self.dimension = dimension
        self.alpha = alpha
        self.beta = beta
        self.l1 = l1
        self.l2 = l2
        self.z = np.zeros(dimension, dtype=np.float32)
        self.n = np.zeros(dimension, dtype=np.float32)

    def _index(self, feature: str) -> int:
        value = hashlib.blake2b(feature.encode(), digest_size=8).digest()
        return int.from_bytes(value, "little") & (self.dimension - 1)

    def features(
        self, case: Mapping[str, object], candidate: RetrievedCandidate
    ) -> list[tuple[int, float]]:
        context = case["context_tokens"]
        assert isinstance(context, list)
        last = str(context[-1]) if context else "<empty>"
        last_two = "\u241f".join(str(value) for value in context[-2:])
        length = len(candidate.term)
        values = [
            ("bias", 1.0),
            (f"span={candidate.span}", 1.0),
            (f"chars={min(length, 12)}", 1.0),
            (f"score={min(9, int(candidate.heuristic_score * 10))}", 1.0),
            ("heuristic-score", max(0.0, candidate.heuristic_score)),
            (f"domain={case['domain']}", 1.0),
            (f"context-length={min(len(context), 4)}", 1.0),
            (f"context2={last_two}", 1.0),
            (f"source-count={min(len(candidate.sources), 8)}", 1.0),
            (f"prefix={candidate.term[:1]}", 1.0),
            (f"suffix={candidate.term[-1:]}", 1.0),
            (f"context-prefix={last}:{candidate.term[:1]}", 1.0),
        ]
        for source, score in sorted(candidate.sources.items()):
            rank = candidate.source_ranks[source]
            values.extend(
                [
                    (f"source={source}", 1.0),
                    (f"span-source={candidate.span}:{source}", 1.0),
                    (f"domain-source={case['domain']}:{source}", 1.0),
                    (f"source-rank={source}:{min(rank, 16)}", 1.0),
                    (
                        f"source-rank-log2={source}:"
                        f"{min(10, int(math.log2(max(1, rank))))}",
                        1.0,
                    ),
                    (
                        f"source-inverse-rank={source}",
                        1.0 / math.sqrt(max(1, rank)),
                    ),
                    (
                        f"span-source-rank={candidate.span}:{source}:"
                        f"{min(rank, 16)}",
                        1.0,
                    ),
                    (f"source-score={source}:{min(9, int(score * 10))}", 1.0),
                    (f"source-score-value={source}", max(0.0, score)),
                    (f"context-source={last}:{source}", 1.0),
                    (f"prefix-source={candidate.term[:1]}:{source}", 1.0),
                ]
            )
        return [(self._index(name), value) for name, value in values]

    def _weight(self, index: int) -> float:
        z = float(self.z[index])
        if abs(z) <= self.l1:
            return 0.0
        sign = -1.0 if z < 0 else 1.0
        return -(z - sign * self.l1) / (
            (self.beta + math.sqrt(float(self.n[index]))) / self.alpha + self.l2
        )

    def predict(self, features: Sequence[tuple[int, float]]) -> float:
        raw = sum(self._weight(index) * value for index, value in features)
        raw = max(-35.0, min(35.0, raw))
        return 1.0 / (1.0 + math.exp(-raw))

    def update(
        self, features: Sequence[tuple[int, float]], label: float, weight: float = 1.0
    ) -> float:
        prediction = self.predict(features)
        gradient_base = (prediction - label) * weight
        for index, value in features:
            gradient = gradient_base * value
            old_n = float(self.n[index])
            old_weight = self._weight(index)
            new_n = old_n + gradient * gradient
            sigma = (math.sqrt(new_n) - math.sqrt(old_n)) / self.alpha
            self.z[index] += gradient - sigma * old_weight
            self.n[index] = new_n
        return prediction

    def save(self, path: Path) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("wb") as sink:
            np.savez_compressed(
                sink,
                z=self.z,
                n=self.n,
                dimension=self.dimension,
                alpha=self.alpha,
                beta=self.beta,
                l1=self.l1,
                l2=self.l2,
            )

    @classmethod
    def load(cls, path: Path) -> "FtrlFusion":
        with np.load(path) as value:
            result = cls(
                dimension=int(value["dimension"]),
                alpha=float(value["alpha"]),
                beta=float(value["beta"]),
                l1=float(value["l1"]),
                l2=float(value["l2"]),
            )
            result.z[:] = value["z"]
            result.n[:] = value["n"]
        return result


def rerank(
    model: FtrlFusion | None,
    case: Mapping[str, object],
    candidates: Sequence[RetrievedCandidate],
    limit: int,
) -> list[RetrievedCandidate]:
    if model is None:
        return list(candidates[:limit])
    scored = [
        (
            0.82 * model.predict(model.features(case, candidate))
            + 0.18 * candidate.heuristic_score,
            candidate,
        )
        for candidate in candidates
    ]
    scored.sort(key=lambda item: (-item[0], item[1].term))
    return [candidate for _, candidate in scored[:limit]]


def train_ftrl(
    index: Mapping[str, object],
    cases: Sequence[dict[str, object]],
    baselines: Mapping[str, Sequence[Mapping[str, object]]],
    epochs: int = 3,
    subword: object | None = None,
    candidate_pools: Mapping[str, Sequence[RetrievedCandidate]] | None = None,
) -> tuple[FtrlFusion, dict[str, object]]:
    model = FtrlFusion()
    updates = 0
    positives = 0
    for _ in range(epochs):
        for case in cases:
            exact = {
                value
                for value in case["gold"].values()  # type: ignore[union-attr]
                if value is not None
            }
            case_id = str(case["case_id"])
            candidates = (
                list(candidate_pools[case_id])
                if candidate_pools is not None
                else retrieve_candidates(
                    index,
                    case["context_tokens"],  # type: ignore[arg-type]
                    str(case["domain"]),
                    baselines.get(case_id, ()),
                    128,
                    subword,
                )
            )
            for candidate in candidates[:64]:
                label = float(candidate.term in exact)
                model.update(
                    model.features(case, candidate),
                    label,
                    5.0 if label else 1.0,
                )
                positives += int(label)
                updates += 1
    return model, {
        "schema": "cnime-nextword-ftrl-fusion-v1-training",
        "epochs": epochs,
        "cases": len(cases),
        "updates": updates,
        "positive_updates": positives,
        "dimension": model.dimension,
    }


def evaluate_retrieval(
    index: Mapping[str, object],
    cases: Sequence[dict[str, object]],
    baselines: Mapping[str, Sequence[Mapping[str, object]]],
    model: FtrlFusion | None,
    subword: object | None = None,
    candidate_pools: Mapping[str, Sequence[RetrievedCandidate]] | None = None,
) -> tuple[dict[str, object], list[dict[str, object]]]:
    counts = Counter()
    domains: dict[str, Counter[str]] = {}
    ledger: list[dict[str, object]] = []
    accepted_characters = 0
    baseline_accepted_characters = 0
    for case in cases:
        exact = {
            name: value
            for name, value in case["gold"].items()  # type: ignore[union-attr]
            if value is not None
        }
        references = set(str(value) for value in case["references"])  # type: ignore[union-attr]
        baseline = baselines.get(str(case["case_id"]), ())
        case_id = str(case["case_id"])
        oracle = (
            list(candidate_pools[case_id])
            if candidate_pools is not None
            else retrieve_candidates(
                index,
                case["context_tokens"],  # type: ignore[arg-type]
                str(case["domain"]),
                baseline,
                128,
                subword,
            )
        )
        deployed = rerank(model, case, oracle, 48)
        top3 = deployed[:3]
        oracle_terms = {candidate.term for candidate in oracle}
        deployed_terms = {candidate.term for candidate in deployed}
        top3_terms = {candidate.term for candidate in top3}
        baseline_top3 = {str(row["term"]) for row in baseline[:3]}
        counts["cases"] += 1
        domain = domains.setdefault(str(case["domain"]), Counter())
        domain["cases"] += 1
        for span_name in ("one", "two", "three"):
            target = exact.get(span_name)
            if target is None:
                continue
            counts[f"{span_name}_eligible"] += 1
            domain[f"{span_name}_eligible"] += 1
            if target in oracle_terms:
                counts[f"{span_name}_oracle128"] += 1
                domain[f"{span_name}_oracle128"] += 1
            if target in deployed_terms:
                counts[f"{span_name}_recall48"] += 1
                domain[f"{span_name}_recall48"] += 1
            if target in top3_terms:
                counts[f"{span_name}_top3"] += 1
                domain[f"{span_name}_top3"] += 1
                counts[f"{span_name}_hit"] += 1
            elif target not in oracle_terms:
                counts[f"{span_name}_retrieval-miss"] += 1
            elif target not in deployed_terms:
                counts[f"{span_name}_k48-prune"] += 1
            else:
                counts[f"{span_name}_ranking-miss"] += 1
        if any(value in oracle_terms for value in exact.values()):
            counts["overall_oracle128"] += 1
            domain["overall_oracle128"] += 1
        if any(value in deployed_terms for value in exact.values()):
            counts["overall_recall48"] += 1
            domain["overall_recall48"] += 1
        if any(value in top3_terms for value in exact.values()):
            counts["overall_top3"] += 1
            domain["overall_top3"] += 1
        if references & top3_terms:
            counts["multiref_top3"] += 1
            domain["multiref_top3"] += 1
        if references & baseline_top3:
            counts["baseline_multiref_top3"] += 1
            domain["baseline_multiref_top3"] += 1
        accepted_characters += max(
            (len(value) for value in exact.values() if value in top3_terms), default=0
        )
        baseline_accepted_characters += max(
            (len(value) for value in exact.values() if value in baseline_top3), default=0
        )
        failure = None
        if not any(value in oracle_terms for value in exact.values()):
            failure = "retrieval-miss"
        elif not any(value in deployed_terms for value in exact.values()):
            failure = "k48-prune"
        elif not any(value in top3_terms for value in exact.values()):
            failure = "ranking-miss"
        if failure:
            ledger.append(
                {
                    "case_id": case["case_id"],
                    "split": case["split"],
                    "domain": case["domain"],
                    "context": case["context"],
                    "gold": case["gold"],
                    "references": case["references"],
                    "failure": failure,
                    "span_failures": {
                        span_name: (
                            "hit"
                            if target in top3_terms
                            else "retrieval-miss"
                            if target not in oracle_terms
                            else "k48-prune"
                            if target not in deployed_terms
                            else "ranking-miss"
                        )
                        for span_name, target in exact.items()
                    },
                    "oracle_sources": dict(
                        Counter(
                            source
                            for candidate in oracle[:16]
                            for source in candidate.sources
                        )
                    ),
                    "top3": [
                        {
                            "term": candidate.term,
                            "sources": sorted(candidate.sources),
                            "score": candidate.heuristic_score,
                        }
                        for candidate in top3
                    ],
                }
            )

    def rate(numerator: int, denominator: int) -> float:
        return 100.0 * numerator / denominator if denominator else 0.0

    metrics = {
        "schema": "cnime-nextword-phrase-evaluation-v1",
        "cases": counts["cases"],
        "oracle_recall_at_128": {
            "overall": rate(counts["overall_oracle128"], counts["cases"]),
            "one": rate(counts["one_oracle128"], counts["one_eligible"]),
            "two": rate(counts["two_oracle128"], counts["two_eligible"]),
            "three": rate(counts["three_oracle128"], counts["three_eligible"]),
        },
        "recall_at_48": {
            "overall": rate(counts["overall_recall48"], counts["cases"]),
            "one": rate(counts["one_recall48"], counts["one_eligible"]),
            "two": rate(counts["two_recall48"], counts["two_eligible"]),
            "three": rate(counts["three_recall48"], counts["three_eligible"]),
        },
        "exact_top3": {
            "overall": rate(counts["overall_top3"], counts["cases"]),
            "one": rate(counts["one_top3"], counts["one_eligible"]),
            "two": rate(counts["two_top3"], counts["two_eligible"]),
            "three": rate(counts["three_top3"], counts["three_eligible"]),
        },
        "conditional_exact_top3": rate(
            counts["overall_top3"], counts["overall_recall48"]
        ),
        "multi_reference_hit_at_3": rate(
            counts["multiref_top3"], counts["cases"]
        ),
        "baseline_multi_reference_hit_at_3": rate(
            counts["baseline_multiref_top3"], counts["cases"]
        ),
        "accepted_characters": accepted_characters,
        "baseline_accepted_characters": baseline_accepted_characters,
        "accepted_character_ratio": (
            accepted_characters / baseline_accepted_characters
            if baseline_accepted_characters
            else None
        ),
        "failures": dict(Counter(str(row["failure"]) for row in ledger)),
        "failures_by_span": {
            span_name: {
                outcome: counts[f"{span_name}_{outcome}"]
                for outcome in (
                    "hit",
                    "retrieval-miss",
                    "k48-prune",
                    "ranking-miss",
                )
            }
            for span_name in ("one", "two", "three")
        },
        "domains": {
            name: {
                "cases": value["cases"],
                "oracle_recall_at_128": rate(
                    value["overall_oracle128"], value["cases"]
                ),
                "recall_at_48": rate(value["overall_recall48"], value["cases"]),
                "exact_top3": rate(value["overall_top3"], value["cases"]),
                "multi_reference_hit_at_3": rate(
                    value["multiref_top3"], value["cases"]
                ),
            }
            for name, value in sorted(domains.items())
        },
    }
    return metrics, ledger


GATES = {
    "oracle_overall": 72.0,
    "oracle_two": 25.0,
    "oracle_three": 12.0,
    "k48_overall": 68.0,
    "k48_two": 20.0,
    "k48_three": 10.0,
    "exact_top3_overall": 25.0,
    "exact_top3_one": 23.92,
    "multi_reference_hit_at_3": 40.0,
    "multi_reference_gain": 10.0,
    "accepted_character_ratio": 1.75,
    "conditional_exact_top3": 33.71,
}


def gate_result(metrics: Mapping[str, object]) -> dict[str, object]:
    oracle = metrics["oracle_recall_at_128"]  # type: ignore[assignment]
    recall48 = metrics["recall_at_48"]  # type: ignore[assignment]
    top3 = metrics["exact_top3"]  # type: ignore[assignment]
    checks = {
        "oracle_overall": float(oracle["overall"]) >= GATES["oracle_overall"],
        "oracle_two": float(oracle["two"]) >= GATES["oracle_two"],
        "oracle_three": float(oracle["three"]) >= GATES["oracle_three"],
        "k48_overall": float(recall48["overall"]) >= GATES["k48_overall"],
        "k48_two": float(recall48["two"]) >= GATES["k48_two"],
        "k48_three": float(recall48["three"]) >= GATES["k48_three"],
        "exact_top3_overall": float(top3["overall"])
        >= GATES["exact_top3_overall"],
        "exact_top3_one": float(top3["one"]) >= GATES["exact_top3_one"],
        "multi_reference_hit_at_3": float(metrics["multi_reference_hit_at_3"])
        >= GATES["multi_reference_hit_at_3"],
        "multi_reference_gain": (
            float(metrics["multi_reference_hit_at_3"])
            - float(metrics["baseline_multi_reference_hit_at_3"])
            >= GATES["multi_reference_gain"]
        ),
        "accepted_character_ratio": (
            metrics["accepted_character_ratio"] is not None
            and float(metrics["accepted_character_ratio"])
            >= GATES["accepted_character_ratio"]
        ),
        "conditional_exact_top3": float(metrics["conditional_exact_top3"])
        >= GATES["conditional_exact_top3"],
    }
    return {
        "schema": "cnime-nextword-q1-2-q1-5-gates-v1",
        "thresholds": GATES,
        "checks": checks,
        "all_passed": all(checks.values()),
        "product_shadow_allowed": all(checks.values()),
    }
