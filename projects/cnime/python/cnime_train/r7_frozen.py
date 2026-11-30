"""Different-source, one-shot frozen evaluation support for Q1.5 R7."""

from __future__ import annotations

import json
from collections import Counter
from collections.abc import Mapping, Sequence
from datetime import datetime, timezone
from pathlib import Path

from .r5_frozen import sample_source_cases, sha256_file
from .r6_frozen import semantic_fingerprint


LOCK_SCHEMA = "cnime-nextword-r7-independent-source-lock-v1"
MANIFEST_SCHEMA = "cnime-nextword-r7-frozen-seal-v1"
GATE_SCHEMA = "cnime-nextword-r7-frozen-unlock-gate-v1"


def load_source_lock(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if value.get("schema") != LOCK_SCHEMA:
        raise ValueError(f"{path}: unsupported R7 frozen source lock")
    if value.get("created_after_validation_gate") is not True:
        raise ValueError("R7 source lock predates the validation gate")
    sources = value.get("sources")
    if not isinstance(sources, list) or not sources:
        raise ValueError("R7 frozen source lock has no sources")
    upstream = value.get("upstream")
    if not isinstance(upstream, Mapping) or any(
        upstream.get(name) is not False
        for name in (
            "same_source_family_as_training",
            "same_source_family_as_r5",
            "same_source_family_as_r6",
        )
    ):
        raise ValueError("R7 frozen source family is not independent")
    selection = value.get("selection")
    if not isinstance(selection, Mapping):
        raise ValueError("R7 frozen selection contract is missing")
    if int(selection.get("oversample_factor", 0)) < 2:
        raise ValueError("R7 oversampling cannot enforce prior exclusions")
    return value


def _load_exclusion(
    expected: Mapping[str, object], manifest_path: Path
) -> set[str]:
    if sha256_file(manifest_path) != str(
        expected["seal_manifest_sha256"]
    ):
        raise ValueError(f"{expected['milestone']} seal hash mismatch")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    milestone = str(expected["milestone"]).lower()
    if manifest.get("schema") != f"cnime-nextword-{milestone}-frozen-seal-v1":
        raise ValueError(f"{expected['milestone']} exclusion seal is invalid")
    cases_path = Path(str(manifest["cases"]["path"]))
    source_lock = Path(str(manifest["source_lock"]["path"]))
    if (
        sha256_file(cases_path) != str(expected["cases_sha256"])
        or sha256_file(source_lock) != str(expected["source_lock_sha256"])
    ):
        raise ValueError(f"{expected['milestone']} exclusion input changed")
    blocked = set()
    with cases_path.open(encoding="utf-8") as source:
        for raw in source:
            blocked.add(semantic_fingerprint(json.loads(raw)))
    if len(blocked) != int(manifest["cases"]["count"]):
        raise ValueError(f"{expected['milestone']} exclusion has duplicates")
    return blocked


def load_prior_exclusions(
    lock: Mapping[str, object],
    prior_manifests: Sequence[Path],
) -> set[str]:
    expected = lock.get("prior_frozen_exclusions")
    if not isinstance(expected, Sequence) or isinstance(expected, (str, bytes)):
        raise ValueError("R7 prior frozen exclusions are missing")
    if len(expected) != len(prior_manifests):
        raise ValueError("R7 exclusion manifest count differs from lock")
    blocked: set[str] = set()
    for evidence, manifest_path in zip(
        expected, prior_manifests, strict=True
    ):
        if not isinstance(evidence, Mapping):
            raise ValueError("R7 exclusion evidence is invalid")
        blocked.update(_load_exclusion(evidence, manifest_path))
    return blocked


def seal_independent_frozen(
    lock_path: Path,
    source_root: Path,
    prior_manifests: Sequence[Path],
    output: Path,
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"frozen output already exists: {output}")
    lock = load_source_lock(lock_path)
    selection = lock["selection"]
    assert isinstance(selection, Mapping)
    maximum = int(selection["maximum_cases"])
    oversample = int(selection["oversample_factor"])
    minimum_context = int(selection["minimum_context_tokens"])
    blocked = load_prior_exclusions(lock, prior_manifests)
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
            raise ValueError(f"R7 source integrity mismatch: {archive}")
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
            converted["split"] = "r7-frozen"
            converted["case_id"] = str(row["case_id"]).replace(
                "R5F-", "R7F-", 1
            )
            selected.append(converted)
            if len(selected) == maximum:
                break
        if len(selected) != maximum:
            raise ValueError(
                f"{source['source_id']}: only {len(selected)} R7 cases"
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
        raise ValueError("R7 frozen cases are not semantically disjoint")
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
        "milestone": "M0.8/Q1.5-R7-06",
        "created_at_utc": datetime.now(timezone.utc).isoformat(),
        "access_state": "sealed",
        "opened_count": 0,
        "source_lock": {
            "path": str(lock_path.resolve()),
            "sha256": sha256_file(lock_path),
        },
        "candidate_independent": True,
        "different_source_family": True,
        "used_for_training": False,
        "used_for_selection": False,
        "selection": dict(selection),
        "prior_frozen_exclusion": {
            "manifests": [
                {
                    "path": str(path.resolve()),
                    "sha256": sha256_file(path),
                }
                for path in prior_manifests
            ],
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
        "validation_promotion_gate": lock["validation_promotion_gate"],
        "resource_gate": lock["resource_gate"],
        "unlock_protocol": {
            "gate_schema": GATE_SCHEMA,
            "requires_validation_gates_passed": True,
            "requires_resource_gates_passed": True,
            "requires_generation_configuration_locked": True,
            "maximum_opens": 1,
        },
    }
    (output / "seal.manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return manifest


def verify_seal(manifest_path: Path) -> dict[str, object]:
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if manifest.get("schema") != MANIFEST_SCHEMA:
        raise ValueError("unsupported R7 frozen manifest")
    cases = manifest["cases"]
    cases_path = Path(str(cases["path"]))
    source_lock = manifest["source_lock"]
    source_lock_path = Path(str(source_lock["path"]))
    if (
        cases_path.stat().st_size <= 0
        or sha256_file(cases_path) != str(cases["sha256"])
    ):
        raise ValueError("R7 frozen case seal integrity mismatch")
    if sha256_file(source_lock_path) != str(source_lock["sha256"]):
        raise ValueError("R7 frozen source-lock integrity mismatch")
    if (
        manifest.get("access_state") != "sealed"
        or manifest.get("different_source_family") is not True
    ):
        raise ValueError("R7 frozen set is not sealed and independent")
    return manifest


def authorize_frozen_read(
    manifest_path: Path, gate_path: Path
) -> dict[str, object]:
    manifest = verify_seal(manifest_path)
    gate = json.loads(gate_path.read_text(encoding="utf-8"))
    checks = (
        gate.get("schema") == GATE_SCHEMA,
        gate.get("frozen_manifest_sha256") == sha256_file(manifest_path),
        gate.get("validation_gates_passed") is True,
        gate.get("resource_gates_passed") is True,
        gate.get("configuration_locked") is True,
        gate.get("generation_configuration_locked") is True,
        gate.get("frozen_used_for_selection") is False,
        gate.get("source_family_independent") is True,
        int(gate.get("prior_frozen_opens", -1)) == 0,
    )
    if not all(checks):
        raise PermissionError("R7 frozen unlock prerequisites are not satisfied")
    return manifest
