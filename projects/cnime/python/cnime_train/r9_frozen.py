"""One-shot different-family frozen sealing for Q1.5 R9."""

from __future__ import annotations

import hashlib
import json
import tarfile
from collections import Counter
from collections.abc import Mapping, Sequence
from datetime import datetime, timezone
from pathlib import Path

from .r5_frozen import sample_source_cases, sha256_file


LOCK_SCHEMA = "cnime-nextword-r9-independent-source-lock-v1"
MANIFEST_SCHEMA = "cnime-nextword-r9-frozen-seal-v1"
GATE_SCHEMA = "cnime-nextword-r9-frozen-unlock-gate-v1"


def cross_domain_fingerprint(row: Mapping[str, object]) -> str:
    """Identify equivalent context/gold cases without trusting domain labels."""

    return hashlib.sha256(
        (
            f"{row['context']}\0"
            f"{json.dumps(row['gold'], ensure_ascii=False, sort_keys=True)}"
        ).encode()
    ).hexdigest()


def load_source_lock(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if value.get("schema") != LOCK_SCHEMA:
        raise ValueError(f"{path}: unsupported R9 frozen source lock")
    upstream = value.get("upstream")
    if (
        value.get("created_after_validation_selection") is not True
        or not isinstance(upstream, Mapping)
        or any(
            upstream.get(name) is not False
            for name in (
                "same_source_family_as_bq_training_or_validation",
                "same_source_family_as_r8_bq_test",
                "same_source_family_as_prior_clue_or_lcqmc_frozen",
            )
        )
    ):
        raise ValueError("R9 frozen source family is not independent")
    selection = value.get("validation_selection")
    if not isinstance(selection, Mapping):
        raise ValueError("R9 validation selection evidence is missing")
    selection_path = Path(str(selection["path"]))
    if (
        sha256_file(selection_path) != str(selection["sha256"])
        or selection.get("frozen_used_for_selection") is not False
    ):
        raise ValueError("R9 validation selection evidence changed")
    generation = value.get("generation_lock")
    if (
        not isinstance(generation, Mapping)
        or generation.get("device") != "cuda"
        or generation.get("mapping_locked_before_open") is not True
        or generation.get("retrieval_domain_mapping") != {}
    ):
        raise ValueError("R9 frozen generation/scoping lock is invalid")
    sources = value.get("sources")
    if not isinstance(sources, list) or len(sources) != 1:
        raise ValueError("R9 frozen lock must define one independent source")
    return value


def _load_prior_exclusions(
    lock: Mapping[str, object], manifests: Sequence[Path]
) -> set[str]:
    expected = lock.get("prior_frozen_exclusions")
    if (
        not isinstance(expected, Sequence)
        or isinstance(expected, (str, bytes))
        or len(expected) != len(manifests)
    ):
        raise ValueError("R9 prior frozen exclusions differ from the lock")
    blocked: set[str] = set()
    for evidence, path in zip(expected, manifests, strict=True):
        if not isinstance(evidence, Mapping):
            raise ValueError("R9 prior exclusion evidence is invalid")
        if sha256_file(path) != str(evidence["seal_manifest_sha256"]):
            raise ValueError(f"{evidence['milestone']} seal hash mismatch")
        manifest = json.loads(path.read_text(encoding="utf-8"))
        milestone = str(evidence["milestone"]).lower()
        if manifest.get("schema") != (
            f"cnime-nextword-{milestone}-frozen-seal-v1"
        ):
            raise ValueError(f"{evidence['milestone']} seal schema mismatch")
        cases_path = Path(str(manifest["cases"]["path"]))
        source_lock = Path(str(manifest["source_lock"]["path"]))
        if (
            sha256_file(cases_path) != str(evidence["cases_sha256"])
            or sha256_file(source_lock)
            != str(evidence["source_lock_sha256"])
        ):
            raise ValueError(f"{evidence['milestone']} exclusion changed")
        with cases_path.open(encoding="utf-8") as source:
            blocked.update(
                cross_domain_fingerprint(json.loads(raw)) for raw in source
            )
    return blocked


def _verify_tar_member(archive: Path, source: Mapping[str, object]) -> None:
    with tarfile.open(archive, "r:*") as package:
        member = package.extractfile(str(source["member"]))
        if member is None:
            raise ValueError(f"{archive}: missing {source['member']}")
        payload = member.read()
    if (
        len(payload) != int(source["member_bytes"])
        or hashlib.sha256(payload).hexdigest()
        != str(source["member_sha256"])
        or len(payload.decode("utf-8").splitlines()) != int(source["rows"])
    ):
        raise ValueError("R9 frozen tar member integrity mismatch")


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
    blocked = _load_prior_exclusions(lock, prior_manifests)
    cases: list[dict[str, object]] = []
    evidence = []
    overlap_rejections = 0
    for source in lock["sources"]:
        assert isinstance(source, Mapping)
        archive = source_root / str(source["archive"])
        if (
            archive.stat().st_size != int(source["archive_bytes"])
            or sha256_file(archive) != str(source["archive_sha256"])
        ):
            raise ValueError(f"R9 frozen archive changed: {archive}")
        _verify_tar_member(archive, source)
        sampled = sample_source_cases(
            archive,
            source,
            seed=str(selection["seed"]),
            maximum_cases=maximum * int(selection["oversample_factor"]),
            minimum_context_tokens=int(selection["minimum_context_tokens"]),
        )
        for row in sampled:
            if cross_domain_fingerprint(row) in blocked:
                overlap_rejections += 1
                continue
            converted = dict(row)
            converted["split"] = "r9-frozen"
            converted["case_id"] = str(row["case_id"]).replace(
                "R5F-", "R9F-", 1
            )
            cases.append(converted)
            if len(cases) == maximum:
                break
        evidence.append(
            {
                "source_id": source["source_id"],
                "domain": source["domain"],
                "archive": str(archive.resolve()),
                "archive_bytes": archive.stat().st_size,
                "archive_sha256": sha256_file(archive),
                "member": source["member"],
                "member_bytes": source["member_bytes"],
                "member_sha256": source["member_sha256"],
            }
        )
    if len(cases) != maximum:
        raise ValueError(f"only {len(cases)} disjoint R9 frozen cases")
    fingerprints = [cross_domain_fingerprint(row) for row in cases]
    if len(set(fingerprints)) != len(fingerprints) or set(fingerprints) & blocked:
        raise ValueError("R9 frozen cases are not semantically disjoint")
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
        "milestone": "M0.8/Q1.5-R9-09",
        "created_at_utc": datetime.now(timezone.utc).isoformat(),
        "access_state": "sealed",
        "opened_count": 0,
        "candidate_independent": True,
        "different_source_family": True,
        "used_for_training": False,
        "used_for_selection": False,
        "cross_domain_semantic_exclusion": True,
        "source_lock": {
            "path": str(lock_path.resolve()),
            "sha256": sha256_file(lock_path),
        },
        "validation_selection": lock["validation_selection"],
        "generation_lock": lock["generation_lock"],
        "selected_configuration": lock["selected_configuration"],
        "resource_gate": lock["resource_gate"],
        "frozen_gate": lock["frozen_gate"],
        "prior_frozen_exclusion": {
            "blocked_semantics": len(blocked),
            "overlap_rejections": overlap_rejections,
            "final_semantic_overlap": 0,
        },
        "sources": evidence,
        "cases": {
            "path": str(cases_path.resolve()),
            "sha256": sha256_file(cases_path),
            "count": len(cases),
            "domains": dict(
                sorted(Counter(str(row["domain"]) for row in cases).items())
            ),
            "eligible": {
                span: sum(row["gold"][span] is not None for row in cases)
                for span in ("one", "two", "three")
            },
        },
        "unlock_protocol": {
            "gate_schema": GATE_SCHEMA,
            "maximum_opens": 1,
            "requires_locked_validation_and_resources": True,
        },
    }
    (output / "seal.manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return manifest


def verify_seal(path: Path) -> dict[str, object]:
    manifest = json.loads(path.read_text(encoding="utf-8"))
    if manifest.get("schema") != MANIFEST_SCHEMA:
        raise ValueError("unsupported R9 frozen manifest")
    cases = manifest["cases"]
    source_lock = manifest["source_lock"]
    if (
        manifest.get("access_state") != "sealed"
        or manifest.get("different_source_family") is not True
        or sha256_file(Path(str(cases["path"]))) != str(cases["sha256"])
        or sha256_file(Path(str(source_lock["path"])))
        != str(source_lock["sha256"])
    ):
        raise ValueError("R9 frozen seal integrity failed")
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
        gate.get("teacher_gates_passed") is True,
        gate.get("resource_gates_passed") is True,
        gate.get("configuration_locked") is True,
        gate.get("generation_configuration_locked") is True,
        gate.get("frozen_used_for_selection") is False,
        gate.get("source_family_independent") is True,
        gate.get("bank_specific_retrieval_scoped") is True,
        int(gate.get("prior_frozen_opens", -1)) == 0,
    )
    if not all(checks):
        raise PermissionError("R9 frozen unlock prerequisites are not satisfied")
    return manifest
