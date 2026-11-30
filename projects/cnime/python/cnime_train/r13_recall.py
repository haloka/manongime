"""R13 multi-domain phrase recall inventory, validation, and promotion gates.

The module deliberately separates source adaptation from candidate selection:
training payloads are reduced to a versioned count inventory, while validation
payloads are sampled without consulting either the baseline or the new index.
"""

from __future__ import annotations

import hashlib
import heapq
import json
import os
import pickle
import sqlite3
import zipfile
from collections import Counter
from collections.abc import Iterator, Mapping, Sequence
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

from .compact_phrase_index import CompactPhraseIndex
from .compact_span_pools import build_compact_span_pools
from .phrase_retrieval import sha256_file, valid_gold
from .r5_frozen import BOUNDARY_RE, _case_priority, _clean_text, _tokenize

PROTOCOL_SCHEMA = "cnime-nextword-r13-recall-protocol-lock-v1"
SOURCE_LOCK_SCHEMA = "cnime-nextword-r13-source-lock-v1"
INVENTORY_SCHEMA = "cnime-nextword-r13-recall-inventory-v1"
VALIDATION_SCHEMA = "cnime-nextword-r13-validation-v1"
SELECTION_SCHEMA = "cnime-nextword-r13-recall-selection-v1"
DOMAINS = (
    "technical-scholarly",
    "public-current",
    "office-governance",
    "bank-query",
)


def read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def load_protocol(path: Path) -> dict[str, object]:
    value = read_json(path)
    if (
        value.get("schema") != PROTOCOL_SCHEMA
        or value.get("created_before_source_payload_read") is not True
        or value.get("prohibitions", {}).get("r12_case_payload_may_be_read")
        is not False
    ):
        raise ValueError(f"{path}: invalid R13 protocol lock")
    domains = value.get("domains")
    if not isinstance(domains, Mapping) or set(domains) != set(DOMAINS):
        raise ValueError("R13 protocol must define the four locked domains")
    train_families: set[str] = set()
    validation_families: set[str] = set()
    blacklist = set(value.get("prior_source_family_blacklist", ()))
    for domain in DOMAINS:
        definition = domains[domain]
        if not isinstance(definition, Mapping):
            raise ValueError(f"R13 domain definition is invalid: {domain}")
        train = definition.get("train")
        validation = definition.get("validation")
        if not isinstance(train, Mapping) or not isinstance(
            validation, Mapping
        ):
            raise ValueError(f"R13 source roles are missing: {domain}")
        train_family = str(train.get("family", ""))
        validation_family = str(validation.get("family", ""))
        if (
            not train_family
            or not validation_family
            or train_family == validation_family
            or train_family in blacklist
            or validation_family in blacklist
        ):
            raise ValueError(f"R13 source-family isolation failed: {domain}")
        if str(train.get("license")) != "apache-2.0":
            raise ValueError(
                f"R13 product-derived training source is not Apache-2.0: {domain}"
            )
        train_families.add(train_family)
        validation_families.add(validation_family)
    if train_families & validation_families:
        raise ValueError("R13 train and validation source families overlap")
    return value


def _source_directory(
    data_root: Path, *, milestone: str, family: str, revision: str
) -> Path:
    return data_root / "sources" / milestone / family / revision


def _source_files(source: Mapping[str, object]) -> list[str]:
    if "files" in source:
        values = source["files"]
        if not isinstance(values, list) or not values:
            raise ValueError("source files must be a non-empty list")
        return [str(value) for value in values]
    value = str(source.get("file", ""))
    if not value:
        raise ValueError("source file is missing")
    return [value]


def build_source_lock(
    protocol_path: Path, data_root: Path, output: Path
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"R13 source lock already exists: {output}")
    protocol = load_protocol(protocol_path)
    rows = []
    for domain in DOMAINS:
        definition = protocol["domains"][domain]
        assert isinstance(definition, Mapping)
        for role in ("train", "validation"):
            source = definition[role]
            assert isinstance(source, Mapping)
            family = str(source["family"])
            revision = str(source["revision"])
            directory = _source_directory(
                data_root,
                milestone="r13",
                family=family,
                revision=revision,
            )
            files = []
            for relative in _source_files(source):
                path = directory / Path(relative)
                if not path.is_file():
                    raise FileNotFoundError(
                        f"locked R13 source is missing: {path}"
                    )
                files.append(
                    {
                        "relative_path": relative.replace("\\", "/"),
                        "local_path": str(path.resolve()),
                        "bytes": path.stat().st_size,
                        "sha256": sha256_file(path),
                    }
                )
            rows.append(
                {
                    "domain": domain,
                    "role": role,
                    "family": family,
                    "repo": source["repo"],
                    "revision": revision,
                    "license": source["license"],
                    "adapter": source["adapter"],
                    "evaluation_only": bool(
                        source.get("evaluation_only", False)
                    ),
                    "files": files,
                }
            )
    value = {
        "schema": SOURCE_LOCK_SCHEMA,
        "milestone": "M0.8/Q1.5-R13-02",
        "protocol": {
            "path": str(protocol_path.resolve()),
            "bytes": protocol_path.stat().st_size,
            "sha256": sha256_file(protocol_path),
        },
        "train_validation_family_overlap": False,
        "r12_payload_read": False,
        "sources": rows,
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(
        json.dumps(value, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return value


def load_source_lock(
    path: Path, *, protocol_path: Path
) -> dict[str, object]:
    value = read_json(path)
    if value.get("schema") != SOURCE_LOCK_SCHEMA:
        raise ValueError(f"{path}: invalid R13 source lock")
    protocol = value.get("protocol")
    if (
        not isinstance(protocol, Mapping)
        or str(protocol.get("sha256")) != sha256_file(protocol_path)
    ):
        raise ValueError("R13 protocol changed after source locking")
    sources = value.get("sources")
    if not isinstance(sources, list) or len(sources) != len(DOMAINS) * 2:
        raise ValueError("R13 source lock is incomplete")
    for source in sources:
        if not isinstance(source, Mapping):
            raise ValueError("R13 locked source row is invalid")
        files = source.get("files")
        if not isinstance(files, list) or not files:
            raise ValueError("R13 locked source has no files")
        for evidence in files:
            if not isinstance(evidence, Mapping):
                raise ValueError("R13 locked file evidence is invalid")
            path_value = Path(str(evidence["local_path"]))
            if (
                not path_value.is_file()
                or path_value.stat().st_size != int(evidence["bytes"])
                or sha256_file(path_value) != str(evidence["sha256"])
            ):
                raise ValueError(f"R13 locked source changed: {path_value}")
    return value


def _strings(value: object) -> Iterator[str]:
    if isinstance(value, str):
        yield value
    elif isinstance(value, Mapping):
        for nested in value.values():
            yield from _strings(nested)
    elif isinstance(value, Sequence) and not isinstance(
        value, (str, bytes, bytearray)
    ):
        for nested in value:
            yield from _strings(nested)


def _json_array_fields(
    path: Path, fields: Sequence[str]
) -> Iterator[tuple[str, str]]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, list):
        raise ValueError(f"{path}: expected JSON array")
    for row_index, row in enumerate(value):
        if not isinstance(row, Mapping):
            continue
        for field in fields:
            for text_index, text in enumerate(_strings(row.get(field))):
                yield f"{row_index}:{field}:{text_index}", text


def _parquet_fields(
    path: Path, fields: Sequence[str]
) -> Iterator[tuple[str, str]]:
    import pyarrow.parquet as parquet

    archive = parquet.ParquetFile(path)
    selected = [field for field in fields if field in archive.schema_arrow.names]
    if not selected:
        raise ValueError(f"{path}: no configured text field is present")
    offset = 0
    for group in range(archive.metadata.num_row_groups):
        table = archive.read_row_group(group, columns=selected)
        columns = {
            field: table.column(field).to_pylist() for field in selected
        }
        for row_index in range(table.num_rows):
            for field in selected:
                for text_index, text in enumerate(
                    _strings(columns[field][row_index])
                ):
                    yield (
                        f"{offset + row_index}:{field}:{text_index}",
                        text,
                    )
        offset += table.num_rows


def _finance_zip(path: Path) -> Iterator[tuple[str, str]]:
    with zipfile.ZipFile(path) as archive:
        members = sorted(
            name for name in archive.namelist() if name.endswith(".jsonl")
        )
        for member in members:
            with archive.open(member) as payload:
                for row_index, raw in enumerate(payload):
                    if not raw.strip():
                        continue
                    row = json.loads(raw.decode("utf-8"))
                    if not isinstance(row, Mapping):
                        continue
                    question = row.get("question")
                    if isinstance(question, str):
                        yield f"{member}:{row_index}:question", question


def iter_source_texts(source: Mapping[str, object]) -> Iterator[tuple[str, str]]:
    """Adapt a locked R13 source without exposing candidate information."""

    files = source["files"]
    assert isinstance(files, list)
    adapter = str(source["adapter"])
    family = str(source["family"])
    for file_index, evidence in enumerate(files):
        assert isinstance(evidence, Mapping)
        path = Path(str(evidence["local_path"]))
        prefix = f"{family}:{file_index}"
        if adapter == "patent-summary":
            rows = _json_array_fields(path, ("input", "output"))
        elif adapter == "news-summary":
            rows = _json_array_fields(path, ("output",))
        elif adapter == "finance-complex-qa-zip":
            rows = _finance_zip(path)
        elif adapter == "qa-json":
            rows = _json_array_fields(
                path, ("question", "answer", "instruction", "output")
            )
        elif adapter == "auto-parquet":
            fields = (
                ("title", "content")
                if family == "twang-chinese-law-regulations"
                else (
                    ("title", "content")
                    if family == "salpt-chinatax-policy"
                    else ("output", "instruction", "content", "title")
                )
            )
            rows = _parquet_fields(path, fields)
        else:
            raise ValueError(f"unsupported R13 source adapter: {adapter}")
        for identity, text in rows:
            yield f"{prefix}:{identity}", text


def _source_for(
    source_lock: Mapping[str, object], domain: str, role: str
) -> Mapping[str, object]:
    sources = source_lock["sources"]
    assert isinstance(sources, list)
    matches = [
        source
        for source in sources
        if isinstance(source, Mapping)
        and source.get("domain") == domain
        and source.get("role") == role
    ]
    if len(matches) != 1:
        raise ValueError(f"R13 locked source missing: {domain}/{role}")
    return matches[0]


def _valid_phrase(value: str) -> bool:
    cjk = sum(
        "\u3400" <= char <= "\u4dbf"
        or "\u4e00" <= char <= "\u9fff"
        or "\uf900" <= char <= "\ufaff"
        for char in value
    )
    return 2 <= cjk and len(value) <= 24


def _flush_counts(
    connection: sqlite3.Connection,
    counts: Counter[tuple[str, str, int, str, str, str]],
    fingerprints: Sequence[tuple[str, str]],
) -> int:
    if not counts and not fingerprints:
        return 0
    rows = [(*key, count) for key, count in counts.items()]
    with connection:
        connection.executemany(
            """
            INSERT INTO counts(domain, kind, span, k1, k2, term, count)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(domain, kind, span, k1, k2, term)
            DO UPDATE SET count = count + excluded.count
            """,
            rows,
        )
        connection.executemany(
            """
            INSERT OR IGNORE INTO fingerprints(fingerprint, domain)
            VALUES (?, ?)
            """,
            fingerprints,
        )
    counts.clear()
    return len(rows)


def _count_segment_batch(
    batch: tuple[str, list[tuple[str, str]]],
) -> tuple[
    Counter[tuple[str, str, int, str, str, str]],
    list[tuple[str, str]],
    Counter[str],
]:
    """CPU-bound worker used by the resumable R13 inventory builder."""

    domain, segments = batch
    counts: Counter[tuple[str, str, int, str, str, str]] = Counter()
    statistics: Counter[str] = Counter()
    fingerprints = []
    for fingerprint, clean in segments:
        tokens = _tokenize(clean)
        if len(tokens) < 3:
            statistics["rejected_segments"] += 1
            fingerprints.append((fingerprint, domain))
            continue
        statistics["segments"] += 1
        statistics["tokens"] += len(tokens)
        fingerprints.append((fingerprint, domain))
        for position in range(1, len(tokens) - 1):
            last = tokens[position - 1]
            for span in (2, 3):
                term = valid_gold(tokens, position, span)
                if term is None or not _valid_phrase(term):
                    continue
                counts[
                    (domain, "direct", span, last, "", term)
                ] += 1
                statistics[f"span{span}_positions"] += 1
                if position >= 2:
                    counts[
                        (
                            domain,
                            "context2",
                            span,
                            tokens[position - 2],
                            last,
                            term,
                        )
                    ] += 1
    return counts, fingerprints, statistics


def _segment_batches(
    source: Mapping[str, object],
    domain: str,
    known_fingerprints: set[str],
    progress: Counter[str],
    *,
    batch_size: int,
) -> Iterator[tuple[str, list[tuple[str, str]]]]:
    batch: list[tuple[str, str]] = []
    for _, raw_text in iter_source_texts(source):
        progress["documents"] += 1
        for raw_segment in BOUNDARY_RE.split(raw_text):
            clean = _clean_text(raw_segment)
            if clean is None:
                progress["rejected_segments"] += 1
                continue
            fingerprint = hashlib.sha256(clean.encode("utf-8")).hexdigest()
            if fingerprint in known_fingerprints:
                progress["duplicate_or_resumed_segments"] += 1
                continue
            known_fingerprints.add(fingerprint)
            batch.append((fingerprint, clean))
            if len(batch) >= batch_size:
                yield domain, batch
                batch = []
    if batch:
        yield domain, batch


def build_inventory(
    protocol_path: Path,
    source_lock_path: Path,
    database_path: Path,
    inventory_path: Path,
    train_fingerprints_path: Path,
    manifest_path: Path,
) -> dict[str, object]:
    for output in (
        inventory_path,
        train_fingerprints_path,
        manifest_path,
    ):
        if output.exists():
            raise FileExistsError(f"R13 inventory output exists: {output}")
    load_protocol(protocol_path)
    source_lock = load_source_lock(
        source_lock_path, protocol_path=protocol_path
    )
    database_path.parent.mkdir(parents=True, exist_ok=True)
    connection = sqlite3.connect(database_path)
    connection.execute("PRAGMA journal_mode=WAL")
    connection.execute("PRAGMA synchronous=NORMAL")
    connection.execute("PRAGMA temp_store=FILE")
    connection.execute(
        """
        CREATE TABLE IF NOT EXISTS counts(
          domain TEXT NOT NULL,
          kind TEXT NOT NULL,
          span INTEGER NOT NULL,
          k1 TEXT NOT NULL,
          k2 TEXT NOT NULL,
          term TEXT NOT NULL,
          count INTEGER NOT NULL,
          PRIMARY KEY(domain, kind, span, k1, k2, term)
        ) WITHOUT ROWID
        """
    )
    connection.execute(
        """
        CREATE TABLE IF NOT EXISTS fingerprints(
          fingerprint TEXT PRIMARY KEY,
          domain TEXT NOT NULL
        ) WITHOUT ROWID
        """
    )
    connection.execute(
        """
        CREATE TABLE IF NOT EXISTS domain_status(
          domain TEXT PRIMARY KEY,
          completed INTEGER NOT NULL,
          statistics_json TEXT NOT NULL
        ) WITHOUT ROWID
        """
    )
    connection.commit()
    fingerprints = {
        str(row[0])
        for row in connection.execute(
            "SELECT fingerprint FROM fingerprints"
        )
    }
    statistics: dict[str, Counter[str]] = {
        domain: Counter() for domain in DOMAINS
    }
    flushed_rows = 0
    workers = max(1, min(12, (os.cpu_count() or 4) - 1))
    try:
        for domain in DOMAINS:
            status = connection.execute(
                """
                SELECT completed, statistics_json
                FROM domain_status WHERE domain = ?
                """,
                (domain,),
            ).fetchone()
            if status is not None and int(status[0]) == 1:
                statistics[domain].update(json.loads(str(status[1])))
                print(f"r13-inventory resume-skip domain={domain}", flush=True)
                continue
            source = _source_for(source_lock, domain, "train")
            scan_progress: Counter[str] = Counter()
            batches = _segment_batches(
                source,
                domain,
                fingerprints,
                scan_progress,
                batch_size=192,
            )
            completed_batches = 0
            with ProcessPoolExecutor(max_workers=workers) as executor:
                for counts, committed_fingerprints, batch_statistics in executor.map(
                    _count_segment_batch,
                    batches,
                    chunksize=1,
                    buffersize=workers * 2,
                ):
                    flushed_rows += _flush_counts(
                        connection, counts, committed_fingerprints
                    )
                    statistics[domain].update(batch_statistics)
                    completed_batches += 1
                    if completed_batches % 100 == 0:
                        print(
                            f"r13-inventory domain={domain} "
                            f"batches={completed_batches} "
                            f"documents={scan_progress['documents']} "
                            f"segments={statistics[domain]['segments']}",
                            flush=True,
                        )
            statistics[domain].update(scan_progress)
            with connection:
                connection.execute(
                    """
                    INSERT INTO domain_status(domain, completed, statistics_json)
                    VALUES (?, 1, ?)
                    ON CONFLICT(domain) DO UPDATE SET
                      completed = 1,
                      statistics_json = excluded.statistics_json
                    """,
                    (
                        domain,
                        json.dumps(
                            statistics[domain],
                            ensure_ascii=False,
                            sort_keys=True,
                        ),
                    ),
                )
            print(
                f"r13-inventory completed domain={domain} "
                f"documents={statistics[domain]['documents']} "
                f"segments={statistics[domain]['segments']}",
                flush=True,
            )
        connection.execute("DROP INDEX IF EXISTS counts_rank")
        connection.execute(
            """
            CREATE INDEX counts_rank
            ON counts(domain, kind, span, k1, k2, count DESC, term)
            """
        )
        connection.commit()
        inventory: dict[str, object] = {
            "schema": INVENTORY_SCHEMA,
            "direct": {},
            "context2": {},
        }
        direct = inventory["direct"]
        context2 = inventory["context2"]
        assert isinstance(direct, dict) and isinstance(context2, dict)
        query = connection.execute(
            """
            SELECT domain, kind, span, k1, k2, term, count
            FROM (
              SELECT domain, kind, span, k1, k2, term, count,
                     ROW_NUMBER() OVER (
                       PARTITION BY domain, kind, span, k1, k2
                       ORDER BY count DESC, term
                     ) AS rank_in_key
              FROM counts
              WHERE count >= 2
            )
            WHERE rank_in_key <= 32
            ORDER BY domain, kind, k1, k2, span, count DESC, term
            """
        )
        for domain, kind, span, k1, k2, term, count in query:
            key = (
                (str(domain), str(k1))
                if kind == "direct"
                else (str(domain), str(k1), str(k2))
            )
            target = direct if kind == "direct" else context2
            target.setdefault(key, []).append(
                (str(term), int(count), int(span))
            )
        with inventory_path.open("wb") as sink:
            pickle.dump(inventory, sink, protocol=pickle.HIGHEST_PROTOCOL)
    finally:
        connection.close()
    train_fingerprints_path.parent.mkdir(parents=True, exist_ok=True)
    train_fingerprints_path.write_text(
        "".join(f"{value}\n" for value in sorted(fingerprints)),
        encoding="ascii",
    )
    manifest = {
        "schema": f"{INVENTORY_SCHEMA}-manifest",
        "milestone": "M0.8/Q1.5-R13-03",
        "full_locked_train_sources": True,
        "validation_read": False,
        "r12_payload_read": False,
        "normalization": "NFKC whitespace collapse and CJK-ratio filter",
        "tokenization": "jieba HMM=false with number normalization",
        "minimum_stored_count": 2,
        "maximum_stored_candidates_per_key_span": 32,
        "statistics": {
            domain: dict(values) for domain, values in statistics.items()
        },
        "sqlite_flush_rows": flushed_rows,
        "parallel_workers": workers,
        "outputs": {
            name: {
                "path": str(path.resolve()),
                "bytes": path.stat().st_size,
                "sha256": sha256_file(path),
            }
            for name, path in (
                ("database", database_path),
                ("inventory", inventory_path),
                ("train_fingerprints", train_fingerprints_path),
            )
        },
        "protocol": {
            "path": str(protocol_path.resolve()),
            "sha256": sha256_file(protocol_path),
        },
        "source_lock": {
            "path": str(source_lock_path.resolve()),
            "sha256": sha256_file(source_lock_path),
        },
    }
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    manifest_path.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return manifest


def load_inventory(path: Path) -> dict[str, object]:
    with path.open("rb") as source:
        value = pickle.load(source)
    if not isinstance(value, dict) or value.get("schema") != INVENTORY_SCHEMA:
        raise ValueError(f"{path}: invalid R13 inventory")
    return value


def select_overlay(
    inventory: Mapping[str, object],
    *,
    minimum_count: int,
    direct_candidates_per_key: int,
    context_candidates_per_key: int,
) -> dict[str, object]:
    if minimum_count < 2 or min(
        direct_candidates_per_key, context_candidates_per_key
    ) <= 0:
        raise ValueError("invalid R13 overlay selection bounds")

    def select(
        values: Mapping[tuple[str, ...], Sequence[Sequence[object]]],
        limit: int,
    ) -> dict[tuple[str, ...], list[tuple[str, int, int]]]:
        result = {}
        for key, entries in values.items():
            selected = []
            for span in (2, 3):
                selected.extend(
                    [
                        (
                            str(entry[0]),
                            int(entry[1]),
                            int(entry[2]),
                        )
                        for entry in entries
                        if int(entry[1]) >= minimum_count
                        and int(entry[2]) == span
                    ][:limit]
                )
            if selected:
                result[tuple(str(value) for value in key)] = selected
        return result

    direct = inventory.get("direct")
    context2 = inventory.get("context2")
    if not isinstance(direct, Mapping) or not isinstance(context2, Mapping):
        raise ValueError("R13 inventory sections are missing")
    selected_direct = select(direct, direct_candidates_per_key)
    selected_context = select(context2, context_candidates_per_key)
    return {
        "domain_direct": selected_direct,
        "domain_context2": selected_context,
        "selection": {
            "minimum_count": minimum_count,
            "direct_candidates_per_key": direct_candidates_per_key,
            "context_candidates_per_key": context_candidates_per_key,
            "direct_keys": len(selected_direct),
            "direct_entries": sum(
                len(values) for values in selected_direct.values()
            ),
            "context2_keys": len(selected_context),
            "context2_entries": sum(
                len(values) for values in selected_context.values()
            ),
        },
    }


def _semantic(row: Mapping[str, object], span: int) -> str | None:
    gold = row.get("gold")
    if not isinstance(gold, Mapping):
        return None
    term = gold.get("two" if span == 2 else "three")
    if not isinstance(term, str):
        return None
    context = row.get("context_tokens")
    if not isinstance(context, Sequence) or isinstance(context, str):
        return None
    return hashlib.sha256(
        (
            f"{row.get('domain', '')}\0"
            f"{json.dumps(list(context), ensure_ascii=False)}\0"
            f"{term}\0{span}"
        ).encode()
    ).hexdigest()


def load_prior_semantics(paths: Sequence[Path]) -> set[str]:
    result: set[str] = set()
    for path in paths:
        with path.open(encoding="utf-8") as source:
            for line_number, raw in enumerate(source, 1):
                row = json.loads(raw)
                if not isinstance(row, Mapping):
                    raise ValueError(
                        f"{path}:{line_number}: expected JSON object"
                    )
                for span in (2, 3):
                    identity = _semantic(row, span)
                    if identity is not None:
                        result.add(identity)
    return result


def _validation_row(
    *,
    identity: str,
    domain: str,
    family: str,
    tokens: Sequence[str],
    position: int,
) -> dict[str, object]:
    context = list(tokens[max(0, position - 4) : position])
    two = valid_gold(tokens, position, 2)
    three = valid_gold(tokens, position, 3)
    digest = hashlib.sha256(
        (
            f"{domain}\0{identity}\0{position}\0"
            f"{json.dumps(context, ensure_ascii=False)}\0{two}\0{three}"
        ).encode()
    ).hexdigest()
    return {
        "schema": "cnime-nextword-r13-rust-batch-case-v1",
        "case_id": f"R13V-{digest[:24].upper()}",
        "split": "r13-validation",
        "domain": domain,
        "source_family": family,
        "context_tokens": context,
        "context": " ".join(context),
        "gold": {"two": two, "three": three},
        "baseline": [],
        "hybrid": [],
    }


def build_validation(
    protocol_path: Path,
    source_lock_path: Path,
    train_fingerprints_path: Path,
    prior_case_paths: Sequence[Path],
    output: Path,
    manifest_path: Path,
) -> dict[str, object]:
    for target in (output, manifest_path):
        if target.exists():
            raise FileExistsError(f"R13 validation output exists: {target}")
    protocol = load_protocol(protocol_path)
    source_lock = load_source_lock(
        source_lock_path, protocol_path=protocol_path
    )
    train_fingerprints = set(
        train_fingerprints_path.read_text(encoding="ascii").splitlines()
    )
    prior_semantics = load_prior_semantics(prior_case_paths)
    maximum = int(
        protocol["validation"]["maximum_cases_per_domain_span"]
    )
    seed = "cnime-nextword-r13-validation:20260730:71"
    selected: list[dict[str, object]] = []
    source_statistics = {}
    for domain in DOMAINS:
        source = _source_for(source_lock, domain, "validation")
        family = str(source["family"])
        documents: list[tuple[int, str, str]] = []
        document_limit = max(2048, maximum * 8)
        for identity, raw_text in iter_source_texts(source):
            priority = _case_priority(
                f"{seed}:{domain}:document", identity
            )
            item = (-priority, identity, raw_text)
            if len(documents) < document_limit:
                heapq.heappush(documents, item)
            elif priority < -documents[0][0]:
                heapq.heapreplace(documents, item)
        heap: list[tuple[int, str, dict[str, object]]] = []
        seen: set[str] = set()
        excluded_train = excluded_prior = 0
        for _, identity, raw_text in sorted(
            documents, key=lambda value: (-value[0], value[1])
        ):
            for segment_index, raw_segment in enumerate(
                BOUNDARY_RE.split(raw_text)
            ):
                clean = _clean_text(raw_segment)
                if clean is None:
                    continue
                if (
                    hashlib.sha256(clean.encode("utf-8")).hexdigest()
                    in train_fingerprints
                ):
                    excluded_train += 1
                    continue
                tokens = _tokenize(clean)
                for position in range(1, len(tokens) - 2):
                    row = _validation_row(
                        identity=f"{identity}:{segment_index}",
                        domain=domain,
                        family=family,
                        tokens=tokens,
                        position=position,
                    )
                    if not all(
                        isinstance(row["gold"][name], str)
                        and _valid_phrase(str(row["gold"][name]))
                        for name in ("two", "three")
                    ):
                        continue
                    semantics = {
                        value
                        for span in (2, 3)
                        if (value := _semantic(row, span)) is not None
                    }
                    if semantics & prior_semantics:
                        excluded_prior += 1
                        continue
                    if semantics & seen:
                        continue
                    priority = _case_priority(
                        f"{seed}:{domain}",
                        f"{identity}:{segment_index}:{position}",
                    )
                    item = (-priority, str(row["case_id"]), row)
                    if len(heap) < maximum:
                        heapq.heappush(heap, item)
                        seen.update(semantics)
                    elif priority < -heap[0][0]:
                        removed = heapq.heapreplace(heap, item)
                        for span in (2, 3):
                            old = _semantic(removed[2], span)
                            if old is not None:
                                seen.discard(old)
                        seen.update(semantics)
        rows = [
            value[2]
            for value in sorted(heap, key=lambda value: (-value[0], value[1]))
        ]
        if len(rows) < maximum:
            raise ValueError(
                f"{domain}: only {len(rows)} isolated R13 validation cases"
            )
        selected.extend(rows)
        source_statistics[domain] = {
            "source_family": family,
            "documents_considered": len(documents),
            "cases": len(rows),
            "excluded_train_texts": excluded_train,
            "excluded_prior_semantics": excluded_prior,
        }
    selected.sort(key=lambda row: str(row["case_id"]))
    output.parent.mkdir(parents=True, exist_ok=True)
    with output.open("w", encoding="utf-8", newline="\n") as sink:
        for row in selected:
            sink.write(
                json.dumps(
                    row, ensure_ascii=False, separators=(",", ":")
                )
                + "\n"
            )
    manifest = {
        "schema": VALIDATION_SCHEMA,
        "milestone": "M0.8/Q1.5-R13-04",
        "candidate_independent": True,
        "train_text_overlap": 0,
        "prior_validation_semantic_overlap": 0,
        "r12_payload_read": False,
        "cases": len(selected),
        "eligible": {"two": len(selected), "three": len(selected)},
        "domains": source_statistics,
        "output": {
            "path": str(output.resolve()),
            "bytes": output.stat().st_size,
            "sha256": sha256_file(output),
        },
        "prior_case_inputs": [
            {
                "path": str(path.resolve()),
                "bytes": path.stat().st_size,
                "sha256": sha256_file(path),
            }
            for path in prior_case_paths
        ],
        "protocol": {
            "path": str(protocol_path.resolve()),
            "sha256": sha256_file(protocol_path),
        },
        "source_lock": {
            "path": str(source_lock_path.resolve()),
            "sha256": sha256_file(source_lock_path),
        },
    }
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    manifest_path.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return manifest


def load_cases(path: Path) -> list[dict[str, object]]:
    result = []
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            value = json.loads(raw)
            if not isinstance(value, dict):
                raise ValueError(f"{path}:{line_number}: expected object")
            result.append(value)
    return result


def _overlay_hit(
    overlay: Mapping[str, object],
    case: Mapping[str, object],
    *,
    span: int,
) -> bool:
    context = [str(value) for value in case["context_tokens"]]
    if not context:
        return False
    gold = case["gold"]
    assert isinstance(gold, Mapping)
    term = gold.get("two" if span == 2 else "three")
    if not isinstance(term, str):
        return False
    direct = overlay["domain_direct"]
    context2 = overlay["domain_context2"]
    assert isinstance(direct, Mapping) and isinstance(context2, Mapping)
    keys = [
        (direct, (str(case["domain"]), context[-1])),
    ]
    if len(context) >= 2:
        keys.append(
            (
                context2,
                (str(case["domain"]), context[-2], context[-1]),
            )
        )
    return any(
        any(
            str(value[0]) == term and int(value[2]) == span
            for value in values.get(key, ())
        )
        for values, key in keys
    )


def select_grid(
    protocol_path: Path,
    inventory_path: Path,
    baseline_index_path: Path,
    validation_path: Path,
    output: Path,
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"R13 selection exists: {output}")
    protocol = load_protocol(protocol_path)
    inventory = load_inventory(inventory_path)
    cases = load_cases(validation_path)
    baseline_hits: dict[tuple[str, int], bool] = {}
    with CompactPhraseIndex(baseline_index_path) as baseline:
        for case in cases:
            pools = build_compact_span_pools(baseline, case)
            for span in (2, 3):
                gold = case["gold"]
                assert isinstance(gold, Mapping)
                term = gold["two" if span == 2 else "three"]
                baseline_hits[(str(case["case_id"]), span)] = any(
                    candidate.term == term
                    for candidate in pools.for_span(span)
                )
    grid = protocol["selection_grid"]
    assert isinstance(grid, Mapping)
    rows = []
    total_eligible = len(cases) * 2
    baseline_total = sum(baseline_hits.values())
    for minimum in grid["minimum_count"]:
        for direct_limit in grid["direct_candidates_per_key"]:
            for context_limit in grid["context_candidates_per_key"]:
                overlay = select_overlay(
                    inventory,
                    minimum_count=int(minimum),
                    direct_candidates_per_key=int(direct_limit),
                    context_candidates_per_key=int(context_limit),
                )
                added = 0
                by_domain: dict[str, Counter[str]] = {
                    domain: Counter() for domain in DOMAINS
                }
                for case in cases:
                    for span in (2, 3):
                        key = (str(case["case_id"]), span)
                        baseline_hit = baseline_hits[key]
                        new_hit = baseline_hit or _overlay_hit(
                            overlay, case, span=span
                        )
                        domain = str(case["domain"])
                        by_domain[domain]["eligible"] += 1
                        by_domain[domain]["baseline_hits"] += int(
                            baseline_hit
                        )
                        by_domain[domain]["selected_hits"] += int(new_hit)
                        added += int(new_hit and not baseline_hit)
                selection = overlay["selection"]
                assert isinstance(selection, Mapping)
                rows.append(
                    {
                        "minimum_count": int(minimum),
                        "direct_candidates_per_key": int(direct_limit),
                        "context_candidates_per_key": int(context_limit),
                        "baseline_hits": baseline_total,
                        "selected_hits": baseline_total + added,
                        "added_hits": added,
                        "recall_gain": added / total_eligible,
                        "baseline_miss_recovery_rate": added
                        / max(1, total_eligible - baseline_total),
                        "entries": int(selection["direct_entries"])
                        + int(selection["context2_entries"]),
                        "domains": {
                            domain: dict(values)
                            for domain, values in by_domain.items()
                        },
                    }
                )
    rows.sort(
        key=lambda row: (
            -float(row["recall_gain"]),
            int(row["entries"]),
            int(row["direct_candidates_per_key"]),
            int(row["context_candidates_per_key"]),
            int(row["minimum_count"]),
        )
    )
    selected = rows[0]
    gate = protocol["promotion_gate"]
    assert isinstance(gate, Mapping)
    passes = (
        float(selected["recall_gain"])
        >= float(gate["minimum_new_validation_retrieval_recall_gain"])
        and float(selected["baseline_miss_recovery_rate"])
        >= float(gate["minimum_baseline_miss_recovery_rate"])
    )
    report = {
        "schema": SELECTION_SCHEMA,
        "milestone": "M0.8/Q1.5-R13-05",
        "validation_used_for_selection": True,
        "frozen_used_for_selection": False,
        "r12_payload_read": False,
        "eligible": total_eligible,
        "baseline_hits": baseline_total,
        "baseline_recall": baseline_total / total_eligible,
        "grid": rows,
        "selected": selected,
        "promotion_gate_passed": passes,
        "inputs": {
            name: {
                "path": str(path.resolve()),
                "bytes": path.stat().st_size,
                "sha256": sha256_file(path),
            }
            for name, path in (
                ("protocol", protocol_path),
                ("inventory", inventory_path),
                ("baseline_index", baseline_index_path),
                ("validation", validation_path),
            )
        },
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


def merge_protected_overlay(
    baseline: Mapping[str, object],
    addition: Mapping[str, object],
) -> dict[str, object]:
    """Retain every R10 candidate in order, then append R13 evidence."""

    result: dict[str, object] = {}
    added = Counter()
    for name in ("domain_direct", "domain_context2"):
        old = baseline[name]
        new = addition[name]
        assert isinstance(old, Mapping) and isinstance(new, Mapping)
        merged: dict[
            tuple[str, ...], list[tuple[str, int, int]]
        ] = {}
        for raw_key in old.keys() | new.keys():
            key = tuple(str(value) for value in raw_key)
            old_values = [
                (str(value[0]), int(value[1]), int(value[2]))
                for value in old.get(raw_key, ())
            ]
            selected = list(old_values)
            seen = {(value[0], value[2]) for value in old_values}
            for value in new.get(raw_key, ()):
                prepared = (
                    str(value[0]),
                    int(value[1]),
                    int(value[2]),
                )
                identity = (prepared[0], prepared[2])
                if identity not in seen:
                    selected.append(prepared)
                    seen.add(identity)
                    added[name] += 1
            if selected:
                merged[key] = selected
        result[name] = merged
    result["selection"] = {
        "protected_r10_order": True,
        "r10_membership_loss": 0,
        "direct_additions": added["domain_direct"],
        "context2_additions": added["domain_context2"],
    }
    return result
