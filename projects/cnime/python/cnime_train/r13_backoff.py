"""R13.1 backoff validation with a fresh source-family boundary."""

from __future__ import annotations

import hashlib
import heapq
import json
import pickle
import sqlite3
from collections import Counter
from collections.abc import Iterator, Mapping, Sequence
from pathlib import Path

from .phrase_retrieval import sha256_file
from .r13_recall import (
    DOMAINS,
    _semantic,
    _valid_phrase,
    _validation_row,
    load_prior_semantics,
    read_json,
)
from .r5_frozen import BOUNDARY_RE, _case_priority, _clean_text, _tokenize

PROTOCOL_SCHEMA = "cnime-nextword-r13-backoff-protocol-lock-v1"
SOURCE_LOCK_SCHEMA = "cnime-nextword-r13-backoff-source-lock-v1"
VALIDATION_SCHEMA = "cnime-nextword-r13-backoff-validation-v1"
SELECTION_SCHEMA = "cnime-nextword-r13-backoff-selection-v1"


def load_protocol(path: Path, *, project_root: Path) -> dict[str, object]:
    value = read_json(path)
    if (
        value.get("schema") != PROTOCOL_SCHEMA
        or value.get("created_before_backoff_validation_payload_read")
        is not True
        or value.get("failed_r13_selection", {}).get(
            "may_be_reopened_for_selection"
        )
        is not False
    ):
        raise ValueError(f"{path}: invalid R13.1 protocol")
    failed = value["failed_r13_selection"]
    inventory = value["training_inventory"]
    assert isinstance(failed, Mapping) and isinstance(inventory, Mapping)
    for label, reference in (
        ("failed R13 selection", failed),
        ("R13 train inventory", inventory),
    ):
        payload = project_root / str(reference["path"])
        if sha256_file(payload) != str(reference["sha256"]):
            raise ValueError(f"{label} changed after R13.1 locking")
    sources = value.get("validation_sources")
    if not isinstance(sources, Mapping) or set(sources) != set(DOMAINS):
        raise ValueError("R13.1 must lock four fresh validation sources")
    return value


def _source_path(
    data_root: Path, source: Mapping[str, object]
) -> Path:
    return (
        data_root
        / "sources"
        / "r13-backoff"
        / str(source["family"])
        / str(source["revision"])
        / Path(str(source["file"]))
    )


def build_source_lock(
    protocol_path: Path,
    data_root: Path,
    output: Path,
    *,
    project_root: Path,
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"R13.1 source lock exists: {output}")
    protocol = load_protocol(protocol_path, project_root=project_root)
    sources = []
    for domain in DOMAINS:
        source = protocol["validation_sources"][domain]
        assert isinstance(source, Mapping)
        path = _source_path(data_root, source)
        if not path.is_file():
            raise FileNotFoundError(f"R13.1 source is missing: {path}")
        sources.append(
            {
                "domain": domain,
                "role": "validation",
                "family": source["family"],
                "repo": source["repo"],
                "revision": source["revision"],
                "license": source["license"],
                "adapter": source["adapter"],
                "evaluation_only": bool(
                    source.get("evaluation_only", False)
                ),
                "files": [
                    {
                        "relative_path": str(source["file"]).replace(
                            "\\", "/"
                        ),
                        "local_path": str(path.resolve()),
                        "bytes": path.stat().st_size,
                        "sha256": sha256_file(path),
                    }
                ],
            }
        )
    value = {
        "schema": SOURCE_LOCK_SCHEMA,
        "milestone": "M0.8/Q1.5-R13.1-02",
        "protocol": {
            "path": str(protocol_path.resolve()),
            "bytes": protocol_path.stat().st_size,
            "sha256": sha256_file(protocol_path),
        },
        "original_r13_validation_reused": False,
        "r12_payload_read": False,
        "sources": sources,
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
    if (
        value.get("schema") != SOURCE_LOCK_SCHEMA
        or value.get("protocol", {}).get("sha256")
        != sha256_file(protocol_path)
        or value.get("original_r13_validation_reused") is not False
    ):
        raise ValueError(f"{path}: invalid R13.1 source lock")
    for source in value["sources"]:
        for evidence in source["files"]:
            payload = Path(str(evidence["local_path"]))
            if (
                not payload.is_file()
                or payload.stat().st_size != int(evidence["bytes"])
                or sha256_file(payload) != str(evidence["sha256"])
            ):
                raise ValueError(f"R13.1 source changed: {payload}")
    return value


def _string_values(value: object) -> Iterator[str]:
    if isinstance(value, str):
        yield value
    elif isinstance(value, Sequence) and not isinstance(
        value, (str, bytes, bytearray)
    ):
        for nested in value:
            yield from _string_values(nested)


def _json_or_jsonl(
    path: Path, fields: Sequence[str]
) -> Iterator[tuple[str, str]]:
    with path.open(encoding="utf-8") as source:
        first = source.read(1)
        source.seek(0)
        if first == "[":
            rows = json.load(source)
            if not isinstance(rows, list):
                raise ValueError(f"{path}: expected JSON array")
            iterator = enumerate(rows)
        else:
            iterator = (
                (index, json.loads(raw))
                for index, raw in enumerate(source)
                if raw.strip()
            )
        for row_index, row in iterator:
            if not isinstance(row, Mapping):
                continue
            for field in fields:
                for text_index, text in enumerate(
                    _string_values(row.get(field))
                ):
                    yield f"{row_index}:{field}:{text_index}", text


def iter_source_texts(source: Mapping[str, object]) -> Iterator[tuple[str, str]]:
    evidence = source["files"][0]
    path = Path(str(evidence["local_path"]))
    family = str(source["family"])
    fields = {
        "whalning-chinese-medical-qa": ("question", "answer"),
        "somebreeze-chinese-news-summary": (
            "Question",
            "Response",
        ),
        "disc-law-sft": ("input", "output"),
        "air-bench-finance-zh": ("text",),
    }[family]
    for identity, text in _json_or_jsonl(path, fields):
        yield f"{family}:{identity}", text


def _source_for(
    source_lock: Mapping[str, object], domain: str
) -> Mapping[str, object]:
    matches = [
        source
        for source in source_lock["sources"]
        if source["domain"] == domain
    ]
    if len(matches) != 1:
        raise ValueError(f"R13.1 source missing: {domain}")
    return matches[0]


def build_validation(
    protocol_path: Path,
    source_lock_path: Path,
    train_fingerprints_path: Path,
    prior_case_paths: Sequence[Path],
    output: Path,
    manifest_path: Path,
    *,
    project_root: Path,
) -> dict[str, object]:
    for target in (output, manifest_path):
        if target.exists():
            raise FileExistsError(f"R13.1 validation exists: {target}")
    protocol = load_protocol(protocol_path, project_root=project_root)
    source_lock = load_source_lock(
        source_lock_path, protocol_path=protocol_path
    )
    train_fingerprints = set(
        train_fingerprints_path.read_text(encoding="ascii").splitlines()
    )
    prior_semantics = load_prior_semantics(prior_case_paths)
    maximum = int(protocol["validation"]["cases_per_domain"])
    seed = "cnime-nextword-r13-backoff-validation:20260730:79"
    selected = []
    statistics = {}
    for domain in DOMAINS:
        source = _source_for(source_lock, domain)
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
                    row["schema"] = (
                        "cnime-nextword-r13-backoff-rust-batch-case-v1"
                    )
                    row["split"] = "r13-backoff-validation"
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
                f"{domain}: only {len(rows)} R13.1 validation cases"
            )
        selected.extend(rows)
        statistics[domain] = {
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
    report = {
        "schema": VALIDATION_SCHEMA,
        "milestone": "M0.8/Q1.5-R13.1-03",
        "candidate_independent": True,
        "original_r13_validation_reused": False,
        "train_text_overlap": 0,
        "prior_validation_semantic_overlap": 0,
        "r12_payload_read": False,
        "cases": len(selected),
        "eligible": len(selected) * 2,
        "domains": statistics,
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
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


def _query_terms(
    connection: sqlite3.Connection,
    *,
    domain: str,
    kind: str,
    span: int,
    context: Sequence[str],
    minimum_count: int,
    maximum_count: int | None,
    limit: int,
) -> list[str]:
    if kind == "direct":
        clause = "k1 = ? AND k2 = ''"
        parameters: list[object] = [domain, kind, span, context[-1]]
    elif kind == "context2":
        if len(context) < 2:
            return []
        clause = "k1 = ? AND k2 = ?"
        parameters = [
            domain,
            kind,
            span,
            context[-2],
            context[-1],
        ]
    else:
        raise ValueError(f"unsupported R13.1 query kind: {kind}")
    maximum_clause = ""
    if maximum_count is not None:
        maximum_clause = " AND count <= ?"
        parameters.append(maximum_count)
    parameters.extend((minimum_count, limit))
    return [
        str(row[0])
        for row in connection.execute(
            f"""
            SELECT term
            FROM counts INDEXED BY counts_rank
            WHERE domain = ? AND kind = ? AND span = ?
              AND {clause}{maximum_clause} AND count >= ?
            ORDER BY count DESC, term
            LIMIT ?
            """,
            parameters,
        )
    ]


def _suffix_candidates(
    inventory_path: Path,
    cases: Sequence[Mapping[str, object]],
    widths: Sequence[int],
    *,
    maximum: int,
) -> dict[tuple[str, int, int, str], list[str]]:
    with inventory_path.open("rb") as source:
        inventory = pickle.load(source)
    if (
        not isinstance(inventory, Mapping)
        or inventory.get("schema")
        != "cnime-nextword-r13-recall-inventory-v1"
    ):
        raise ValueError(f"{inventory_path}: invalid R13 inventory")
    wanted = {
        (
            str(case["domain"]),
            span,
            width,
            str(case["context_tokens"][-1])[-width:],
        )
        for case in cases
        for span in (2, 3)
        for width in widths
    }
    counters: dict[tuple[str, int, int, str], Counter[str]] = {
        key: Counter() for key in wanted
    }
    direct = inventory["direct"]
    assert isinstance(direct, Mapping)
    for key, entries in direct.items():
        domain, last = (str(value) for value in key)
        for term, count, span in entries:
            for width in widths:
                suffix_key = (
                    domain,
                    int(span),
                    width,
                    last[-width:],
                )
                if suffix_key in counters:
                    counters[suffix_key][str(term)] += int(count)
    return {
        key: [
            term
            for term, _ in values.most_common(maximum)
        ]
        for key, values in counters.items()
    }


def select_backoff_grid(
    protocol_path: Path,
    database_path: Path,
    inventory_path: Path,
    validation_path: Path,
    baseline_report_path: Path,
    output: Path,
    *,
    project_root: Path,
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"R13.1 selection exists: {output}")
    protocol = load_protocol(protocol_path, project_root=project_root)
    cases = [
        json.loads(raw)
        for raw in validation_path.read_text(encoding="utf-8").splitlines()
        if raw.strip()
    ]
    baseline = read_json(baseline_report_path)
    if (
        baseline.get("schema")
        != "cnime-nextword-r13-backoff-rust-batch-evaluation-v1"
        or int(baseline.get("cases", 0)) != len(cases)
    ):
        raise ValueError("R13.1 baseline Rust report is invalid")
    case_results = {
        str(row["case_id"]): row for row in baseline["case_results"]
    }
    grid = protocol["selection_grid"]
    assert isinstance(grid, Mapping)
    widths = sorted(
        {
            int(width)
            for values in grid["suffix_width_sets"]
            for width in values
        }
    )
    suffix = _suffix_candidates(
        inventory_path,
        cases,
        widths,
        maximum=max(int(value) for value in grid["suffix_candidates_per_key"]),
    )
    connection = sqlite3.connect(database_path)
    evidence = {}
    try:
        for case in cases:
            case_id = str(case["case_id"])
            context = [str(value) for value in case["context_tokens"]]
            domain = str(case["domain"])
            for span, name in ((2, "two"), (3, "three")):
                repeated = set(
                    _query_terms(
                        connection,
                        domain=domain,
                        kind="direct",
                        span=span,
                        context=context,
                        minimum_count=2,
                        maximum_count=None,
                        limit=16,
                    )
                )
                repeated.update(
                    _query_terms(
                        connection,
                        domain=domain,
                        kind="context2",
                        span=span,
                        context=context,
                        minimum_count=2,
                        maximum_count=None,
                        limit=4,
                    )
                )
                singleton_direct = _query_terms(
                    connection,
                    domain=domain,
                    kind="direct",
                    span=span,
                    context=context,
                    minimum_count=1,
                    maximum_count=1,
                    limit=16,
                )
                singleton_context = _query_terms(
                    connection,
                    domain=domain,
                    kind="context2",
                    span=span,
                    context=context,
                    minimum_count=1,
                    maximum_count=1,
                    limit=16,
                )
                baseline_span = case_results[case_id][name]
                evidence[(case_id, span)] = {
                    "baseline": bool(baseline_span["raw"]),
                    "repeated": repeated,
                    "singleton_direct": singleton_direct,
                    "singleton_context": singleton_context,
                }
    finally:
        connection.close()
    rows = []
    eligible = len(cases) * 2
    baseline_hits = sum(
        int(value["baseline"]) for value in evidence.values()
    )
    for singleton_limit in grid["exact_singleton_candidates_per_key"]:
        for suffix_limit in grid["suffix_candidates_per_key"]:
            for width_values in grid["suffix_width_sets"]:
                hits = added_repeated = added_singleton = added_suffix = 0
                by_domain = {domain: Counter() for domain in DOMAINS}
                for case in cases:
                    case_id = str(case["case_id"])
                    context = [
                        str(value) for value in case["context_tokens"]
                    ]
                    domain = str(case["domain"])
                    for span, name in ((2, "two"), (3, "three")):
                        gold = str(case["gold"][name])
                        item = evidence[(case_id, span)]
                        hit = bool(item["baseline"])
                        source = "baseline"
                        if not hit and gold in item["repeated"]:
                            hit = True
                            source = "repeated"
                        singleton_terms = set(
                            item["singleton_direct"][: int(singleton_limit)]
                        )
                        singleton_terms.update(
                            item["singleton_context"][: int(singleton_limit)]
                        )
                        if not hit and gold in singleton_terms:
                            hit = True
                            source = "singleton"
                        suffix_terms = {
                            term
                            for width in width_values
                            for term in suffix.get(
                                (
                                    domain,
                                    span,
                                    int(width),
                                    context[-1][-int(width) :],
                                ),
                                (),
                            )[: int(suffix_limit)]
                        }
                        if not hit and gold in suffix_terms:
                            hit = True
                            source = "suffix"
                        hits += int(hit)
                        added_repeated += int(
                            source == "repeated"
                        )
                        added_singleton += int(
                            source == "singleton"
                        )
                        added_suffix += int(source == "suffix")
                        by_domain[domain]["eligible"] += 1
                        by_domain[domain]["hits"] += int(hit)
                rows.append(
                    {
                        "exact_singleton_candidates_per_key": int(
                            singleton_limit
                        ),
                        "suffix_candidates_per_key": int(suffix_limit),
                        "suffix_widths": [
                            int(value) for value in width_values
                        ],
                        "baseline_hits": baseline_hits,
                        "selected_hits": hits,
                        "added_repeated_hits": added_repeated,
                        "added_singleton_hits": added_singleton,
                        "added_suffix_hits": added_suffix,
                        "recall_gain": (hits - baseline_hits) / eligible,
                        "relative_miss_recovery": (
                            (hits - baseline_hits)
                            / max(1, eligible - baseline_hits)
                        ),
                        "domains": {
                            domain: dict(values)
                            for domain, values in by_domain.items()
                        },
                    }
                )
    rows.sort(
        key=lambda row: (
            -float(row["recall_gain"]),
            int(row["exact_singleton_candidates_per_key"])
            + int(row["suffix_candidates_per_key"])
            * len(row["suffix_widths"]),
            int(row["exact_singleton_candidates_per_key"]),
            int(row["suffix_candidates_per_key"]),
        )
    )
    selected = rows[0]
    gate = protocol["promotion_gate"]
    assert isinstance(gate, Mapping)
    passed = (
        float(selected["recall_gain"])
        >= float(gate["minimum_new_validation_absolute_recall_gain"])
        and float(selected["relative_miss_recovery"])
        >= float(gate["minimum_new_validation_relative_miss_recovery"])
    )
    report = {
        "schema": SELECTION_SCHEMA,
        "milestone": "M0.8/Q1.5-R13.1-04",
        "original_r13_validation_reused": False,
        "frozen_used_for_selection": False,
        "r12_payload_read": False,
        "eligible": eligible,
        "baseline_hits": baseline_hits,
        "baseline_recall": baseline_hits / eligible,
        "grid": rows,
        "selected": selected,
        "promotion_gate_passed": passed,
        "inputs": {
            name: {
                "path": str(path.resolve()),
                "bytes": path.stat().st_size,
                "sha256": sha256_file(path),
            }
            for name, path in (
                ("protocol", protocol_path),
                ("database", database_path),
                ("inventory", inventory_path),
                ("validation", validation_path),
                ("baseline_report", baseline_report_path),
            )
        },
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report
