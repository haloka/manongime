"""One-shot R14 frozen confirmation for the promoted R10/R11 runtime."""

from __future__ import annotations

import gzip
import hashlib
import heapq
import json
import shutil
import sqlite3
import subprocess
from collections import Counter
from collections.abc import Iterator, Mapping, Sequence
from datetime import datetime, timezone
from pathlib import Path

from .phrase_retrieval import sha256_file
from .r13_recall import (
    DOMAINS,
    _semantic,
    _valid_phrase,
    load_prior_semantics,
    read_json,
)
from .r5_frozen import BOUNDARY_RE, _case_priority, _clean_text, _tokenize

PROTOCOL_SCHEMA = "cnime-nextword-r14-untouched-frozen-protocol-lock-v1"
SOURCE_LOCK_SCHEMA = "cnime-nextword-r14-source-lock-v1"
SEAL_SCHEMA = "cnime-nextword-r14-frozen-seal-v1"
OPEN_SCHEMA = "cnime-nextword-r14-open-receipt-v1"
CONFIRMATION_SCHEMA = "cnime-nextword-r14-confirmation-v1"


def _utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


def _verified_file(
    project_root: Path, reference: Mapping[str, object], label: str
) -> Path:
    path = (project_root / str(reference["path"])).resolve(strict=True)
    if (
        path.stat().st_size != int(reference["bytes"])
        or sha256_file(path) != str(reference["sha256"])
    ):
        raise ValueError(f"{label} changed after R14 protocol locking: {path}")
    return path


def load_protocol(
    path: Path, *, project_root: Path
) -> dict[str, object]:
    value = read_json(path)
    if (
        value.get("schema") != PROTOCOL_SCHEMA
        or value.get("created_before_source_payload_read") is not True
        or value.get("sealing", {}).get("seal_before_open") is not True
        or value.get("sealing", {}).get("maximum_opens") != 1
    ):
        raise ValueError(f"{path}: invalid R14 protocol")
    prohibitions = value.get("prohibitions")
    if not isinstance(prohibitions, Mapping) or any(
        prohibitions.get(name) is not False
        for name in ("may_train", "may_select", "may_calibrate")
    ):
        raise ValueError("R14 must prohibit training, selection and calibration")
    runtime = value.get("runtime")
    if not isinstance(runtime, Mapping):
        raise ValueError("R14 runtime is not locked")
    for name in ("phrase_index", "ranker", "calibration"):
        reference = runtime.get(name)
        if not isinstance(reference, Mapping):
            raise ValueError(f"R14 runtime asset is missing: {name}")
        _verified_file(project_root, reference, f"R14 {name}")
    failed = value.get("failed_experiments_excluded")
    if not isinstance(failed, Sequence) or len(failed) != 2:
        raise ValueError("R14 failed-experiment exclusions are incomplete")
    for reference in failed:
        if not isinstance(reference, Mapping):
            raise ValueError("invalid failed-experiment reference")
        payload = (
            project_root / str(reference["path"])
        ).resolve(strict=True)
        if sha256_file(payload) != str(reference["sha256"]):
            raise ValueError("failed R13 evidence changed after R14 locking")
    sources = value.get("sources")
    if not isinstance(sources, Mapping) or set(sources) != set(DOMAINS):
        raise ValueError("R14 must lock one untouched source per domain")
    families = [
        str(source["family"])
        for source in sources.values()
        if isinstance(source, Mapping)
    ]
    if len(families) != len(DOMAINS) or len(set(families)) != len(DOMAINS):
        raise ValueError("R14 source families must be distinct")
    return value


def _source_path(
    data_root: Path, source: Mapping[str, object]
) -> Path:
    return (
        data_root
        / "sources"
        / "r14"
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
        raise FileExistsError(f"R14 source lock exists: {output}")
    protocol = load_protocol(protocol_path, project_root=project_root)
    sources = []
    for domain in DOMAINS:
        source = protocol["sources"][domain]
        assert isinstance(source, Mapping)
        path = _source_path(data_root, source).resolve(strict=True)
        sources.append(
            {
                "domain": domain,
                "role": "untouched-frozen",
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
                        "local_path": str(path),
                        "bytes": path.stat().st_size,
                        "sha256": sha256_file(path),
                    }
                ],
            }
        )
    value = {
        "schema": SOURCE_LOCK_SCHEMA,
        "milestone": "M0.8/Q1.5-R14-02",
        "created_at_utc": _utc_now(),
        "created_before_source_payload_read": True,
        "protocol": {
            "path": str(protocol_path.resolve()),
            "bytes": protocol_path.stat().st_size,
            "sha256": sha256_file(protocol_path),
        },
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
        or value.get("created_before_source_payload_read") is not True
        or value.get("protocol", {}).get("sha256")
        != sha256_file(protocol_path)
        or value.get("r12_payload_read") is not False
    ):
        raise ValueError(f"{path}: invalid R14 source lock")
    for source in value["sources"]:
        for evidence in source["files"]:
            payload = Path(str(evidence["local_path"]))
            if (
                not payload.is_file()
                or payload.stat().st_size != int(evidence["bytes"])
                or sha256_file(payload) != str(evidence["sha256"])
            ):
                raise ValueError(f"R14 source changed: {payload}")
    return value


def _strings(value: object) -> Iterator[str]:
    if isinstance(value, str):
        yield value
    elif isinstance(value, Sequence) and not isinstance(
        value, (str, bytes, bytearray)
    ):
        for nested in value:
            yield from _strings(nested)


def _jsonl_texts(
    path: Path, fields: Sequence[str], *, compressed: bool
) -> Iterator[tuple[str, str]]:
    opener = gzip.open if compressed else Path.open
    with opener(path, mode="rt", encoding="utf-8") as source:
        for row_index, raw in enumerate(source):
            if not raw.strip():
                continue
            row = json.loads(raw)
            if not isinstance(row, Mapping):
                continue
            for field in fields:
                for value_index, value in enumerate(
                    _strings(row.get(field))
                ):
                    yield f"{row_index}:{field}:{value_index}", value


def _parquet_texts(
    path: Path, fields: Sequence[str]
) -> Iterator[tuple[str, str]]:
    import pyarrow.parquet as parquet

    archive = parquet.ParquetFile(path)
    available = set(archive.schema_arrow.names)
    selected = [field for field in fields if field in available]
    if not selected:
        raise ValueError(f"{path}: none of {list(fields)} exists")
    row_offset = 0
    for row_group in range(archive.metadata.num_row_groups):
        table = archive.read_row_group(row_group, columns=selected)
        values = {
            field: table.column(field).to_pylist() for field in selected
        }
        for row_index in range(table.num_rows):
            for field in selected:
                for value_index, value in enumerate(
                    _strings(values[field][row_index])
                ):
                    yield (
                        f"{row_offset + row_index}:{field}:{value_index}",
                        value,
                    )
        row_offset += table.num_rows


def iter_source_texts(
    source: Mapping[str, object],
) -> Iterator[tuple[str, str]]:
    path = Path(str(source["files"][0]["local_path"]))
    family = str(source["family"])
    if family == "high-school-chemistry-correction":
        yield from _jsonl_texts(
            path, ("instruction", "output"), compressed=False
        )
    elif family == "zirui3-zhihu-qa":
        yield from _jsonl_texts(
            path, ("question", "answer"), compressed=True
        )
    elif family == "noah248-chinese-legal-sft":
        yield from _parquet_texts(
            path, ("instruction", "input", "output")
        )
    elif family == "zh-tw-industry-finance":
        yield from _parquet_texts(path, ("question", "answer"))
    else:
        raise ValueError(f"unsupported R14 source family: {family}")


def _source_for(
    source_lock: Mapping[str, object], domain: str
) -> Mapping[str, object]:
    matches = [
        source
        for source in source_lock["sources"]
        if source["domain"] == domain
    ]
    if len(matches) != 1:
        raise ValueError(f"R14 source missing: {domain}")
    return matches[0]


def _case_row(
    *,
    identity: str,
    domain: str,
    family: str,
    tokens: Sequence[str],
    position: int,
) -> dict[str, object]:
    context = list(tokens[max(0, position - 4) : position])
    two = "".join(tokens[position : position + 2])
    three = "".join(tokens[position : position + 3])
    digest = hashlib.sha256(
        (
            f"{domain}\0{family}\0{identity}\0{position}\0"
            f"{json.dumps(context, ensure_ascii=False)}\0{two}\0{three}"
        ).encode()
    ).hexdigest()
    return {
        "schema": "cnime-nextword-r14-rust-batch-case-v1",
        "case_id": f"R14F-{digest[:24].upper()}",
        "split": "r14-frozen",
        "domain": domain,
        "source_family": family,
        "context_tokens": context,
        "context": " ".join(context),
        "gold": {"two": two, "three": three},
        "baseline": [],
        "hybrid": [],
    }


def _r12_families(manifest_path: Path) -> set[str]:
    manifest = read_json(manifest_path)
    if manifest.get("schema") != "cnime-nextword-r12-total-frozen-seal-v1":
        raise ValueError("invalid R12 seal manifest")
    return {
        str(source["source_family"]) for source in manifest["sources"]
    }


def seal_frozen(
    protocol_path: Path,
    source_lock_path: Path,
    inventory_database: Path,
    prior_case_paths: Sequence[Path],
    r12_seal_manifest: Path,
    output: Path,
    manifest_path: Path,
    *,
    project_root: Path,
) -> dict[str, object]:
    for target in (output, manifest_path):
        if target.exists():
            raise FileExistsError(f"R14 frozen output exists: {target}")
    protocol = load_protocol(protocol_path, project_root=project_root)
    source_lock = load_source_lock(
        source_lock_path, protocol_path=protocol_path
    )
    prior_semantics = load_prior_semantics(prior_case_paths)
    r12_families = _r12_families(r12_seal_manifest)
    r14_families = {
        str(source["family"]) for source in source_lock["sources"]
    }
    if r12_families & r14_families:
        raise ValueError("R14 source family overlaps R12")
    maximum = int(protocol["sealing"]["cases_per_domain"])
    seed = str(protocol["sealing"]["seed"])
    connection = sqlite3.connect(
        f"file:{inventory_database.resolve()}?mode=ro", uri=True
    )
    selected: list[dict[str, object]] = []
    statistics: dict[str, object] = {}
    try:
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
            segments = 0
            for _, identity, raw_text in sorted(
                documents, key=lambda value: (-value[0], value[1])
            ):
                for segment_index, raw_segment in enumerate(
                    BOUNDARY_RE.split(raw_text)
                ):
                    clean = _clean_text(raw_segment)
                    if clean is None:
                        continue
                    segments += 1
                    fingerprint = hashlib.sha256(
                        clean.encode("utf-8")
                    ).hexdigest()
                    if connection.execute(
                        "SELECT 1 FROM fingerprints WHERE fingerprint = ?",
                        (fingerprint,),
                    ).fetchone():
                        excluded_train += 1
                        continue
                    tokens = _tokenize(clean)
                    for position in range(1, len(tokens) - 2):
                        row = _case_row(
                            identity=f"{identity}:{segment_index}",
                            domain=domain,
                            family=family,
                            tokens=tokens,
                            position=position,
                        )
                        if not all(
                            _valid_phrase(str(row["gold"][name]))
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
                for value in sorted(
                    heap, key=lambda value: (-value[0], value[1])
                )
            ]
            if len(rows) != maximum:
                raise ValueError(
                    f"{domain}: only {len(rows)} isolated R14 cases"
                )
            selected.extend(rows)
            statistics[domain] = {
                "source_family": family,
                "documents_considered": len(documents),
                "segments_considered": segments,
                "cases": len(rows),
                "excluded_train_texts": excluded_train,
                "excluded_prior_semantics": excluded_prior,
            }
    finally:
        connection.close()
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
        "schema": SEAL_SCHEMA,
        "milestone": "M0.8/Q1.5-R14-03",
        "created_at_utc": _utc_now(),
        "access_state": "sealed",
        "opened_count": 0,
        "candidate_independent": True,
        "used_for_training": False,
        "used_for_selection": False,
        "used_for_calibration": False,
        "train_text_overlap": 0,
        "accessible_prior_semantic_overlap": 0,
        "r12_payload_read": False,
        "r12_source_family_overlap": 0,
        "cases": len(selected),
        "eligible": {"two": len(selected), "three": len(selected)},
        "domains": statistics,
        "protocol": {
            "path": str(protocol_path.resolve()),
            "sha256": sha256_file(protocol_path),
        },
        "source_lock": {
            "path": str(source_lock_path.resolve()),
            "sha256": sha256_file(source_lock_path),
        },
        "prior_semantic_evidence": [
            {
                "path": str(path.resolve()),
                "bytes": path.stat().st_size,
                "sha256": sha256_file(path),
            }
            for path in prior_case_paths
        ],
        "r12_boundary_evidence": {
            "path": str(r12_seal_manifest.resolve()),
            "sha256": sha256_file(r12_seal_manifest),
            "case_payload_read": False,
        },
        "output": {
            "path": str(output.resolve()),
            "bytes": output.stat().st_size,
            "sha256": sha256_file(output),
        },
    }
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    manifest_path.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return manifest


def open_frozen(
    protocol_path: Path,
    source_lock_path: Path,
    seal_manifest_path: Path,
    sealed_cases: Path,
    opened_cases: Path,
    receipt_path: Path,
    *,
    project_root: Path,
) -> dict[str, object]:
    if receipt_path.exists() or opened_cases.exists():
        raise FileExistsError("R14 frozen set may be opened only once")
    protocol = load_protocol(protocol_path, project_root=project_root)
    load_source_lock(source_lock_path, protocol_path=protocol_path)
    seal = read_json(seal_manifest_path)
    if (
        seal.get("schema") != SEAL_SCHEMA
        or seal.get("access_state") != "sealed"
        or seal.get("opened_count") != 0
        or seal.get("output", {}).get("sha256")
        != sha256_file(sealed_cases)
    ):
        raise ValueError("R14 seal is invalid")
    opened_cases.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(sealed_cases, opened_cases)
    runtime = {}
    for name, reference in protocol["runtime"].items():
        runtime[name] = {
            "path": str(
                _verified_file(
                    project_root, reference, f"R14 {name}"
                )
            ),
            "bytes": int(reference["bytes"]),
            "sha256": str(reference["sha256"]),
        }
    receipt = {
        "schema": OPEN_SCHEMA,
        "milestone": "M0.8/Q1.5-R14-04",
        "opened_at_utc": _utc_now(),
        "opened_once": True,
        "opened_count": 1,
        "maximum_opens": 1,
        "used_for_training": False,
        "used_for_selection": False,
        "used_for_calibration": False,
        "runtime_locked": True,
        "r12_payload_read": False,
        "seal": {
            "path": str(seal_manifest_path.resolve()),
            "sha256": sha256_file(seal_manifest_path),
        },
        "source_lock": {
            "path": str(source_lock_path.resolve()),
            "sha256": sha256_file(source_lock_path),
        },
        "opened_cases": {
            "path": str(opened_cases.resolve()),
            "bytes": opened_cases.stat().st_size,
            "sha256": sha256_file(opened_cases),
        },
        "runtime": runtime,
    }
    receipt_path.parent.mkdir(parents=True, exist_ok=True)
    receipt_path.write_text(
        json.dumps(receipt, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return receipt


def evaluate_once(
    protocol_path: Path,
    receipt_path: Path,
    executable: Path,
    parity_fixture: Path,
    rust_report: Path,
    parity_report: Path,
    *,
    project_root: Path,
) -> dict[str, object]:
    if rust_report.exists() or parity_report.exists():
        raise FileExistsError("R14 runtime may be evaluated only once")
    protocol = load_protocol(protocol_path, project_root=project_root)
    receipt = read_json(receipt_path)
    if (
        receipt.get("schema") != OPEN_SCHEMA
        or receipt.get("opened_once") is not True
        or receipt.get("opened_count") != 1
    ):
        raise ValueError("R14 open receipt is invalid")
    for name, locked in receipt["runtime"].items():
        reference = protocol["runtime"][name]
        if (
            locked["sha256"] != reference["sha256"]
            or sha256_file(Path(str(locked["path"])))
            != reference["sha256"]
        ):
            raise ValueError(f"R14 runtime changed after open: {name}")
    rust_report.parent.mkdir(parents=True, exist_ok=True)
    runtime = receipt["runtime"]
    command = [
        str(executable.resolve(strict=True)),
        "batch-evaluate",
        "--index",
        str(runtime["phrase_index"]["path"]),
        "--input",
        str(receipt["opened_cases"]["path"]),
        "--out",
        str(rust_report.resolve()),
        "--ranker",
        str(runtime["ranker"]["path"]),
        "--calibration",
        str(runtime["calibration"]["path"]),
    ]
    subprocess.run(command, check=True)
    subprocess.run(
        [
            str(executable.resolve(strict=True)),
            "parity",
            "--index",
            str(runtime["phrase_index"]["path"]),
            "--fixture",
            str(parity_fixture.resolve(strict=True)),
            "--out",
            str(parity_report.resolve()),
        ],
        check=True,
    )
    return {
        "rust_report": {
            "path": str(rust_report.resolve()),
            "bytes": rust_report.stat().st_size,
            "sha256": sha256_file(rust_report),
        },
        "parity_report": {
            "path": str(parity_report.resolve()),
            "bytes": parity_report.stat().st_size,
            "sha256": sha256_file(parity_report),
        },
    }


def close_confirmation(
    protocol_path: Path,
    receipt_path: Path,
    rust_report_path: Path,
    parity_report_path: Path,
    output: Path,
    *,
    project_root: Path,
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"R14 confirmation exists: {output}")
    protocol = load_protocol(protocol_path, project_root=project_root)
    receipt = read_json(receipt_path)
    report = read_json(rust_report_path)
    parity = read_json(parity_report_path)
    if (
        receipt.get("schema") != OPEN_SCHEMA
        or receipt.get("opened_count") != 1
        or report.get("schema")
        != "cnime-nextword-r14-rust-batch-evaluation-v1"
        or report.get("split") != "r14-frozen"
        or report.get("new_frozen_read") is not True
        or report.get("r14_frozen_read") is not True
        or report.get("int8_ranker_used") is not True
        or report.get("fusion_calibration_used") is not True
    ):
        raise ValueError("R14 runtime report does not prove the locked run")
    if (
        parity.get("schema")
        != "cnime-compact-phrase-index-parity-v1"
        or parity.get("prefix_match") is not True
        or parity.get("candidate_count_match") is not True
    ):
        raise ValueError("R14 Python/Rust parity failed")
    domain_hits: dict[str, Counter[str]] = {
        domain: Counter() for domain in DOMAINS
    }
    for row in report["case_results"]:
        domain = str(row["domain"])
        for span in ("two", "three"):
            hit = row.get(span)
            if hit is not None:
                domain_hits[domain]["eligible"] += 1
                domain_hits[domain]["raw_hits"] += int(hit["raw"])
                domain_hits[domain]["selected_hits"] += int(
                    hit["selected"]
                )
    gate = protocol["confirmation_gate"]
    checks = {
        "cases": int(report["cases"])
        == int(protocol["sealing"]["cases_per_domain"]) * len(DOMAINS),
        "all_domains_nonzero_raw_hits": all(
            values["raw_hits"] > 0 for values in domain_hits.values()
        ),
        "index_bytes": int(protocol["runtime"]["phrase_index"]["bytes"])
        <= int(gate["maximum_index_bytes"]),
        "peak_working_set": int(report["peak_working_set_bytes"])
        <= int(gate["maximum_peak_working_set_bytes"]),
        "throughput": float(report["cases_per_second"])
        >= float(gate["minimum_rust_cases_per_second"]),
        "selected_pool": int(report["maximum_selected_pool_size"])
        <= int(gate["maximum_selected_pool"]),
        "python_rust_parity": True,
        "single_open": receipt["opened_count"] == 1,
        "no_training_selection_calibration": all(
            receipt[name] is False
            for name in (
                "used_for_training",
                "used_for_selection",
                "used_for_calibration",
            )
        ),
    }
    passed = all(checks.values())
    confirmation = {
        "schema": CONFIRMATION_SCHEMA,
        "milestone": "M0.8/Q1.5-R14-06",
        "closed_at_utc": _utc_now(),
        "status": (
            "confirmed-promoted-r10-r11-runtime"
            if passed
            else "closed-without-confirmation"
        ),
        "passed": passed,
        "r14_closed": True,
        "r14_may_be_reopened": False,
        "r14_may_be_used_for_training": False,
        "r14_may_be_used_for_selection": False,
        "r14_may_be_used_for_calibration": False,
        "failed_r13_assets_used": False,
        "r12_payload_read": False,
        "checks": checks,
        "domains": {
            domain: dict(values)
            for domain, values in domain_hits.items()
        },
        "summary": {
            "cases": report["cases"],
            "raw_hits": {
                "two": report["two"]["raw_hits"],
                "three": report["three"]["raw_hits"],
            },
            "selected_hits": {
                "two": report["two"]["selected_hits"],
                "three": report["three"]["selected_hits"],
            },
            "cases_per_second": report["cases_per_second"],
            "peak_working_set_bytes": report[
                "peak_working_set_bytes"
            ],
            "maximum_selected_pool_size": report[
                "maximum_selected_pool_size"
            ],
        },
        "inputs": {
            "protocol": {
                "path": str(protocol_path.resolve()),
                "sha256": sha256_file(protocol_path),
            },
            "open_receipt": {
                "path": str(receipt_path.resolve()),
                "sha256": sha256_file(receipt_path),
            },
            "rust_report": {
                "path": str(rust_report_path.resolve()),
                "sha256": sha256_file(rust_report_path),
            },
            "parity_report": {
                "path": str(parity_report_path.resolve()),
                "sha256": sha256_file(parity_report_path),
            },
        },
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(
        json.dumps(confirmation, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return confirmation
