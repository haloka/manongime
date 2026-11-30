"""Multi-source one-shot sealing and access control for Q1.5 R12."""

from __future__ import annotations

import hashlib
import heapq
import json
from collections import Counter
from collections.abc import Iterator, Mapping, Sequence
from datetime import datetime, timezone
from pathlib import Path

from .r5_frozen import (
    BOUNDARY_RE,
    _case_priority,
    _case_row,
    _clean_text,
    _tokenize,
    sha256_file,
)


PROTOCOL_SCHEMA = "cnime-nextword-r12-total-frozen-protocol-lock-v1"
SOURCE_LOCK_SCHEMA = "cnime-nextword-r12-multisource-lock-v1"
MANIFEST_SCHEMA = "cnime-nextword-r12-total-frozen-seal-v1"
GATE_SCHEMA = "cnime-nextword-r12-total-frozen-unlock-gate-v1"
OPEN_RECEIPT_SCHEMA = "cnime-nextword-r12-total-frozen-open-receipt-v1"
EXPECTED_DOMAINS = {
    "conversation",
    "encyclopedia",
    "office-governance",
    "public-current",
    "technical-scholarly",
    "bank-query",
}


def _read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def git_blob_sha1(path: Path) -> str:
    """Return the Git object id for a regular file payload."""

    size = path.stat().st_size
    digest = hashlib.sha1(usedforsecurity=False)
    digest.update(f"blob {size}\0".encode())
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def semantic_fingerprint(row: Mapping[str, object]) -> str:
    """Identify a context/gold case independently of source and domain."""

    gold = row.get("gold")
    if not isinstance(gold, Mapping):
        raise ValueError("R12 case is missing a gold mapping")
    return hashlib.sha256(
        (
            f"{row.get('context', '')}\0"
            f"{json.dumps(gold, ensure_ascii=False, sort_keys=True)}"
        ).encode()
    ).hexdigest()


def tokenized_text_fingerprint(tokens: Sequence[str] | str) -> str:
    value = tokens if isinstance(tokens, str) else " ".join(tokens)
    return hashlib.sha256(value.strip().encode()).hexdigest()


def _verify_locked_file(
    path: Path, evidence: Mapping[str, object], *, label: str
) -> None:
    if not path.is_file():
        raise FileNotFoundError(f"{label} is missing: {path}")
    expected_bytes = evidence.get("bytes")
    if expected_bytes is not None and path.stat().st_size != int(
        expected_bytes
    ):
        raise ValueError(f"{label} byte size changed: {path}")
    expected_sha256 = evidence.get("sha256")
    if expected_sha256 is not None and sha256_file(path) != str(
        expected_sha256
    ):
        raise ValueError(f"{label} SHA-256 changed: {path}")
    expected_blob = evidence.get("git_blob_sha1")
    if expected_blob is not None and git_blob_sha1(path) != str(expected_blob):
        raise ValueError(f"{label} Git blob id changed: {path}")


def load_protocol(path: Path, *, project_root: Path) -> dict[str, object]:
    value = _read_json(path)
    if (
        value.get("schema") != PROTOCOL_SCHEMA
        or value.get(
            "created_before_local_r12_source_payload_download_or_parse"
        )
        is not True
    ):
        raise ValueError("invalid R12 total-frozen protocol lock")
    closure_evidence = value.get("r11_unlock")
    if not isinstance(closure_evidence, Mapping):
        raise ValueError("R12 protocol has no R11 unlock evidence")
    closure_ref = closure_evidence.get("closure")
    if not isinstance(closure_ref, Mapping):
        raise ValueError("R12 protocol has no R11 closure")
    closure_path = project_root / str(closure_ref["path"])
    _verify_locked_file(closure_path, closure_ref, label="R11 closure")
    closure = _read_json(closure_path)
    if (
        closure.get("status") != closure_ref.get("required_status")
        or closure.get("r12_unlocked")
        is not closure_ref.get("required_r12_unlocked")
        or closure.get("frozen_test_read")
        is not closure_ref.get("required_frozen_test_read")
    ):
        raise PermissionError("R11 closure no longer unlocks R12")

    runtime = value.get("locked_runtime")
    if not isinstance(runtime, Mapping):
        raise ValueError("R12 locked runtime is missing")
    file_refs: list[tuple[str, Mapping[str, object]]] = []
    for name in (
        "phrase_index",
        "r10_ranker",
        "r11_ranker",
        "r11_fusion_calibration",
    ):
        reference = runtime.get(name)
        if not isinstance(reference, Mapping):
            raise ValueError(f"R12 runtime reference is missing: {name}")
        file_refs.append((name, reference))
    teacher = runtime.get("candidate_teacher")
    if not isinstance(teacher, Mapping):
        raise ValueError("R12 candidate teacher is missing")
    for name in ("model", "config", "domains", "vocabulary"):
        reference = teacher.get(name)
        if not isinstance(reference, Mapping):
            raise ValueError(f"R12 candidate asset is missing: {name}")
        file_refs.append((f"candidate_teacher.{name}", reference))
    for name, reference in file_refs:
        _verify_locked_file(
            project_root / str(reference["path"]),
            reference,
            label=f"R12 locked {name}",
        )
    return value


def load_source_lock(
    path: Path, *, protocol: Mapping[str, object]
) -> dict[str, object]:
    value = _read_json(path)
    if (
        value.get("schema") != SOURCE_LOCK_SCHEMA
        or value.get(
            "source_repositories_revisions_and_files_locked_before_local_payload_download_or_parse"
        )
        is not True
        or value.get(
            "schema_adapters_finalized_after_schema_only_probe_before_case_sampling_or_model_evaluation"
        )
        is not True
        or value.get(
            "source_family_independent_of_all_blacklisted_families"
        )
        is not True
    ):
        raise ValueError("invalid R12 multi-source lock")
    sources = value.get("sources")
    if not isinstance(sources, list) or len(sources) != 6:
        raise ValueError("R12 must lock exactly six source families")
    domains = {str(source.get("domain")) for source in sources}
    families = {str(source.get("source_family")) for source in sources}
    if domains != EXPECTED_DOMAINS or len(families) != 6:
        raise ValueError("R12 source domains or families are incomplete")
    if any(
        not isinstance(source, Mapping)
        or source.get("same_source_family_as_any_blacklisted_source")
        is not False
        for source in sources
    ):
        raise ValueError("R12 contains a blacklisted source family")
    source_selection = value.get("selection")
    protocol_selection = protocol.get("selection")
    if not isinstance(source_selection, Mapping) or not isinstance(
        protocol_selection, Mapping
    ):
        raise ValueError("R12 sampling locks are missing")
    shared_selection_fields = (
        "seed",
        "cases_per_domain",
        "total_cases",
        "oversample_factor",
        "minimum_context_tokens",
        "maximum_context_tokens",
        "candidate_independent",
    )
    if any(
        source_selection.get(name) != protocol_selection.get(name)
        for name in shared_selection_fields
    ):
        raise ValueError("R12 source and protocol sampling locks differ")
    return value


def _string_values(value: object) -> Iterator[str]:
    if isinstance(value, str):
        yield value
    elif isinstance(value, Sequence) and not isinstance(
        value, (str, bytes, bytearray)
    ):
        for nested in value:
            yield from _string_values(nested)


def iter_source_texts(
    path: Path, source: Mapping[str, object]
) -> Iterator[tuple[str, str]]:
    """Yield stable source identities without consulting any model."""

    adapter = str(source["adapter"])
    fields = [str(field) for field in source.get("fields", ())]
    if not fields:
        raise ValueError(f"{source['source_id']}: no source text fields")
    if adapter == "parquet-fields":
        import pyarrow.parquet as parquet

        archive = parquet.ParquetFile(path)
        missing = set(fields) - set(archive.schema_arrow.names)
        if missing:
            raise ValueError(
                f"{path}: missing locked fields: {sorted(missing)}"
            )
        mode = str(source.get("field_mode", "all"))
        row_offset = 0
        for row_group in range(archive.metadata.num_row_groups):
            table = archive.read_row_group(row_group, columns=fields)
            columns = {
                field: table.column(field).to_pylist() for field in fields
            }
            for row_index in range(table.num_rows):
                yielded = False
                for field in fields:
                    for text_index, text in enumerate(
                        _string_values(columns[field][row_index])
                    ):
                        yield (
                            f"{source['source_id']}:{row_offset + row_index}:"
                            f"{field}:{text_index}",
                            text,
                        )
                        yielded = True
                    if yielded and mode == "first-existing":
                        break
            row_offset += table.num_rows
        if row_offset < int(source.get("expected_min_rows", 0)):
            raise ValueError(f"{path}: fewer rows than the R12 source lock")
        return
    if adapter == "jsonl-first-existing-field":
        rows = 0
        with path.open(encoding="utf-8") as payload:
            for row_index, raw in enumerate(payload):
                if not raw.strip():
                    continue
                row = json.loads(raw)
                if not isinstance(row, Mapping):
                    raise ValueError(
                        f"{path}:{row_index + 1}: expected JSON object"
                    )
                rows += 1
                for field in fields:
                    values = list(_string_values(row.get(field)))
                    if not values:
                        continue
                    for text_index, text in enumerate(values):
                        yield (
                            f"{source['source_id']}:{row_index}:"
                            f"{field}:{text_index}",
                            text,
                        )
                    break
        if rows < int(source.get("expected_min_rows", 0)):
            raise ValueError(f"{path}: fewer rows than the R12 source lock")
        return
    if adapter == "jsonl-message-content":
        message_field = fields[0]
        message_index = int(source.get("message_index", 0))
        content_field = str(source.get("content_field", "content"))
        text_field = str(source.get("text_field", "text"))
        rows = 0
        with path.open(encoding="utf-8") as payload:
            for row_index, raw in enumerate(payload):
                if not raw.strip():
                    continue
                row = json.loads(raw)
                if not isinstance(row, Mapping):
                    raise ValueError(
                        f"{path}:{row_index + 1}: expected JSON object"
                    )
                rows += 1
                messages = row.get(message_field)
                if (
                    not isinstance(messages, Sequence)
                    or isinstance(messages, (str, bytes, bytearray))
                    or not 0 <= message_index < len(messages)
                    or not isinstance(messages[message_index], Mapping)
                ):
                    continue
                content = messages[message_index].get(content_field)
                if not isinstance(content, Sequence) or isinstance(
                    content, (str, bytes, bytearray)
                ):
                    continue
                for content_index, item in enumerate(content):
                    if not isinstance(item, Mapping):
                        continue
                    text = item.get(text_field)
                    if isinstance(text, str):
                        yield (
                            f"{source['source_id']}:{row_index}:"
                            f"{message_field}:{message_index}:"
                            f"{content_index}:{text_field}",
                            text,
                        )
        if rows < int(source.get("expected_min_rows", 0)):
            raise ValueError(f"{path}: fewer rows than the R12 source lock")
        return
    raise ValueError(f"unsupported R12 source adapter: {adapter}")


def _r12_case(
    *,
    identity: str,
    domain: str,
    source_id: str,
    source_family: str,
    tokens: Sequence[str],
    position: int,
) -> dict[str, object]:
    row = _case_row(
        identity=identity,
        domain=domain,
        source_id=source_id,
        tokens=tokens,
        position=position,
    )
    row["case_id"] = str(row["case_id"]).replace("R5F-", "R12F-", 1)
    row["split"] = "r12-frozen"
    row["source_family"] = source_family
    row["source_document_hash"] = hashlib.sha256(
        identity.rsplit(":", 2)[0].encode()
    ).hexdigest()
    row["segment_token_sha256"] = tokenized_text_fingerprint(tokens)
    return row


def sample_source_pool(
    source_path: Path,
    source: Mapping[str, object],
    *,
    seed: str,
    maximum_cases: int,
    minimum_context_tokens: int,
) -> list[dict[str, object]]:
    if maximum_cases <= 0 or not 0 <= minimum_context_tokens <= 4:
        raise ValueError("invalid R12 source sampling bounds")
    domain = str(source["domain"])
    source_id = str(source["source_id"])
    source_family = str(source["source_family"])
    document_limit = max(4096, maximum_cases)
    documents: list[tuple[int, str, str]] = []
    for identity, raw_text in iter_source_texts(source_path, source):
        priority = _case_priority(f"{seed}:document", identity)
        item = (-priority, identity, raw_text)
        if len(documents) < document_limit:
            heapq.heappush(documents, item)
        elif priority < -documents[0][0]:
            heapq.heapreplace(documents, item)

    heap: list[tuple[int, str, dict[str, object]]] = []
    seen: set[str] = set()
    for _, identity, raw_text in sorted(
        documents, key=lambda item: (-item[0], item[1])
    ):
        for segment_index, raw_segment in enumerate(BOUNDARY_RE.split(raw_text)):
            clean = _clean_text(raw_segment)
            if clean is None:
                continue
            tokens = _tokenize(clean)
            for position in range(minimum_context_tokens, len(tokens)):
                if position + 1 >= len(tokens):
                    continue
                row_identity = f"{identity}:{segment_index}:{position}"
                row = _r12_case(
                    identity=row_identity,
                    domain=domain,
                    source_id=source_id,
                    source_family=source_family,
                    tokens=tokens,
                    position=position,
                )
                semantic = semantic_fingerprint(row)
                if semantic in seen:
                    continue
                priority = _case_priority(seed, row_identity)
                item = (-priority, str(row["case_id"]), row)
                if len(heap) < maximum_cases:
                    heapq.heappush(heap, item)
                    seen.add(semantic)
                elif priority < -heap[0][0]:
                    removed = heapq.heapreplace(heap, item)
                    seen.discard(semantic_fingerprint(removed[2]))
                    seen.add(semantic)
    return [
        item[2]
        for item in sorted(heap, key=lambda item: (-item[0], item[1]))
    ]


def _load_semantics(path: Path) -> set[str]:
    result: set[str] = set()
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            row = json.loads(raw)
            if not isinstance(row, Mapping):
                raise ValueError(f"{path}:{line_number}: expected JSON object")
            result.add(semantic_fingerprint(row))
    return result


def _prior_semantics(
    protocol: Mapping[str, object], *, project_root: Path
) -> tuple[set[str], list[dict[str, object]]]:
    blocked: set[str] = set()
    evidence: list[dict[str, object]] = []
    direct = protocol.get("semantic_case_exclusions")
    if not isinstance(direct, list):
        raise ValueError("R12 semantic exclusions are missing")
    for reference in direct:
        if not isinstance(reference, Mapping):
            raise ValueError("invalid R12 semantic exclusion")
        path = project_root / str(reference["path"])
        _verify_locked_file(path, reference, label=str(reference["scope"]))
        before = len(blocked)
        blocked.update(_load_semantics(path))
        evidence.append(
            {
                "scope": reference["scope"],
                "path": str(path.resolve()),
                "sha256": sha256_file(path),
                "unique_semantics_added": len(blocked) - before,
            }
        )

    prior = protocol.get("prior_frozen_and_test_exclusions")
    if not isinstance(prior, list):
        raise ValueError("R12 prior frozen exclusions are missing")
    for reference in prior:
        if not isinstance(reference, Mapping):
            raise ValueError("invalid prior frozen exclusion")
        manifest_path = project_root / str(reference["manifest_path"])
        if sha256_file(manifest_path) != str(reference["manifest_sha256"]):
            raise ValueError(
                f"{reference['milestone']} manifest hash changed"
            )
        manifest = _read_json(manifest_path)
        cases_path_value = reference.get("cases_path")
        if cases_path_value is None:
            cases = manifest.get("cases")
            if not isinstance(cases, Mapping):
                raise ValueError("prior frozen manifest has no cases")
            cases_path = Path(str(cases["path"]))
        else:
            cases_path = project_root / str(cases_path_value)
        if sha256_file(cases_path) != str(reference["cases_sha256"]):
            raise ValueError(f"{reference['milestone']} cases hash changed")
        before = len(blocked)
        blocked.update(_load_semantics(cases_path))
        evidence.append(
            {
                "scope": reference["milestone"],
                "path": str(cases_path.resolve()),
                "sha256": sha256_file(cases_path),
                "unique_semantics_added": len(blocked) - before,
            }
        )
    return blocked, evidence


def _blocked_tokenized_texts(
    protocol: Mapping[str, object],
    candidate_hashes: set[str],
    *,
    project_root: Path,
) -> tuple[set[str], list[dict[str, object]]]:
    blocked: set[str] = set()
    evidence: list[dict[str, object]] = []
    references = protocol.get("tokenized_text_exclusions")
    if not isinstance(references, list):
        raise ValueError("R12 tokenized text exclusions are missing")
    for reference in references:
        if not isinstance(reference, Mapping):
            raise ValueError("invalid R12 tokenized text exclusion")
        path = project_root / str(reference["path"])
        _verify_locked_file(path, reference, label=str(reference["scope"]))
        matches = 0
        with path.open(encoding="utf-8") as source:
            for raw in source:
                fingerprint = tokenized_text_fingerprint(raw)
                if fingerprint in candidate_hashes:
                    if fingerprint not in blocked:
                        matches += 1
                    blocked.add(fingerprint)
        evidence.append(
            {
                "scope": reference["scope"],
                "path": str(path.resolve()),
                "sha256": sha256_file(path),
                "matching_candidate_texts": matches,
            }
        )
    return blocked, evidence


def seal_total_frozen(
    protocol_path: Path,
    source_lock_path: Path,
    source_root: Path,
    output: Path,
    *,
    project_root: Path,
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"R12 frozen output already exists: {output}")
    protocol = load_protocol(protocol_path, project_root=project_root)
    source_lock = load_source_lock(source_lock_path, protocol=protocol)
    selection = protocol["selection"]
    assert isinstance(selection, Mapping)
    quota = int(selection["cases_per_domain"])
    oversample = int(selection["oversample_factor"])
    maximum_pool = quota * oversample
    seed = str(selection["seed"])
    minimum_context = int(selection["minimum_context_tokens"])

    pools: dict[str, list[dict[str, object]]] = {}
    source_evidence: list[dict[str, object]] = []
    for source in source_lock["sources"]:
        assert isinstance(source, Mapping)
        source_path = source_root / str(source["local_path"])
        _verify_locked_file(
            source_path, source, label=f"R12 source {source['source_id']}"
        )
        pool = sample_source_pool(
            source_path,
            source,
            seed=seed,
            maximum_cases=maximum_pool,
            minimum_context_tokens=minimum_context,
        )
        if len(pool) < quota:
            raise ValueError(
                f"{source['source_id']}: only {len(pool)} R12 cases"
            )
        domain = str(source["domain"])
        pools[domain] = pool
        source_evidence.append(
            {
                "source_id": source["source_id"],
                "source_family": source["source_family"],
                "domain": domain,
                "repository": source["repository"],
                "revision": source["revision"],
                "source_path": source["path"],
                "local_path": str(source_path.resolve()),
                "bytes": source_path.stat().st_size,
                "sha256": sha256_file(source_path),
                "git_blob_sha1": git_blob_sha1(source_path),
                "candidate_pool": len(pool),
            }
        )

    prior_semantics, semantic_evidence = _prior_semantics(
        protocol, project_root=project_root
    )
    candidate_hashes = {
        str(row["segment_token_sha256"])
        for pool in pools.values()
        for row in pool
    }
    blocked_texts, text_evidence = _blocked_tokenized_texts(
        protocol, candidate_hashes, project_root=project_root
    )

    selected: list[dict[str, object]] = []
    selected_semantics: set[str] = set()
    selected_texts: set[str] = set()
    rejection_counts: Counter[str] = Counter()
    per_domain: dict[str, dict[str, int]] = {}
    for domain in sorted(EXPECTED_DOMAINS):
        domain_rows: list[dict[str, object]] = []
        for row in pools[domain]:
            semantic = semantic_fingerprint(row)
            text_hash = str(row["segment_token_sha256"])
            if semantic in prior_semantics:
                rejection_counts["prior_semantic_overlap"] += 1
                continue
            if text_hash in blocked_texts:
                rejection_counts["prior_tokenized_text_overlap"] += 1
                continue
            if semantic in selected_semantics:
                rejection_counts["r12_semantic_duplicate"] += 1
                continue
            domain_rows.append(row)
            selected_semantics.add(semantic)
            selected_texts.add(text_hash)
            if len(domain_rows) == quota:
                break
        if len(domain_rows) != quota:
            raise ValueError(
                f"{domain}: only {len(domain_rows)} disjoint R12 cases"
            )
        per_domain[domain] = {
            "pool": len(pools[domain]),
            "selected": len(domain_rows),
        }
        selected.extend(domain_rows)

    expected_total = int(selection["total_cases"])
    if len(selected) != expected_total:
        raise ValueError(
            f"R12 selected {len(selected)} cases, expected {expected_total}"
        )
    selected.sort(key=lambda row: str(row["case_id"]))
    output.mkdir(parents=True)
    cases_path = output / "cases.sealed.jsonl"
    with cases_path.open("w", encoding="utf-8", newline="\n") as sink:
        for row in selected:
            sink.write(
                json.dumps(row, ensure_ascii=False, separators=(",", ":"))
                + "\n"
            )

    manifest = {
        "schema": MANIFEST_SCHEMA,
        "milestone": "M0.8/Q1.5-R12-02",
        "created_at_utc": datetime.now(timezone.utc).isoformat(),
        "access_state": "sealed",
        "opened_count": 0,
        "candidate_independent": True,
        "multisource": True,
        "different_source_families": True,
        "used_for_training": False,
        "used_for_selection": False,
        "used_for_calibration": False,
        "configuration_locked_before_source_open": True,
        "protocol_lock": {
            "path": str(protocol_path.resolve()),
            "sha256": sha256_file(protocol_path),
        },
        "source_lock": {
            "path": str(source_lock_path.resolve()),
            "sha256": sha256_file(source_lock_path),
        },
        "sources": source_evidence,
        "selection": dict(selection),
        "exclusions": {
            "prior_semantics": len(prior_semantics),
            "blocked_tokenized_texts": len(blocked_texts),
            "rejections": dict(sorted(rejection_counts.items())),
            "semantic_evidence": semantic_evidence,
            "tokenized_text_evidence": text_evidence,
            "final_prior_semantic_overlap": 0,
            "final_prior_tokenized_text_overlap": 0,
            "final_internal_semantic_duplicates": 0,
            "selected_unique_tokenized_texts": len(selected_texts),
            "selected_repeated_positions_within_tokenized_text": (
                len(selected) - len(selected_texts)
            ),
        },
        "per_domain": per_domain,
        "cases": {
            "path": str(cases_path.resolve()),
            "bytes": cases_path.stat().st_size,
            "sha256": sha256_file(cases_path),
            "count": len(selected),
            "domains": dict(
                sorted(Counter(str(row["domain"]) for row in selected).items())
            ),
            "eligible": {
                span: sum(row["gold"][span] is not None for row in selected)
                for span in ("one", "two", "three")
            },
        },
        "unlock_protocol": {
            "gate_schema": GATE_SCHEMA,
            "maximum_opens": 1,
            "configuration_locked": True,
            "no_tuning_after_open": True,
        },
    }
    manifest_path = output / "seal.manifest.json"
    manifest_path.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return manifest


def verify_seal(path: Path) -> dict[str, object]:
    manifest = _read_json(path)
    if manifest.get("schema") != MANIFEST_SCHEMA:
        raise ValueError("unsupported R12 frozen seal")
    cases = manifest.get("cases")
    protocol = manifest.get("protocol_lock")
    source_lock = manifest.get("source_lock")
    if not all(
        isinstance(value, Mapping) for value in (cases, protocol, source_lock)
    ):
        raise ValueError("R12 frozen seal evidence is incomplete")
    assert isinstance(cases, Mapping)
    assert isinstance(protocol, Mapping)
    assert isinstance(source_lock, Mapping)
    if (
        manifest.get("access_state") != "sealed"
        or manifest.get("used_for_training") is not False
        or manifest.get("used_for_selection") is not False
        or manifest.get("used_for_calibration") is not False
        or sha256_file(Path(str(cases["path"]))) != str(cases["sha256"])
        or sha256_file(Path(str(protocol["path"])))
        != str(protocol["sha256"])
        or sha256_file(Path(str(source_lock["path"])))
        != str(source_lock["sha256"])
    ):
        raise ValueError("R12 frozen seal integrity failed")
    return manifest


def build_unlock_gate(
    manifest_path: Path,
    protocol_path: Path,
    *,
    project_root: Path,
) -> dict[str, object]:
    manifest = verify_seal(manifest_path)
    protocol = load_protocol(protocol_path, project_root=project_root)
    if (
        manifest["protocol_lock"]["sha256"] != sha256_file(protocol_path)
        or protocol.get("one_shot_policy", {}).get("maximum_opens") != 1
    ):
        raise ValueError("R12 manifest and protocol lock differ")
    return {
        "schema": GATE_SCHEMA,
        "milestone": "M0.8/Q1.5-R12-03",
        "created_at_utc": datetime.now(timezone.utc).isoformat(),
        "frozen_manifest_sha256": sha256_file(manifest_path),
        "protocol_sha256": sha256_file(protocol_path),
        "r11_validation_gates_passed": True,
        "r11_resource_gates_passed": True,
        "r11_feature_parity_passed": True,
        "configuration_locked": True,
        "candidate_generation_locked": True,
        "ranker_and_calibration_locked": True,
        "source_family_independent": True,
        "candidate_independent": True,
        "frozen_used_for_training_selection_or_calibration": False,
        "prior_frozen_opens": 0,
        "maximum_opens": 1,
    }


def authorize_frozen_read(
    manifest_path: Path, gate_path: Path
) -> dict[str, object]:
    manifest = verify_seal(manifest_path)
    gate = _read_json(gate_path)
    checks = (
        gate.get("schema") == GATE_SCHEMA,
        gate.get("frozen_manifest_sha256") == sha256_file(manifest_path),
        gate.get("protocol_sha256")
        == manifest["protocol_lock"]["sha256"],
        gate.get("r11_validation_gates_passed") is True,
        gate.get("r11_resource_gates_passed") is True,
        gate.get("r11_feature_parity_passed") is True,
        gate.get("configuration_locked") is True,
        gate.get("candidate_generation_locked") is True,
        gate.get("ranker_and_calibration_locked") is True,
        gate.get("source_family_independent") is True,
        gate.get("candidate_independent") is True,
        gate.get("frozen_used_for_training_selection_or_calibration") is False,
        int(gate.get("prior_frozen_opens", -1)) == 0,
        int(gate.get("maximum_opens", -1)) == 1,
    )
    if not all(checks):
        raise PermissionError("R12 one-shot frozen gate is not satisfied")
    return manifest
