"""Independent-source sealing and access control for the R5 frozen set."""

from __future__ import annotations

import hashlib
import heapq
import json
import re
import tarfile
import unicodedata
from collections import Counter
from collections.abc import Iterator, Mapping, Sequence
from datetime import datetime, timezone
from pathlib import Path
from zipfile import ZipFile

import jieba

from .phrase_retrieval import SPECIAL_TOKENS


BOUNDARY_RE = re.compile(r"[。！？!?；;\r\n]+")
SPACE_RE = re.compile(r"\s+")
TOKEN_RE = re.compile(
    r"[A-Za-z0-9]+|[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff]+"
).fullmatch
NUMBER_RE = re.compile(r"[0-9]+(?:[.][0-9]+)?").fullmatch
LOCK_SCHEMA = "cnime-nextword-r5-independent-source-lock-v1"
MANIFEST_SCHEMA = "cnime-nextword-r5-frozen-seal-v1"
GATE_SCHEMA = "cnime-nextword-r5-frozen-unlock-gate-v1"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _clean_text(value: str) -> str | None:
    normalized = SPACE_RE.sub(
        " ", unicodedata.normalize("NFKC", value)
    ).strip()
    cjk = sum(
        "\u3400" <= char <= "\u4dbf"
        or "\u4e00" <= char <= "\u9fff"
        or "\uf900" <= char <= "\ufaff"
        for char in normalized
    )
    if len(normalized) < 2 or cjk < 2 or cjk / len(normalized) < 0.35:
        return None
    return normalized


def _tokenize(value: str) -> list[str]:
    result = []
    for token in jieba.cut(value, HMM=False):
        token = token.strip()
        if not token:
            continue
        if NUMBER_RE(token):
            result.append("<num>")
        elif TOKEN_RE(token):
            result.append(token.lower() if token.isascii() else token)
    return result


def _json_lines(archive: ZipFile, member: str) -> Iterator[dict[str, object]]:
    for line_number, raw in enumerate(
        archive.read(member).decode("utf-8").splitlines(), 1
    ):
        if not raw.strip():
            continue
        value = json.loads(raw)
        if not isinstance(value, dict):
            raise ValueError(f"{member}:{line_number}: expected JSON object")
        yield value


def _recursive_values(value: object, keys: set[str]) -> Iterator[str]:
    if isinstance(value, Mapping):
        for key, nested in value.items():
            if key in keys and isinstance(nested, str):
                yield nested
            else:
                yield from _recursive_values(nested, keys)
    elif isinstance(value, Sequence) and not isinstance(
        value, (str, bytes, bytearray)
    ):
        for nested in value:
            yield from _recursive_values(nested, keys)


def iter_archive_texts(
    path: Path, source: Mapping[str, object]
) -> Iterator[tuple[str, str]]:
    """Yield stable source identities and text without applying candidates."""

    adapter = str(source["adapter"])
    if adapter == "parquet-fields":
        import pyarrow.parquet as parquet

        fields = [str(field) for field in source.get("fields", ())]
        if not fields:
            raise ValueError("parquet-fields adapter has no fields")
        archive = parquet.ParquetFile(path)
        missing = set(fields) - set(archive.schema_arrow.names)
        if missing:
            raise ValueError(
                f"{path}: missing parquet fields: {sorted(missing)}"
            )
        row_offset = 0
        for row_group in range(archive.metadata.num_row_groups):
            table = archive.read_row_group(row_group, columns=fields)
            columns = {
                field: table.column(field).to_pylist() for field in fields
            }
            for row_index in range(table.num_rows):
                for field in fields:
                    text = columns[field][row_index]
                    if isinstance(text, str):
                        yield (
                            f"{source['source_id']}:{row_offset + row_index}:{field}",
                            text,
                        )
            row_offset += table.num_rows
        return
    if adapter == "tar-tsv-field":
        member = str(source.get("member", ""))
        column = int(source.get("text_column", 0))
        delimiter = str(source.get("delimiter", "\t"))
        if not member or len(delimiter) != 1 or column < 0:
            raise ValueError("tar-tsv-field adapter configuration is invalid")
        with tarfile.open(path, "r:*") as archive:
            extracted = archive.extractfile(member)
            if extracted is None:
                raise ValueError(f"{path}: missing tar member: {member}")
            for row_index, raw in enumerate(
                extracted.read().decode("utf-8").splitlines()
            ):
                fields = raw.split(delimiter)
                if column < len(fields):
                    yield (
                        f"{source['source_id']}:{member}:{row_index}:{column}",
                        fields[column],
                    )
        return
    with ZipFile(path) as archive:
        members = sorted(
            member
            for member in archive.namelist()
            if member.endswith((".json", ".jsonl"))
        )
        if adapter == "c3-dialogue":
            for member in members:
                if not Path(member).name.startswith("d-"):
                    continue
                value = json.loads(archive.read(member).decode("utf-8"))
                if not isinstance(value, list):
                    raise ValueError(f"{member}: expected C3 record list")
                for row_index, row in enumerate(value):
                    contexts = row[0] if isinstance(row, list) and row else []
                    if not isinstance(contexts, list):
                        continue
                    for text_index, text in enumerate(contexts):
                        if isinstance(text, str):
                            yield (
                                f"{source['source_id']}:{member}:{row_index}:{text_index}",
                                text,
                            )
            return
        if adapter == "cmrc2018-context":
            for member in members:
                value = json.loads(archive.read(member).decode("utf-8"))
                for text_index, text in enumerate(
                    _recursive_values(value, {"context", "context_text"})
                ):
                    yield (
                        f"{source['source_id']}:{member}:{text_index}",
                        text,
                    )
            return
        if adapter == "jsonl-fields":
            fields = [str(field) for field in source.get("fields", ())]
            if not fields:
                raise ValueError("jsonl-fields adapter has no fields")
            for member in members:
                if Path(member).name in {"labels.json", "README.json"}:
                    continue
                for row_index, row in enumerate(_json_lines(archive, member)):
                    for field in fields:
                        text = row.get(field)
                        if isinstance(text, str):
                            yield (
                                f"{source['source_id']}:{member}:{row_index}:{field}",
                                text,
                            )
            return
    raise ValueError(f"unsupported frozen source adapter: {adapter}")


def _case_priority(seed: str, identity: str) -> int:
    return int.from_bytes(
        hashlib.sha256(f"{seed}\0{identity}".encode()).digest()[:16],
        "big",
    )


def _case_row(
    *,
    identity: str,
    domain: str,
    source_id: str,
    tokens: Sequence[str],
    position: int,
) -> dict[str, object]:
    context = list(tokens[max(0, position - 4) : position])
    values = [
        "".join(tokens[position : position + span])
        if position + span <= len(tokens)
        and not any(
            token in SPECIAL_TOKENS
            for token in tokens[position : position + span]
        )
        else None
        for span in (1, 2, 3)
    ]
    fingerprint = hashlib.sha256(
        f"{identity}\0{position}\0{context}\0{values}".encode()
    ).hexdigest()
    gold = dict(zip(("one", "two", "three"), values, strict=True))
    return {
        "schema": "cnime-nextword-case-v2",
        "case_id": f"R5F-{domain[:4].upper()}-{fingerprint[:20]}",
        "split": "r5-frozen",
        "domain": domain,
        "source_group": source_id,
        "sentence_index": fingerprint[:16],
        "position": position + 1,
        "context_tokens": context,
        "context": " ".join(context),
        "gold": gold,
        "references": [value for value in values if value is not None],
        "reference_context_order": min(4, len(context)),
    }


def sample_source_cases(
    source_path: Path,
    source: Mapping[str, object],
    *,
    seed: str,
    maximum_cases: int,
    minimum_context_tokens: int,
) -> list[dict[str, object]]:
    if maximum_cases <= 0 or not 0 <= minimum_context_tokens <= 4:
        raise ValueError("invalid frozen sampling limits")
    heap: list[tuple[int, str, dict[str, object]]] = []
    seen: set[str] = set()
    domain = str(source["domain"])
    source_id = str(source["source_id"])
    # Select source records before segmentation.  This bounds sealing time for
    # long abstracts while keeping selection independent of every candidate
    # pool and model output.
    document_limit = max(1000, maximum_cases)
    documents: list[tuple[int, str, str]] = []
    for identity, raw_text in iter_archive_texts(source_path, source):
        priority = _case_priority(f"{seed}:document", identity)
        item = (-priority, identity, raw_text)
        if len(documents) < document_limit:
            heapq.heappush(documents, item)
        elif priority < -documents[0][0]:
            heapq.heapreplace(documents, item)
    for _, identity, raw_text in sorted(
        documents, key=lambda item: (-item[0], item[1])
    ):
        for segment_index, raw_segment in enumerate(BOUNDARY_RE.split(raw_text)):
            clean = _clean_text(raw_segment)
            if clean is None:
                continue
            tokens = _tokenize(clean)
            for position in range(minimum_context_tokens, len(tokens)):
                if (
                    tokens[position] in SPECIAL_TOKENS
                    or position + 1 >= len(tokens)
                ):
                    continue
                row_identity = f"{identity}:{segment_index}:{position}"
                row = _case_row(
                    identity=row_identity,
                    domain=domain,
                    source_id=source_id,
                    tokens=tokens,
                    position=position,
                )
                semantic = hashlib.sha256(
                    (
                        f"{domain}\0{row['context']}\0"
                        f"{json.dumps(row['gold'], ensure_ascii=False, sort_keys=True)}"
                    ).encode()
                ).hexdigest()
                if semantic in seen:
                    continue
                priority = _case_priority(seed, row_identity)
                item = (-priority, str(row["case_id"]), row)
                if len(heap) < maximum_cases:
                    heapq.heappush(heap, item)
                    seen.add(semantic)
                elif priority < -heap[0][0]:
                    removed = heapq.heapreplace(heap, item)
                    removed_row = removed[2]
                    removed_semantic = hashlib.sha256(
                        (
                            f"{domain}\0{removed_row['context']}\0"
                            f"{json.dumps(removed_row['gold'], ensure_ascii=False, sort_keys=True)}"
                        ).encode()
                    ).hexdigest()
                    seen.discard(removed_semantic)
                    seen.add(semantic)
    return [
        item[2]
        for item in sorted(heap, key=lambda item: (-item[0], item[1]))
    ]


def load_source_lock(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if value.get("schema") != LOCK_SCHEMA:
        raise ValueError(f"{path}: unsupported R5 frozen source lock")
    sources = value.get("sources")
    if not isinstance(sources, list) or len(sources) != 5:
        raise ValueError("R5 frozen source lock must define five sources")
    domains = {str(source["domain"]) for source in sources}
    if len(domains) != 5:
        raise ValueError("R5 frozen source domains must be unique")
    return value


def seal_independent_frozen(
    lock_path: Path, source_root: Path, output: Path
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"frozen output already exists: {output}")
    lock = load_source_lock(lock_path)
    selection = lock["selection"]
    assert isinstance(selection, Mapping)
    maximum_cases = int(selection["maximum_cases_per_domain"])
    seed = str(selection["seed"])
    minimum_context = int(selection["minimum_context_tokens"])
    source_evidence = []
    cases = []
    for source in lock["sources"]:
        assert isinstance(source, Mapping)
        archive = source_root / str(source["archive"])
        if (
            archive.stat().st_size != int(source["bytes"])
            or sha256_file(archive) != str(source["sha256"])
        ):
            raise ValueError(
                f"independent source integrity mismatch: {archive}"
            )
        source_cases = sample_source_cases(
            archive,
            source,
            seed=seed,
            maximum_cases=maximum_cases,
            minimum_context_tokens=minimum_context,
        )
        if len(source_cases) != maximum_cases:
            raise ValueError(
                f"{source['source_id']}: only {len(source_cases)} frozen cases"
            )
        cases.extend(source_cases)
        source_evidence.append(
            {
                "source_id": source["source_id"],
                "domain": source["domain"],
                "archive": str(archive.resolve()),
                "bytes": archive.stat().st_size,
                "sha256": sha256_file(archive),
                "cases": len(source_cases),
            }
        )
    cases.sort(key=lambda row: str(row["case_id"]))
    output.mkdir(parents=True)
    cases_path = output / "cases.sealed.jsonl"
    with cases_path.open("w", encoding="utf-8", newline="\n") as sink:
        for row in cases:
            sink.write(
                json.dumps(row, ensure_ascii=False, separators=(",", ":"))
                + "\n"
            )
    manifest = {
        "schema": MANIFEST_SCHEMA,
        "milestone": "M0.8/Q1.5-R5-00",
        "created_at_utc": datetime.now(timezone.utc).isoformat(),
        "access_state": "sealed",
        "opened_count": 0,
        "source_lock": {
            "path": str(lock_path.resolve()),
            "sha256": sha256_file(lock_path),
        },
        "candidate_independent": True,
        "used_for_training": False,
        "used_for_selection": False,
        "selection": dict(selection),
        "sources": source_evidence,
        "cases": {
            "path": str(cases_path.resolve()),
            "sha256": sha256_file(cases_path),
            "count": len(cases),
            "domains": dict(
                sorted(Counter(str(row["domain"]) for row in cases).items())
            ),
            "eligible": {
                name: sum(
                    row["gold"][name] is not None  # type: ignore[index]
                    for row in cases
                )
                for name in ("one", "two", "three")
            },
        },
        "unlock_protocol": {
            "gate_schema": GATE_SCHEMA,
            "requires_validation_gates_passed": True,
            "requires_resource_gates_passed": True,
            "requires_configuration_locked": True,
            "maximum_opens": 1,
        },
    }
    manifest_path = output / "seal.manifest.json"
    manifest_path.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return manifest


def verify_seal(manifest_path: Path) -> dict[str, object]:
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest.get("schema") != MANIFEST_SCHEMA:
        raise ValueError("unsupported R5 frozen manifest")
    cases = manifest["cases"]
    cases_path = Path(str(cases["path"]))
    source_lock = manifest["source_lock"]
    source_lock_path = Path(str(source_lock["path"]))
    if (
        cases_path.stat().st_size <= 0
        or sha256_file(cases_path) != str(cases["sha256"])
    ):
        raise ValueError("R5 frozen case seal integrity mismatch")
    if sha256_file(source_lock_path) != str(source_lock["sha256"]):
        raise ValueError("R5 frozen source lock integrity mismatch")
    if manifest.get("access_state") != "sealed":
        raise ValueError("R5 frozen set is no longer sealed")
    return manifest


def authorize_frozen_read(
    manifest_path: Path, gate_path: Path
) -> dict[str, object]:
    """Verify the one-shot gate; callers may only then open the case payload."""

    manifest = verify_seal(manifest_path)
    gate = json.loads(gate_path.read_text(encoding="utf-8"))
    if gate.get("schema") != GATE_SCHEMA:
        raise PermissionError("invalid R5 frozen unlock gate")
    manifest_hash = sha256_file(manifest_path)
    checks = (
        gate.get("frozen_manifest_sha256") == manifest_hash,
        gate.get("validation_gates_passed") is True,
        gate.get("resource_gates_passed") is True,
        gate.get("configuration_locked") is True,
        gate.get("frozen_used_for_selection") is False,
        int(gate.get("prior_frozen_opens", -1)) == 0,
    )
    if not all(checks):
        raise PermissionError("R5 frozen unlock prerequisites are not satisfied")
    return manifest
