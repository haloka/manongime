"""R6 disjoint-case frozen sealing and one-shot aligned access control."""

from __future__ import annotations

import hashlib
import json
from collections import Counter
from collections.abc import Mapping
from datetime import datetime, timezone
from pathlib import Path

from .r5_frozen import sample_source_cases, sha256_file


LOCK_SCHEMA = "cnime-nextword-r6-independent-source-lock-v1"
MANIFEST_SCHEMA = "cnime-nextword-r6-frozen-seal-v1"
GATE_SCHEMA = "cnime-nextword-r6-frozen-unlock-gate-v1"


def semantic_fingerprint(row: Mapping[str, object]) -> str:
    return hashlib.sha256(
        (
            f"{row['domain']}\0{row['context']}\0"
            f"{json.dumps(row['gold'], ensure_ascii=False, sort_keys=True)}"
        ).encode()
    ).hexdigest()


def load_source_lock(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if value.get("schema") != LOCK_SCHEMA:
        raise ValueError(f"{path}: unsupported R6 frozen source lock")
    sources = value.get("sources")
    if not isinstance(sources, list) or len(sources) != 5:
        raise ValueError("R6 frozen source lock must define five sources")
    if len({str(source["domain"]) for source in sources}) != 5:
        raise ValueError("R6 frozen source domains must be unique")
    selection = value.get("selection")
    if not isinstance(selection, Mapping):
        raise ValueError("R6 frozen selection contract is missing")
    if int(selection.get("oversample_factor", 0)) < 2:
        raise ValueError("R6 frozen oversampling must support R5 exclusion")
    return value


def load_r5_exclusions(
    lock: Mapping[str, object], r5_manifest_path: Path
) -> set[str]:
    expected = lock.get("r5_exclusion")
    if not isinstance(expected, Mapping):
        raise ValueError("R6 source lock has no R5 exclusion evidence")
    if sha256_file(r5_manifest_path) != str(expected["seal_manifest_sha256"]):
        raise ValueError("R5 exclusion manifest hash mismatch")
    manifest = json.loads(r5_manifest_path.read_text(encoding="utf-8"))
    if manifest.get("schema") != "cnime-nextword-r5-frozen-seal-v1":
        raise ValueError("R6 exclusion input is not an R5 frozen seal")
    cases_path = Path(str(manifest["cases"]["path"]))
    if (
        sha256_file(cases_path) != str(expected["cases_sha256"])
        or sha256_file(cases_path) != str(manifest["cases"]["sha256"])
    ):
        raise ValueError("R5 exclusion case hash mismatch")
    r5_source_lock = Path(str(manifest["source_lock"]["path"]))
    if sha256_file(r5_source_lock) != str(expected["source_lock_sha256"]):
        raise ValueError("R5 exclusion source-lock hash mismatch")
    blocked = set()
    with cases_path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source, 1):
            row = json.loads(raw)
            if row.get("split") != "r5-frozen":
                raise ValueError(
                    f"{cases_path}:{line_number}: invalid R5 exclusion split"
                )
            blocked.add(semantic_fingerprint(row))
    if len(blocked) != int(manifest["cases"]["count"]):
        raise ValueError("R5 exclusion set contains duplicate semantics")
    return blocked


def seal_independent_frozen(
    lock_path: Path,
    source_root: Path,
    r5_manifest_path: Path,
    output: Path,
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"frozen output already exists: {output}")
    lock = load_source_lock(lock_path)
    selection = lock["selection"]
    assert isinstance(selection, Mapping)
    maximum = int(selection["maximum_cases_per_domain"])
    oversample = int(selection["oversample_factor"])
    minimum_context = int(selection["minimum_context_tokens"])
    blocked = load_r5_exclusions(lock, r5_manifest_path)
    cases = []
    source_evidence = []
    overlap_rejections = 0
    for source in lock["sources"]:
        assert isinstance(source, Mapping)
        archive = source_root / str(source["archive"])
        if (
            archive.stat().st_size != int(source["bytes"])
            or sha256_file(archive) != str(source["sha256"])
        ):
            raise ValueError(f"independent source integrity mismatch: {archive}")
        sampled = sample_source_cases(
            archive,
            source,
            seed=str(selection["seed"]),
            maximum_cases=maximum * oversample,
            minimum_context_tokens=minimum_context,
        )
        selected = []
        for row in sampled:
            if semantic_fingerprint(row) in blocked:
                overlap_rejections += 1
                continue
            converted = dict(row)
            converted["split"] = "r6-frozen"
            converted["case_id"] = str(row["case_id"]).replace(
                "R5F-", "R6F-", 1
            )
            selected.append(converted)
            if len(selected) == maximum:
                break
        if len(selected) != maximum:
            raise ValueError(
                f"{source['source_id']}: only {len(selected)} disjoint R6 cases"
            )
        cases.extend(selected)
        source_evidence.append(
            {
                "source_id": source["source_id"],
                "domain": source["domain"],
                "archive": str(archive.resolve()),
                "bytes": archive.stat().st_size,
                "sha256": sha256_file(archive),
                "cases": len(selected),
            }
        )
    semantics = [semantic_fingerprint(row) for row in cases]
    if len(set(semantics)) != len(semantics) or set(semantics) & blocked:
        raise ValueError("R6 frozen cases are not semantically disjoint")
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
        "milestone": "M0.8/Q1.5-R6-00",
        "created_at_utc": datetime.now(timezone.utc).isoformat(),
        "access_state": "sealed",
        "opened_count": 0,
        "source_lock": {
            "path": str(lock_path.resolve()),
            "sha256": sha256_file(lock_path),
        },
        "candidate_independent": True,
        "same_source_family_as_r5": True,
        "used_for_training": False,
        "used_for_selection": False,
        "selection": dict(selection),
        "r5_exclusion": {
            "manifest_path": str(r5_manifest_path.resolve()),
            "manifest_sha256": sha256_file(r5_manifest_path),
            "blocked_semantics": len(blocked),
            "overlap_rejections": overlap_rejections,
            "final_semantic_overlap": 0,
        },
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
        "aligned_candidate_protocol": lock["aligned_candidate_protocol"],
        "promotion_gate": lock["promotion_gate"],
        "unlock_protocol": {
            "gate_schema": GATE_SCHEMA,
            "requires_validation_gates_passed": True,
            "requires_resource_gates_passed": True,
            "requires_generation_configuration_locked": True,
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
        raise ValueError("unsupported R6 frozen manifest")
    cases = manifest["cases"]
    cases_path = Path(str(cases["path"]))
    source_lock = manifest["source_lock"]
    source_lock_path = Path(str(source_lock["path"]))
    if (
        cases_path.stat().st_size <= 0
        or sha256_file(cases_path) != str(cases["sha256"])
    ):
        raise ValueError("R6 frozen case seal integrity mismatch")
    if sha256_file(source_lock_path) != str(source_lock["sha256"]):
        raise ValueError("R6 frozen source-lock integrity mismatch")
    if manifest.get("access_state") != "sealed":
        raise ValueError("R6 frozen set is no longer sealed")
    return manifest


def authorize_frozen_read(
    manifest_path: Path, gate_path: Path
) -> dict[str, object]:
    manifest = verify_seal(manifest_path)
    gate = json.loads(gate_path.read_text(encoding="utf-8"))
    if gate.get("schema") != GATE_SCHEMA:
        raise PermissionError("invalid R6 frozen unlock gate")
    checks = (
        gate.get("frozen_manifest_sha256") == sha256_file(manifest_path),
        gate.get("validation_gates_passed") is True,
        gate.get("resource_gates_passed") is True,
        gate.get("configuration_locked") is True,
        gate.get("generation_configuration_locked") is True,
        gate.get("frozen_used_for_selection") is False,
        int(gate.get("prior_frozen_opens", -1)) == 0,
    )
    if not all(checks):
        raise PermissionError("R6 frozen unlock prerequisites are not satisfied")
    return manifest
