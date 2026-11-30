"""Full-train BQ+ATEC coverage with validation/test isolation for R10."""

from __future__ import annotations

import hashlib
import heapq
import json
import pickle
import shutil
from collections import Counter
from collections.abc import Mapping, Sequence
from pathlib import Path

from .phrase_retrieval import sha256_file, valid_gold
from .r5_frozen import (
    BOUNDARY_RE,
    _case_priority,
    _case_row,
    _clean_text,
    _tokenize,
)
from .r9_bank import iter_parquet_texts
from .r9_bank import select_overlay as select_financial_overlay


LOCK_SCHEMA = "cnime-nextword-r10-financial-transfer-protocol-lock-v1"
INVENTORY_SCHEMA = "cnime-nextword-r10-financial-inventory-v1"
MANIFEST_SCHEMA = f"{INVENTORY_SCHEMA}-manifest"
VALIDATION_SCHEMA = "cnime-nextword-r10-atec-validation-seal-v1"


def load_protocol_lock(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if value.get("schema") != LOCK_SCHEMA:
        raise ValueError(f"{path}: unsupported R10 protocol lock")
    if (
        value.get("created_before_atec_text_training_validation_or_test_read")
        is not True
    ):
        raise ValueError("R10 protocol was not locked before ATEC text access")
    execution = value.get("execution", {})
    if (
        execution.get("training_device")
        != "huggingface-jobs-cuda-primary-local-cuda-fallback"
        or execution.get("cloud_jobs_allowed") is not True
        or float(execution.get("cloud_budget_usd", 0.0)) != 20.0
        or execution.get("cloud_budget_exhaustion_behavior")
        != "resume-locally-from-latest-checkpoint"
        or execution.get("cloud_checkpoint_required") is not True
        or execution.get("local_fallback_device")
        != "NVIDIA GeForce GTX 1660 SUPER"
        or execution.get("training_position_cap") is not None
        or execution.get("full_unique_train_texts_each_epoch") is not True
    ):
        raise ValueError(
            "R10 cloud-first full-train execution contract is incomplete"
        )
    prohibition = (
        value.get("sources", {})
        .get("atec", {})
        .get("test_prohibition", {})
    )
    if (
        prohibition.get("may_read_before_validation_selection") is not False
        or prohibition.get("may_read_for_training") is not False
        or prohibition.get("may_read_for_selection") is not False
        or prohibition.get("maximum_opens") != 1
    ):
        raise ValueError("R10 ATEC test prohibition is incomplete")
    return value


def locked_path(root: Path, evidence: Mapping[str, object]) -> Path:
    path = root / str(evidence["path"])
    size = path.stat().st_size
    if (
        size != int(evidence.get("bytes", size))
        or sha256_file(path) != str(evidence["sha256"])
    ):
        raise ValueError(f"R10 locked source changed: {path}")
    return path


def text_fingerprint(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def _load_r9_inventory(path: Path) -> dict[str, object]:
    with path.open("rb") as source:
        value = pickle.load(source)
    if (
        not isinstance(value, dict)
        or value.get("schema") != "cnime-nextword-r9-bank-inventory-v1"
        or value.get("domain") != "bank-query"
        or value.get("span") != 2
    ):
        raise ValueError(f"{path}: invalid R9 bank-query inventory")
    return value


def load_inventory(path: Path) -> dict[str, object]:
    with path.open("rb") as source:
        value = pickle.load(source)
    if (
        not isinstance(value, dict)
        or value.get("schema") != INVENTORY_SCHEMA
        or value.get("domain") != "bank-query"
        or value.get("span") != 2
    ):
        raise ValueError(f"{path}: invalid R10 financial inventory")
    return value


def _protected_section(
    baseline: Mapping[tuple[str, ...], Sequence[Sequence[object]]],
    combined: Mapping[tuple[str, ...], Sequence[Sequence[object]]],
    *,
    minimum_count: int,
    candidates_per_key: int,
) -> tuple[
    dict[tuple[str, ...], list[tuple[str, int, int]]],
    int,
]:
    result: dict[tuple[str, ...], list[tuple[str, int, int]]] = {}
    additions = 0
    for key in baseline.keys() | combined.keys():
        old = [
            (str(value[0]), int(value[1]), int(value[2]))
            for value in baseline.get(key, ())
        ]
        if len(old) > candidates_per_key:
            continue
        selected = list(old)
        terms = {value[0] for value in old}
        for value in combined.get(key, ()):
            term, count, span = (
                str(value[0]),
                int(value[1]),
                int(value[2]),
            )
            if count < minimum_count or term in terms:
                continue
            if len(selected) >= candidates_per_key:
                break
            selected.append((term, count, span))
            terms.add(term)
            additions += 1
        if selected:
            result[key] = selected
    return result, additions


def select_protected_overlay(
    baseline_inventory: Mapping[str, object],
    combined_inventory: Mapping[str, object],
    *,
    baseline_direct_minimum_count: int,
    baseline_direct_candidates_per_key: int,
    baseline_context2_minimum_count: int,
    baseline_context2_candidates_per_key: int,
    direct_minimum_count: int,
    direct_candidates_per_key: int,
    context2_minimum_count: int,
    context2_candidates_per_key: int,
) -> dict[str, object]:
    """Preserve the exact R9 overlay order, then append R10 candidates."""

    baseline = select_financial_overlay(
        baseline_inventory,
        direct_minimum_count=baseline_direct_minimum_count,
        direct_candidates_per_key=baseline_direct_candidates_per_key,
        context2_minimum_count=baseline_context2_minimum_count,
        context2_candidates_per_key=baseline_context2_candidates_per_key,
    )
    direct, direct_additions = _protected_section(
        baseline["domain_direct"],
        combined_inventory["direct"],
        minimum_count=direct_minimum_count,
        candidates_per_key=direct_candidates_per_key,
    )
    context2, context2_additions = _protected_section(
        baseline["domain_context2"],
        combined_inventory["context2"],
        minimum_count=context2_minimum_count,
        candidates_per_key=context2_candidates_per_key,
    )
    return {
        "domain_direct": direct,
        "domain_context2": context2,
        "selection": {
            "protected_r9_order": True,
            "direct_minimum_count": direct_minimum_count,
            "direct_candidates_per_key": direct_candidates_per_key,
            "context2_minimum_count": context2_minimum_count,
            "context2_candidates_per_key": context2_candidates_per_key,
            "direct_keys": len(direct),
            "direct_entries": sum(len(value) for value in direct.values()),
            "direct_additions": direct_additions,
            "context2_keys": len(context2),
            "context2_entries": sum(
                len(value) for value in context2.values()
            ),
            "context2_additions": context2_additions,
        },
    }


def _unpack_counts(
    values: Mapping[tuple[str, ...], Sequence[Sequence[object]]],
) -> dict[tuple[str, ...], Counter[str]]:
    return {
        key: Counter(
            {
                str(entry[0]): int(entry[1])
                for entry in entries
                if len(entry) >= 2 and int(entry[1]) > 0
            }
        )
        for key, entries in values.items()
    }


def _pack_counts(
    values: Mapping[tuple[str, ...], Counter[str]],
) -> dict[tuple[str, ...], list[tuple[str, int, int]]]:
    return {
        key: [
            (term, count, 2)
            for term, count in sorted(
                counts.items(), key=lambda value: (-value[1], value[0])
            )
        ]
        for key, counts in values.items()
        if counts
    }


def merge_inventory_counts(
    inventory: Mapping[str, object],
    token_rows: Sequence[Sequence[str]],
) -> dict[str, object]:
    """Merge tokenized ATEC rows into a copy of the R9 bank inventory."""

    direct = _unpack_counts(inventory["direct"])
    context2 = _unpack_counts(inventory["context2"])
    positions = 0
    for tokens in token_rows:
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
    return {
        "schema": INVENTORY_SCHEMA,
        "domain": "bank-query",
        "span": 2,
        "direct": _pack_counts(direct),
        "context2": _pack_counts(context2),
        "atec_positions": positions,
    }


def _evidence(path: Path) -> dict[str, object]:
    return {
        "path": str(path.resolve()),
        "bytes": path.stat().st_size,
        "sha256": sha256_file(path),
    }


def build_train_inventory(
    lock_path: Path,
    output: Path,
) -> dict[str, object]:
    """Build the full unique BQ+ATEC train union without reading validation/test."""

    if output.exists():
        raise FileExistsError(f"R10 train inventory already exists: {output}")
    lock = load_protocol_lock(lock_path)
    root = lock_path.resolve().parents[2]
    sources = lock["sources"]
    assert isinstance(sources, Mapping)
    atec = sources["atec"]
    bq = sources["bq_train_union"]
    assert isinstance(atec, Mapping) and isinstance(bq, Mapping)
    atec_train = atec["train"]
    assert isinstance(atec_train, Mapping)
    atec_train_path = locked_path(root, atec_train)
    bq_inventory_path = locked_path(root, bq["inventory"])
    bq_tokens_path = locked_path(root, bq["train_tokens"])
    bq_fingerprints_path = locked_path(root, bq["train_fingerprints"])
    locked_path(root, bq["train_manifest"])

    bq_inventory = _load_r9_inventory(bq_inventory_path)
    bq_fingerprints = bq_fingerprints_path.read_text(
        encoding="ascii"
    ).splitlines()
    bq_token_lines = bq_tokens_path.read_text(encoding="utf-8").splitlines()
    if len(bq_fingerprints) != len(bq_token_lines):
        raise ValueError("R9 BQ token/fingerprint rows are not aligned")
    bq_fingerprint_set = set(bq_fingerprints)
    seen = set(bq_fingerprint_set)
    if len(seen) != len(bq_fingerprints):
        raise ValueError("R9 BQ fingerprints are not unique")

    duplicate_atec = overlap_bq = rejected_atec = 0
    atec_token_rows: list[list[str]] = []
    atec_fingerprints: list[str] = []
    fields = [str(value) for value in atec["fields"]]
    for _, raw in iter_parquet_texts(atec_train_path, fields):
        clean = _clean_text(raw)
        if clean is None:
            rejected_atec += 1
            continue
        fingerprint = text_fingerprint(clean)
        if fingerprint in seen:
            if fingerprint in bq_fingerprint_set:
                overlap_bq += 1
            else:
                duplicate_atec += 1
            continue
        tokens = _tokenize(clean)
        if len(tokens) < 2:
            rejected_atec += 1
            continue
        seen.add(fingerprint)
        atec_fingerprints.append(fingerprint)
        atec_token_rows.append(tokens)

    merged = merge_inventory_counts(bq_inventory, atec_token_rows)
    output.mkdir(parents=True)
    inventory_path = output / "inventory.bin"
    with inventory_path.open("wb") as sink:
        pickle.dump(merged, sink, protocol=5)

    atec_tokens_path = output / "atec-train.tokens.txt"
    atec_fingerprints_path = output / "atec-train.text-sha256.txt"
    union_tokens_path = output / "train-union.tokens.txt"
    union_fingerprints_path = output / "train-union.text-sha256.txt"
    with atec_tokens_path.open("w", encoding="utf-8", newline="\n") as sink:
        for tokens in atec_token_rows:
            sink.write(" ".join(tokens) + "\n")
    with atec_fingerprints_path.open(
        "w", encoding="ascii", newline="\n"
    ) as sink:
        for fingerprint in atec_fingerprints:
            sink.write(fingerprint + "\n")
    with union_tokens_path.open("wb") as sink:
        with bq_tokens_path.open("rb") as source:
            shutil.copyfileobj(source, sink)
        if bq_tokens_path.stat().st_size:
            with bq_tokens_path.open("rb") as source:
                source.seek(-1, 2)
                if source.read(1) != b"\n":
                    sink.write(b"\n")
        with atec_tokens_path.open("rb") as source:
            shutil.copyfileobj(source, sink)
    with union_fingerprints_path.open(
        "w", encoding="ascii", newline="\n"
    ) as sink:
        for fingerprint in bq_fingerprints:
            sink.write(fingerprint + "\n")
        for fingerprint in atec_fingerprints:
            sink.write(fingerprint + "\n")

    direct = merged["direct"]
    context2 = merged["context2"]
    report = {
        "schema": MANIFEST_SCHEMA,
        "milestone": "M0.8/Q1.5-R10-02",
        "train_only": True,
        "full_unique_train_texts": True,
        "training_position_cap": None,
        "validation_read": False,
        "test_read": False,
        "training_execution": {
            "cloud_primary": True,
            "cloud_budget_usd": 20.0,
            "local_cuda_fallback": True,
        },
        "source_lock": _evidence(lock_path),
        "sources": {
            "bq_inventory": _evidence(bq_inventory_path),
            "bq_tokens": _evidence(bq_tokens_path),
            "bq_fingerprints": _evidence(bq_fingerprints_path),
            "atec_train": _evidence(atec_train_path),
        },
        "bq_sentences": len(bq_token_lines),
        "atec_sentences": len(atec_token_rows),
        "union_sentences": len(bq_token_lines) + len(atec_token_rows),
        "atec_positions": int(merged["atec_positions"]),
        "atec_bq_exact_text_overlap_dropped": overlap_bq,
        "atec_duplicate_texts_dropped": duplicate_atec,
        "atec_rejected_texts": rejected_atec,
        "direct_keys": len(direct),
        "direct_entries": sum(len(value) for value in direct.values()),
        "context2_keys": len(context2),
        "context2_entries": sum(len(value) for value in context2.values()),
        "outputs": {
            "inventory": _evidence(inventory_path),
            "atec_tokens": _evidence(atec_tokens_path),
            "atec_fingerprints": _evidence(atec_fingerprints_path),
            "union_tokens": _evidence(union_tokens_path),
            "union_fingerprints": _evidence(union_fingerprints_path),
        },
    }
    manifest_path = output / "manifest.json"
    manifest_path.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


def _verified_output(
    manifest: Mapping[str, object], name: str
) -> Path:
    outputs = manifest.get("outputs")
    if not isinstance(outputs, Mapping):
        raise ValueError("R10 train manifest has no outputs")
    evidence = outputs.get(name)
    if not isinstance(evidence, Mapping):
        raise ValueError(f"R10 train manifest has no {name} output")
    path = Path(str(evidence["path"]))
    if (
        path.stat().st_size != int(evidence["bytes"])
        or sha256_file(path) != str(evidence["sha256"])
    ):
        raise ValueError(f"R10 train output changed: {path}")
    return path


def seal_validation_cases(
    lock_path: Path,
    train_manifest_path: Path,
    output: Path,
) -> dict[str, object]:
    """Seal candidate-independent ATEC validation without reading ATEC test."""

    if output.exists():
        raise FileExistsError(
            f"R10 validation output already exists: {output}"
        )
    lock = load_protocol_lock(lock_path)
    root = lock_path.resolve().parents[2]
    atec = lock["sources"]["atec"]
    assert isinstance(atec, Mapping)
    validation = atec["validation"]
    assert isinstance(validation, Mapping)
    validation_path = locked_path(root, validation)

    train_manifest = json.loads(
        train_manifest_path.read_text(encoding="utf-8")
    )
    if (
        train_manifest.get("schema") != MANIFEST_SCHEMA
        or train_manifest.get("validation_read") is not False
        or train_manifest.get("test_read") is not False
        or train_manifest.get("full_unique_train_texts") is not True
        or train_manifest.get("training_position_cap") is not None
    ):
        raise ValueError("R10 full train inventory was not frozen correctly")
    fingerprints_path = _verified_output(
        train_manifest, "union_fingerprints"
    )
    train_fingerprints = set(
        fingerprints_path.read_text(encoding="ascii").splitlines()
    )

    preparation = lock["data_preparation"]
    assert isinstance(preparation, Mapping)
    seed = str(preparation["validation_seed"])
    maximum_cases = int(preparation["validation_cases"])
    minimum_context = int(preparation["minimum_context_tokens"])
    fields = [str(value) for value in atec["fields"]]
    document_limit = max(1000, maximum_cases)
    documents: list[tuple[int, str, str]] = []
    seen_validation: set[str] = set()
    overlap = duplicate = rejected = 0
    for identity, raw in iter_parquet_texts(validation_path, fields):
        clean = _clean_text(raw)
        if clean is None:
            rejected += 1
            continue
        fingerprint = text_fingerprint(clean)
        if fingerprint in train_fingerprints:
            overlap += 1
            continue
        if fingerprint in seen_validation:
            duplicate += 1
            continue
        seen_validation.add(fingerprint)
        priority = _case_priority(f"{seed}:document", identity)
        item = (-priority, identity, clean)
        if len(documents) < document_limit:
            heapq.heappush(documents, item)
        elif priority < -documents[0][0]:
            heapq.heapreplace(documents, item)

    heap: list[tuple[int, str, str, dict[str, object]]] = []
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
                    source_id="atec-financial-validation",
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
                item = (-priority, str(row["case_id"]), semantic, row)
                if len(heap) < maximum_cases:
                    heapq.heappush(heap, item)
                    seen_semantics.add(semantic)
                elif priority < -heap[0][0]:
                    removed = heapq.heapreplace(heap, item)
                    seen_semantics.discard(removed[2])
                    seen_semantics.add(semantic)
    cases = [
        item[3]
        for item in sorted(heap, key=lambda item: (-item[0], item[1]))
    ]
    if len(cases) != maximum_cases:
        raise ValueError(
            f"R10 validation only produced {len(cases)} disjoint cases"
        )
    for row in cases:
        row["case_id"] = str(row["case_id"]).replace("R5F-", "R10V-", 1)
        row["split"] = "r10-validation"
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
        "schema": VALIDATION_SCHEMA,
        "milestone": "M0.8/Q1.5-R10-03",
        "candidate_independent": True,
        "used_for_training": False,
        "test_read": False,
        "test_open_count": 0,
        "train_validation_exact_text_overlap_dropped": overlap,
        "duplicate_validation_texts_dropped": duplicate,
        "rejected_validation_texts": rejected,
        "cases": len(cases),
        "eligible": {
            span: sum(row["gold"][span] is not None for row in cases)
            for span in ("one", "two", "three")
        },
        "output": _evidence(cases_path),
        "source": _evidence(validation_path),
        "train_manifest": _evidence(train_manifest_path),
    }
    (output / "manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


def seal_test_cases(
    lock_path: Path,
    train_manifest_path: Path,
    validation_manifest_path: Path,
    selection_path: Path,
    output: Path,
) -> dict[str, object]:
    """Open ATEC test once after validation selection and seal derived cases."""

    if output.exists():
        raise FileExistsError(f"R10 test output already exists: {output}")
    lock = load_protocol_lock(lock_path)
    selection = json.loads(selection_path.read_text(encoding="utf-8"))
    if (
        selection.get("schema")
        != "cnime-nextword-r10-validation-selection-v1"
        or selection.get("status") != "selected_for_one_shot_atec_test"
        or selection.get("configuration_locked") is not True
        or selection.get("atec_test_read") is not False
    ):
        raise ValueError("R10 validation selection does not authorize test")
    train_manifest = json.loads(
        train_manifest_path.read_text(encoding="utf-8")
    )
    if (
        train_manifest.get("schema") != MANIFEST_SCHEMA
        or train_manifest.get("test_read") is not False
        or train_manifest.get("training_position_cap") is not None
    ):
        raise ValueError("R10 train evidence does not authorize test")
    validation_manifest = json.loads(
        validation_manifest_path.read_text(encoding="utf-8")
    )
    if (
        validation_manifest.get("schema") != VALIDATION_SCHEMA
        or validation_manifest.get("test_read") is not False
        or validation_manifest.get("test_open_count") != 0
    ):
        raise ValueError("R10 validation evidence does not authorize test")

    root = lock_path.resolve().parents[2]
    atec = lock["sources"]["atec"]
    assert isinstance(atec, Mapping)
    test = atec["test_prohibition"]
    validation = atec["validation"]
    assert isinstance(test, Mapping) and isinstance(validation, Mapping)
    test_path = locked_path(root, test)
    validation_path = locked_path(root, validation)
    train_fingerprints = set(
        _verified_output(
            train_manifest, "union_fingerprints"
        ).read_text(encoding="ascii").splitlines()
    )
    fields = [str(value) for value in atec["fields"]]
    validation_fingerprints = set()
    for _, raw in iter_parquet_texts(validation_path, fields):
        clean = _clean_text(raw)
        if clean is not None:
            validation_fingerprints.add(text_fingerprint(clean))

    preparation = lock["data_preparation"]
    assert isinstance(preparation, Mapping)
    seed = str(preparation["test_seed"])
    maximum_cases = int(preparation["test_cases"])
    minimum_context = int(preparation["minimum_context_tokens"])
    document_limit = max(1000, maximum_cases)
    documents: list[tuple[int, str, str]] = []
    seen_test: set[str] = set()
    train_overlap = validation_overlap = duplicate = rejected = 0
    for identity, raw in iter_parquet_texts(test_path, fields):
        clean = _clean_text(raw)
        if clean is None:
            rejected += 1
            continue
        fingerprint = text_fingerprint(clean)
        if fingerprint in train_fingerprints:
            train_overlap += 1
            continue
        if fingerprint in validation_fingerprints:
            validation_overlap += 1
            continue
        if fingerprint in seen_test:
            duplicate += 1
            continue
        seen_test.add(fingerprint)
        priority = _case_priority(f"{seed}:document", identity)
        item = (-priority, identity, clean)
        if len(documents) < document_limit:
            heapq.heappush(documents, item)
        elif priority < -documents[0][0]:
            heapq.heapreplace(documents, item)

    heap: list[tuple[int, str, str, dict[str, object]]] = []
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
                    source_id="atec-financial-test",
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
                item = (-priority, str(row["case_id"]), semantic, row)
                if len(heap) < maximum_cases:
                    heapq.heappush(heap, item)
                    seen_semantics.add(semantic)
                elif priority < -heap[0][0]:
                    removed = heapq.heapreplace(heap, item)
                    seen_semantics.discard(removed[2])
                    seen_semantics.add(semantic)
    cases = [
        item[3]
        for item in sorted(heap, key=lambda item: (-item[0], item[1]))
    ]
    if len(cases) != maximum_cases:
        raise ValueError(
            f"R10 test only produced {len(cases)} disjoint cases"
        )
    for row in cases:
        row["case_id"] = str(row["case_id"]).replace("R5F-", "R10T-", 1)
        row["split"] = "r10-test"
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
        "schema": "cnime-nextword-r10-atec-test-seal-v1",
        "milestone": "M0.8/Q1.5-R10-10",
        "candidate_independent": True,
        "used_for_training_or_selection": False,
        "test_open_count": 1,
        "maximum_test_opens": 1,
        "configuration_locked_before_open": True,
        "train_test_exact_text_overlap_dropped": train_overlap,
        "validation_test_exact_text_overlap_dropped": validation_overlap,
        "duplicate_test_texts_dropped": duplicate,
        "rejected_test_texts": rejected,
        "cases": len(cases),
        "eligible": {
            span: sum(row["gold"][span] is not None for row in cases)
            for span in ("one", "two", "three")
        },
        "output": _evidence(cases_path),
        "source": _evidence(test_path),
        "selection": _evidence(selection_path),
        "train_manifest": _evidence(train_manifest_path),
        "validation_manifest": _evidence(validation_manifest_path),
    }
    (output / "manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report
