"""Train-only bank-query coverage and candidate-independent validation data."""

from __future__ import annotations

import hashlib
import heapq
import json
import pickle
from collections import Counter
from collections.abc import Iterator, Mapping, Sequence
from pathlib import Path

from .phrase_retrieval import sha256_file, valid_gold
from .r5_frozen import (
    BOUNDARY_RE,
    _case_priority,
    _case_row,
    _clean_text,
    _tokenize,
)


LOCK_SCHEMA = "cnime-nextword-r9-bank-query-protocol-lock-v1"
INVENTORY_SCHEMA = "cnime-nextword-r9-bank-inventory-v1"


def load_protocol_lock(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if value.get("schema") != LOCK_SCHEMA:
        raise ValueError(f"{path}: unsupported R9 protocol lock")
    if value.get("created_before_r9_training_or_validation_read") is not True:
        raise ValueError("R9 protocol was not locked before data access")
    prohibition = value.get("sources", {}).get("r8_test_prohibition", {})
    if (
        prohibition.get("may_read_for_r9_training") is not False
        or prohibition.get("may_read_for_r9_selection") is not False
        or prohibition.get("may_use_case_or_term_identity") is not False
    ):
        raise ValueError("R9 R8-frozen prohibition is incomplete")
    return value


def locked_path(
    root: Path, evidence: Mapping[str, object]
) -> Path:
    path = root / str(evidence["path"])
    if (
        path.stat().st_size != int(evidence.get("bytes", path.stat().st_size))
        or sha256_file(path) != str(evidence["sha256"])
    ):
        raise ValueError(f"R9 locked source changed: {path}")
    return path


def iter_parquet_texts(
    path: Path, fields: Sequence[str]
) -> Iterator[tuple[str, str]]:
    import pyarrow.parquet as parquet

    archive = parquet.ParquetFile(path)
    missing = set(fields) - set(archive.schema_arrow.names)
    if missing:
        raise ValueError(f"{path}: missing parquet fields: {sorted(missing)}")
    offset = 0
    for group in range(archive.metadata.num_row_groups):
        table = archive.read_row_group(group, columns=list(fields))
        columns = {
            field: table.column(field).to_pylist() for field in fields
        }
        for row in range(table.num_rows):
            for field in fields:
                value = columns[field][row]
                if isinstance(value, str):
                    yield f"{offset + row}:{field}", value
        offset += table.num_rows


def text_fingerprint(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def build_train_inventory(
    lock_path: Path,
    output: Path,
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"R9 train inventory already exists: {output}")
    lock = load_protocol_lock(lock_path)
    root = lock_path.resolve().parents[2]
    train = lock["sources"]["train"]
    assert isinstance(train, Mapping)
    train_path = locked_path(root, train)
    fields = [str(value) for value in train["fields"]]
    direct: dict[tuple[str, str], Counter[str]] = {}
    context2: dict[tuple[str, str, str], Counter[str]] = {}
    seen: set[str] = set()
    duplicate_texts = rejected_texts = 0
    sentences = positions = 0
    output.mkdir(parents=True)
    tokens_path = output / "train.tokens.txt"
    fingerprints_path = output / "train.text-sha256.txt"
    with tokens_path.open(
        "w", encoding="utf-8", newline="\n"
    ) as token_sink, fingerprints_path.open(
        "w", encoding="ascii", newline="\n"
    ) as fingerprint_sink:
        for _, raw in iter_parquet_texts(train_path, fields):
            clean = _clean_text(raw)
            if clean is None:
                rejected_texts += 1
                continue
            fingerprint = text_fingerprint(clean)
            if fingerprint in seen:
                duplicate_texts += 1
                continue
            seen.add(fingerprint)
            tokens = _tokenize(clean)
            if len(tokens) < 2:
                rejected_texts += 1
                continue
            fingerprint_sink.write(fingerprint + "\n")
            token_sink.write(" ".join(tokens) + "\n")
            sentences += 1
            for position in range(1, len(tokens) - 1):
                term = valid_gold(tokens, position, 2)
                if term is None:
                    continue
                positions += 1
                direct.setdefault(
                    ("bank-query", tokens[position - 1]), Counter()
                )[term] += 1
                if position >= 2:
                    context2.setdefault(
                        (
                            "bank-query",
                            tokens[position - 2],
                            tokens[position - 1],
                        ),
                        Counter(),
                    )[term] += 1
    packed_direct = {
        key: [
            (term, count, 2)
            for term, count in sorted(
                counts.items(), key=lambda value: (-value[1], value[0])
            )
        ]
        for key, counts in direct.items()
    }
    packed_context2 = {
        key: [
            (term, count, 2)
            for term, count in sorted(
                counts.items(), key=lambda value: (-value[1], value[0])
            )
        ]
        for key, counts in context2.items()
    }
    inventory_path = output / "inventory.bin"
    with inventory_path.open("wb") as sink:
        pickle.dump(
            {
                "schema": INVENTORY_SCHEMA,
                "domain": "bank-query",
                "span": 2,
                "direct": packed_direct,
                "context2": packed_context2,
            },
            sink,
            protocol=5,
        )
    report = {
        "schema": f"{INVENTORY_SCHEMA}-manifest",
        "milestone": "M0.8/Q1.5-R9-02",
        "train_only": True,
        "validation_read": False,
        "r8_frozen_read": False,
        "source_lock": {
            "path": str(lock_path.resolve()),
            "sha256": sha256_file(lock_path),
        },
        "source": {
            "path": str(train_path.resolve()),
            "sha256": sha256_file(train_path),
        },
        "sentences": sentences,
        "positions": positions,
        "duplicate_texts_dropped": duplicate_texts,
        "rejected_texts": rejected_texts,
        "direct_keys": len(packed_direct),
        "direct_entries": sum(len(value) for value in packed_direct.values()),
        "context2_keys": len(packed_context2),
        "context2_entries": sum(
            len(value) for value in packed_context2.values()
        ),
        "outputs": {
            name: {
                "path": str(path.resolve()),
                "bytes": path.stat().st_size,
                "sha256": sha256_file(path),
            }
            for name, path in (
                ("tokens", tokens_path),
                ("text_fingerprints", fingerprints_path),
                ("inventory", inventory_path),
            )
        },
    }
    (output / "manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


def load_inventory(path: Path) -> dict[str, object]:
    with path.open("rb") as source:
        value = pickle.load(source)
    if not isinstance(value, dict) or value.get("schema") != INVENTORY_SCHEMA:
        raise ValueError(f"{path}: invalid R9 bank inventory")
    return value


def select_overlay(
    inventory: Mapping[str, object],
    *,
    direct_minimum_count: int,
    direct_candidates_per_key: int,
    context2_minimum_count: int,
    context2_candidates_per_key: int,
) -> dict[str, object]:
    if min(
        direct_minimum_count,
        direct_candidates_per_key,
        context2_minimum_count,
    ) <= 0 or context2_candidates_per_key < 0:
        raise ValueError("R9 selection bounds are invalid")
    direct = {
        key: [
            value
            for value in values
            if int(value[1]) >= direct_minimum_count
        ][:direct_candidates_per_key]
        for key, values in inventory["direct"].items()
    }
    direct = {key: value for key, value in direct.items() if value}
    context2 = {}
    if context2_candidates_per_key:
        context2 = {
            key: [
                value
                for value in values
                if int(value[1]) >= context2_minimum_count
            ][:context2_candidates_per_key]
            for key, values in inventory["context2"].items()
        }
        context2 = {
            key: value for key, value in context2.items() if value
        }
    return {
        "domain_direct": direct,
        "domain_context2": context2,
        "selection": {
            "direct_minimum_count": direct_minimum_count,
            "direct_candidates_per_key": direct_candidates_per_key,
            "context2_minimum_count": context2_minimum_count,
            "context2_candidates_per_key": context2_candidates_per_key,
            "direct_keys": len(direct),
            "direct_entries": sum(len(value) for value in direct.values()),
            "context2_keys": len(context2),
            "context2_entries": sum(
                len(value) for value in context2.values()
            ),
        },
    }


def seal_validation_cases(
    lock_path: Path,
    train_manifest_path: Path,
    output: Path,
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"R9 validation output already exists: {output}")
    lock = load_protocol_lock(lock_path)
    root = lock_path.resolve().parents[2]
    validation = lock["sources"]["validation"]
    assert isinstance(validation, Mapping)
    validation_path = locked_path(root, validation)
    train_manifest = json.loads(
        train_manifest_path.read_text(encoding="utf-8")
    )
    if (
        train_manifest.get("schema")
        != f"{INVENTORY_SCHEMA}-manifest"
        or train_manifest.get("validation_read") is not False
    ):
        raise ValueError("R9 train inventory was not frozen before validation")
    fingerprints_path = Path(
        str(train_manifest["outputs"]["text_fingerprints"]["path"])
    )
    if (
        sha256_file(fingerprints_path)
        != train_manifest["outputs"]["text_fingerprints"]["sha256"]
    ):
        raise ValueError("R9 train fingerprint evidence changed")
    train_fingerprints = set(
        fingerprints_path.read_text(encoding="ascii").splitlines()
    )
    preparation = lock["data_preparation"]
    assert isinstance(preparation, Mapping)
    seed = str(preparation["validation_seed"])
    maximum_cases = int(preparation["validation_cases"])
    minimum_context = int(preparation["minimum_context_tokens"])
    fields = [str(value) for value in validation["fields"]]
    documents: list[tuple[int, str, str]] = []
    seen_validation_texts: set[str] = set()
    overlap = duplicate_validation_texts = rejected_validation_texts = 0
    for identity, raw in iter_parquet_texts(validation_path, fields):
        clean = _clean_text(raw)
        if clean is None:
            rejected_validation_texts += 1
            continue
        fingerprint = text_fingerprint(clean)
        if fingerprint in train_fingerprints:
            overlap += 1
            continue
        if fingerprint in seen_validation_texts:
            duplicate_validation_texts += 1
            continue
        seen_validation_texts.add(fingerprint)
        priority = _case_priority(f"{seed}:document", identity)
        item = (-priority, identity, clean)
        if len(documents) < maximum_cases:
            heapq.heappush(documents, item)
        elif priority < -documents[0][0]:
            heapq.heapreplace(documents, item)
    heap: list[tuple[int, str, dict[str, object]]] = []
    seen_semantics: set[str] = set()
    for _, identity, raw in sorted(
        documents, key=lambda item: (-item[0], item[1])
    ):
        for segment_index, segment in enumerate(BOUNDARY_RE.split(raw)):
            clean = _clean_text(segment)
            if clean is None:
                continue
            tokens = _tokenize(clean)
            for position in range(minimum_context, len(tokens) - 1):
                row_identity = f"{identity}:{segment_index}:{position}"
                row = _case_row(
                    identity=row_identity,
                    domain="bank-query",
                    source_id="bq-bank-query-validation",
                    tokens=tokens,
                    position=position,
                )
                semantic = hashlib.sha256(
                    (
                        f"{row['context']}\0"
                        f"{json.dumps(row['gold'], ensure_ascii=False, sort_keys=True)}"
                    ).encode()
                ).hexdigest()
                if semantic in seen_semantics:
                    continue
                priority = _case_priority(seed, row_identity)
                item = (-priority, str(row["case_id"]), row)
                if len(heap) < maximum_cases:
                    heapq.heappush(heap, item)
                    seen_semantics.add(semantic)
                elif priority < -heap[0][0]:
                    removed = heapq.heapreplace(heap, item)
                    removed_row = removed[2]
                    removed_semantic = hashlib.sha256(
                        (
                            f"{removed_row['context']}\0"
                            f"{json.dumps(removed_row['gold'], ensure_ascii=False, sort_keys=True)}"
                        ).encode()
                    ).hexdigest()
                    seen_semantics.discard(removed_semantic)
                    seen_semantics.add(semantic)
    cases = [
        item[2]
        for item in sorted(heap, key=lambda item: (-item[0], item[1]))
    ]
    if len(cases) != maximum_cases:
        raise ValueError(
            f"R9 validation only produced {len(cases)} disjoint cases"
        )
    for row in cases:
        row["case_id"] = str(row["case_id"]).replace(
            "R5F-", "R9V-", 1
        )
        row["split"] = "r9-validation"
    cases.sort(key=lambda row: str(row["case_id"]))
    output.mkdir(parents=True)
    cases_path = output / "cases.jsonl"
    with cases_path.open("w", encoding="utf-8", newline="\n") as sink:
        for row in cases:
            sink.write(
                json.dumps(row, ensure_ascii=False, separators=(",", ":"))
                + "\n"
            )
    report = {
        "schema": "cnime-nextword-r9-bank-validation-seal-v1",
        "milestone": "M0.8/Q1.5-R9-03",
        "candidate_independent": True,
        "used_for_training": False,
        "r8_frozen_read": False,
        "train_validation_exact_text_overlap_dropped": overlap,
        "duplicate_validation_texts_dropped": duplicate_validation_texts,
        "rejected_validation_texts": rejected_validation_texts,
        "cases": len(cases),
        "eligible": {
            span: sum(row["gold"][span] is not None for row in cases)
            for span in ("one", "two", "three")
        },
        "output": {
            "path": str(cases_path.resolve()),
            "bytes": cases_path.stat().st_size,
            "sha256": sha256_file(cases_path),
        },
        "source": {
            "path": str(validation_path.resolve()),
            "sha256": sha256_file(validation_path),
        },
        "train_manifest": {
            "path": str(train_manifest_path.resolve()),
            "sha256": sha256_file(train_manifest_path),
        },
    }
    (output / "manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report
