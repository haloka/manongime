"""Fail-closed release checks for restricted training text.

The checker deliberately reports hashes and counts only.  It never writes a
matched source excerpt or a restricted entity surface to an evidence file.
"""

from __future__ import annotations

import hashlib
import json
import mmap
import re
import struct
import unicodedata
from fnmatch import fnmatch
from collections.abc import Iterator
from pathlib import Path

PHRASE_MAGIC = b"CNIMEPI1"
LEXICON_MAGICS = {b"CNIMELX2": 2, b"CNIMELX3": 3}
TEXT_SUFFIXES = frozenset(
    {".csv", ".json", ".jsonl", ".md", ".tsv", ".txt", ".yaml", ".yml"}
)
NON_ALNUM = re.compile(r"[\W_]+", flags=re.UNICODE)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def normalize_fragment(value: str) -> str:
    normalized = unicodedata.normalize("NFKC", value).casefold()
    return NON_ALNUM.sub("", normalized)


def is_cjk(character: str) -> bool:
    value = ord(character)
    return (
        0x3400 <= value <= 0x4DBF
        or 0x4E00 <= value <= 0x9FFF
        or 0xF900 <= value <= 0xFAFF
        or 0x20000 <= value <= 0x323AF
    )


def detect_encoding(data: bytes) -> str:
    if data.startswith(b"\xef\xbb\xbf"):
        candidates = ("utf-8-sig",)
    elif data.startswith((b"\xff\xfe", b"\xfe\xff")):
        candidates = ("utf-16",)
    else:
        sample = data[:8192]
        even_nuls = sample[0::2].count(0)
        odd_nuls = sample[1::2].count(0)
        utf16_likely = max(even_nuls, odd_nuls) >= max(8, len(sample) // 8)
        candidates = (
            ("utf-8", "utf-16-le", "utf-16-be", "gb18030", "big5")
            if utf16_likely
            else ("utf-8", "gb18030", "big5")
        )
    errors = []
    for encoding in candidates:
        try:
            data.decode(encoding, errors="strict")
            if encoding == "utf-16":
                return "utf-16-le" if data.startswith(b"\xff\xfe") else "utf-16-be"
            if encoding == "utf-8-sig":
                return "utf-8"
            return encoding
        except UnicodeDecodeError as error:
            errors.append(f"{encoding}:{error.start}")
    raise ValueError("restricted source cannot be decoded: " + ",".join(errors))


def detect_and_decode(data: bytes) -> str:
    encoding = detect_encoding(data)
    return data.decode(encoding, errors="strict").lstrip("\ufeff")


def _small_length(data: mmap.mmap, cursor: int) -> tuple[int, int]:
    value = data[cursor]
    if value < 255:
        return value, cursor + 1
    return struct.unpack_from("<H", data, cursor + 1)[0], cursor + 3


def iter_compact_phrase_terms(path: Path) -> Iterator[str]:
    with path.open("rb") as source:
        data = mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ)
        try:
            if data[:8] != PHRASE_MAGIC:
                raise ValueError(f"unsupported compact phrase index: {path}")
            term_count = struct.unpack_from("<I", data, 36)[0]
            offsets = struct.unpack_from("<Q", data, 40)[0]
            blob = struct.unpack_from("<Q", data, 48)[0]
            block_size = struct.unpack_from("<I", data, 136)[0]
            if block_size != 32:
                raise ValueError("unsupported compact phrase term block")
            block_count = (term_count + block_size - 1) // block_size
            emitted = 0
            for block in range(block_count):
                start = struct.unpack_from("<I", data, offsets + block * 4)[0]
                end = struct.unpack_from("<I", data, offsets + (block + 1) * 4)[0]
                cursor = blob + start
                block_end = blob + end
                previous = b""
                count = min(block_size, term_count - emitted)
                for _ in range(count):
                    prefix, cursor = _small_length(data, cursor)
                    suffix_length, cursor = _small_length(data, cursor)
                    if prefix > len(previous) or cursor + suffix_length > block_end:
                        raise ValueError("invalid front-coded compact phrase term")
                    previous = previous[:prefix] + data[
                        cursor : cursor + suffix_length
                    ]
                    cursor += suffix_length
                    emitted += 1
                    yield previous.decode("utf-8")
            if emitted != term_count:
                raise ValueError("compact phrase term count drifted")
        finally:
            data.close()


def iter_compiled_lexicon_terms(path: Path) -> Iterator[str]:
    with path.open("rb") as source:
        data = mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ)
        try:
            magic = bytes(data[:8])
            expected_version = LEXICON_MAGICS.get(magic)
            if expected_version is None or len(data) < 80:
                raise ValueError(f"unsupported compiled lexicon: {path}")
            actual_version = struct.unpack_from("<I", data, 8)[0]
            if actual_version != expected_version:
                raise ValueError(f"compiled lexicon magic/version mismatch: {path}")
            entry_count = struct.unpack_from("<I", data, 28)[0]
            entry_table = struct.unpack_from("<Q", data, 64)[0]
            blob = struct.unpack_from("<Q", data, 72)[0]
            for index in range(entry_count):
                offset = entry_table + index * 24
                relative = struct.unpack_from("<I", data, offset + 8)[0]
                length = struct.unpack_from("<H", data, offset + 12)[0]
                yield data[blob + relative : blob + relative + length].decode(
                    "utf-8"
                )
        finally:
            data.close()


def iter_text_lines(path: Path) -> Iterator[str]:
    text = detect_and_decode(path.read_bytes())
    yield from text.splitlines()


def _windows(value: str, width: int) -> Iterator[str]:
    if len(value) < width:
        return
    for index in range(len(value) - width + 1):
        yield value[index : index + width]


def collect_release_patterns(
    install_root: Path,
    attested_artifacts: list[dict[str, object]],
    minimum_excerpt_characters: int,
    minimum_cjk_characters: int,
    entity_hashes: dict[int, set[str]],
) -> tuple[
    dict[str, set[str]],
    dict[str, int],
    list[dict[str, object]],
]:
    patterns: dict[str, set[str]] = {}
    entity_matches: list[dict[str, object]] = []
    statistics = {
        "phrase_terms": 0,
        "lexicon_terms": 0,
        "text_lines": 0,
        "excerpt_patterns": 0,
    }

    def add(value: str, relative: str) -> None:
        if (
            len(value) < minimum_excerpt_characters
            and not entity_hashes
        ):
            return
        normalized = normalize_fragment(value)
        for pattern in _windows(normalized, minimum_excerpt_characters):
            if sum(is_cjk(character) for character in pattern) >= minimum_cjk_characters:
                patterns.setdefault(pattern, set()).add(relative)
        if len(entity_matches) >= 64:
            return
        for length, wanted in entity_hashes.items():
            for candidate in _windows(normalized, length):
                digest = hashlib.sha256(candidate.encode("utf-8")).hexdigest()
                if digest in wanted:
                    entity_matches.append(
                        {
                            "release_path": relative,
                            "entity_sha256": digest,
                            "normalized_length": length,
                        }
                    )
                    if len(entity_matches) >= 64:
                        return

    explicitly_parsed: set[str] = set()
    for artifact in attested_artifacts:
        relative = str(artifact["path"])
        path = install_root / Path(relative)
        if not path.is_file():
            continue
        artifact_class = str(artifact["artifact_class"])
        if artifact_class == "text-bearing-phrase-index":
            explicitly_parsed.add(relative)
            for term in iter_compact_phrase_terms(path):
                statistics["phrase_terms"] += 1
                add(term, relative)
        elif artifact_class == "compiled-lexicon":
            explicitly_parsed.add(relative)
            for term in iter_compiled_lexicon_terms(path):
                statistics["lexicon_terms"] += 1
                add(term, relative)

    for path in sorted(item for item in install_root.rglob("*") if item.is_file()):
        relative = path.relative_to(install_root).as_posix()
        if relative in explicitly_parsed or path.suffix.lower() not in TEXT_SUFFIXES:
            continue
        for line in iter_text_lines(path):
            statistics["text_lines"] += 1
            add(line, relative)
    statistics["excerpt_patterns"] = len(patterns)
    return patterns, statistics, entity_matches


def load_entity_hashes(path: Path) -> dict[int, set[str]]:
    result: dict[int, set[str]] = {}
    if not path.is_file():
        return result
    for number, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#") or line.startswith("sha256\t"):
            continue
        columns = line.split("\t")
        if len(columns) < 3:
            raise ValueError(f"invalid restricted entity hash row {number}")
        digest, length, _kind = columns[:3]
        if len(digest) != 64 or any(value not in "0123456789abcdef" for value in digest):
            raise ValueError(f"invalid restricted entity digest row {number}")
        result.setdefault(int(length), set()).add(digest)
    return result


def scan_restricted_sources(
    source_manifest_path: Path,
    patterns: dict[str, set[str]],
    maximum_matches: int = 64,
) -> tuple[list[dict[str, object]], dict[str, object]]:
    manifest = json.loads(source_manifest_path.read_text(encoding="utf-8"))
    if manifest.get("schema") != "cnime-data-asset-v1":
        raise ValueError("restricted source asset manifest is incompatible")
    source_root = source_manifest_path.parent
    matches: list[dict[str, object]] = []
    verified_bytes = 0
    if len({len(value) for value in patterns}) > 1:
        raise ValueError("release excerpt patterns have mixed widths")
    matcher = (
        re.compile("|".join(re.escape(value) for value in patterns))
        if patterns
        else None
    )
    for entry in manifest["files"]:
        path = source_root / Path(str(entry["path"]))
        data = path.read_bytes()
        if len(data) != int(entry["bytes"]):
            raise ValueError("restricted source file size changed")
        digest = hashlib.sha256(data).hexdigest()
        if digest.lower() != str(entry["sha256"]).lower():
            raise ValueError("restricted source file hash changed")
        verified_bytes += len(data)
        if matcher is None:
            continue
        normalized_source = normalize_fragment(detect_and_decode(data))
        for observed in matcher.finditer(normalized_source):
            pattern = observed.group(0)
            release_paths = patterns[pattern]
            pattern_hash = hashlib.sha256(pattern.encode("utf-8")).hexdigest()
            for release_path in sorted(release_paths):
                matches.append(
                    {
                        "release_path": release_path,
                        "source_file_sha256": digest,
                        "excerpt_sha256": pattern_hash,
                        "normalized_length": len(pattern),
                    }
                )
                if len(matches) >= maximum_matches:
                    return matches, {
                        "content_id": manifest["content_id"],
                        "files": len(manifest["files"]),
                        "verified_bytes": verified_bytes,
                        "scan_truncated": True,
                    }
    return matches, {
        "content_id": manifest["content_id"],
        "files": len(manifest["files"]),
        "verified_bytes": verified_bytes,
        "scan_truncated": False,
    }


def load_lexicon_source_binding(
    install_root: Path,
    relative: str,
    observed_sha256: str,
) -> tuple[dict[str, object] | None, str | None]:
    """Bind a rebuilt compiled lexicon to its immutable source manifest.

    The checked-in release attestation describes the filtering obligations and
    restricted lineage.  A generated lexicon source manifest supplies the
    exact identity for one incrementally rebuilt ``system.lexicon``.  Both are
    required: the manifest cannot grant a new artifact class or waive any
    content-policy requirement.
    """

    manifest_path = install_root / "lexicon-source-manifest.json"
    if relative != "system.lexicon" or not manifest_path.is_file():
        return None, None
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        if manifest.get("schema") != "cnime-lex-xl-source-v1":
            raise ValueError("schema is incompatible")
        output = manifest["output"]
        output_path = Path(str(output["file"]))
        if (
            output_path.is_absolute()
            or ".." in output_path.parts
            or output_path.as_posix() != relative
        ):
            raise ValueError("output path does not match the attested artifact")
        artifact_path = install_root / output_path
        expected_bytes = int(output["bytes"])
        if artifact_path.stat().st_size != expected_bytes:
            raise ValueError("output byte length does not match the artifact")
        expected_sha256 = str(output["sha256"]).lower()
        if expected_sha256 != observed_sha256.lower():
            raise ValueError("output digest does not match the artifact")
        if manifest.get("policy", {}).get("raw_source_excerpt_embedded") is not False:
            raise ValueError("raw-source exclusion is not asserted")
    except (KeyError, OSError, TypeError, ValueError, json.JSONDecodeError) as error:
        return None, str(error)
    return {
        "schema": "cnime-release-lineage-identity-binding-v1",
        "artifact": relative,
        "artifact_bytes": expected_bytes,
        "artifact_sha256": observed_sha256,
        "manifest": manifest_path.name,
        "manifest_sha256": sha256_file(manifest_path),
        "raw_source_excerpt_embedded": False,
    }, None


def validate_attestation(
    install_root: Path,
    policy: dict[str, object],
    attestation: dict[str, object],
    entity_hashes: dict[int, set[str]],
) -> tuple[
    list[str],
    list[dict[str, object]],
    list[dict[str, object]],
]:
    errors: list[str] = []
    artifacts = [dict(value) for value in attestation.get("artifacts", [])]
    lineage_identity_bindings: list[dict[str, object]] = []
    attested_paths = {str(value["path"]) for value in artifacts}
    required_globs = list(policy["attestation_required_globs"])
    for path in sorted(item for item in install_root.rglob("*") if item.is_file()):
        relative = path.relative_to(install_root).as_posix()
        if (
            any(fnmatch(relative, pattern) for pattern in required_globs)
            and relative not in attested_paths
        ):
            errors.append(
                f"release content artifact has no lineage attestation: {relative}"
            )
    allowed = set(policy["restricted_derivatives"]["allowed_artifact_classes"])
    allowed_text_bearing = set(
        policy["restricted_derivatives"].get(
            "allowed_text_bearing_artifact_classes", []
        )
    )
    conditional = set(
        policy["restricted_derivatives"]["conditional_artifact_classes"]
    )
    for artifact in artifacts:
        relative = str(artifact["path"])
        path = install_root / Path(relative)
        required = bool(artifact.get("required", True))
        if not path.is_file():
            if required:
                errors.append(f"attested release artifact is missing: {relative}")
            continue
        observed = sha256_file(path)
        if observed.lower() != str(artifact["sha256"]).lower():
            binding, binding_error = load_lexicon_source_binding(
                install_root,
                relative,
                observed,
            )
            if binding is None:
                errors.append(
                    f"release artifact identity is not attested: {relative}"
                )
                if binding_error is not None:
                    errors.append(
                        "compiled lexicon lineage identity is invalid: "
                        f"{relative}: {binding_error}"
                    )
                continue
            lineage_identity_bindings.append(binding)
            artifact["identity_sha256"] = observed
            artifact["identity_binding"] = binding["schema"]
        artifact_class = str(artifact["artifact_class"])
        restricted_lineage = bool(artifact["restricted_source_lineage"])
        if not restricted_lineage:
            continue
        if artifact_class in allowed:
            if artifact_class in allowed_text_bearing:
                if not bool(artifact.get("processed_derivative")):
                    errors.append(
                        f"restricted text-bearing artifact is not attested as processed: {relative}"
                    )
                if not bool(artifact.get("content_filter_applied")):
                    errors.append(
                        f"restricted text-bearing artifact lacks content filtering: {relative}"
                    )
                if not bool(artifact.get("entity_filter_applied")):
                    errors.append(
                        f"restricted text-bearing artifact lacks entity filtering: {relative}"
                    )
            expected_magic = artifact.get("expected_magic")
            if expected_magic is not None:
                actual = path.read_bytes()[:8].decode("ascii", errors="replace")
                allowed_magic = (
                    [str(value) for value in expected_magic]
                    if isinstance(expected_magic, list)
                    else [str(expected_magic)]
                )
                if actual not in allowed_magic:
                    errors.append(
                        f"quantized artifact format is not recognized: {relative}"
                    )
        elif artifact_class in conditional:
            if not bool(artifact.get("entity_filter_applied")):
                errors.append(
                    f"restricted text-bearing artifact lacks entity filtering: {relative}"
                )
            if not entity_hashes:
                errors.append(
                    f"restricted text-bearing artifact lacks reviewed entity catalog: {relative}"
                )
        else:
            errors.append(
                f"restricted source lineage is prohibited for {artifact_class}: {relative}"
            )
    return errors, artifacts, lineage_identity_bindings


def check_release(
    *,
    install_root: Path,
    restricted_source_manifest: Path,
    policy_path: Path,
    attestation_path: Path,
    entity_hash_path: Path,
) -> dict[str, object]:
    policy = json.loads(policy_path.read_text(encoding="utf-8"))
    attestation = json.loads(attestation_path.read_text(encoding="utf-8"))
    if policy.get("schema") != "cnime-restricted-training-output-policy-v1":
        raise ValueError("release content policy schema is incompatible")
    if attestation.get("schema") != "cnime-release-content-attestation-v1":
        raise ValueError("release content attestation schema is incompatible")
    if (
        sha256_file(policy_path).lower()
        != str(attestation["policy_sha256"]).lower()
    ):
        raise ValueError("release content attestation targets another policy")

    entity_hashes = load_entity_hashes(entity_hash_path)
    errors, artifacts, lineage_identity_bindings = validate_attestation(
        install_root, policy, attestation, entity_hashes
    )
    restricted_artifacts = [
        value
        for value in artifacts
        if bool(value["restricted_source_lineage"])
        and (install_root / Path(str(value["path"]))).is_file()
    ]
    conditional_classes = set(
        policy["restricted_derivatives"]["conditional_artifact_classes"]
    )
    text_bearing_classes = conditional_classes | set(
        policy["restricted_derivatives"].get(
            "allowed_text_bearing_artifact_classes", []
        )
    )
    minimum = int(policy["source_excerpt"]["minimum_normalized_characters"])
    minimum_cjk = int(policy["source_excerpt"]["minimum_cjk_characters"])
    patterns, statistics, entity_matches = collect_release_patterns(
        install_root,
        artifacts,
        minimum,
        minimum_cjk,
        entity_hashes,
    )
    excerpt_matches, source = scan_restricted_sources(
        restricted_source_manifest, patterns
    )
    if excerpt_matches:
        errors.append(
            f"release contains {len(excerpt_matches)} restricted source excerpt match(es)"
        )
    if entity_matches:
        errors.append(
            f"release contains {len(entity_matches)} restricted novel entity match(es)"
        )

    report = {
        "schema": "cnime-release-content-policy-check-v1",
        "status": "passed" if not errors else "blocked",
        "policy_sha256": sha256_file(policy_path),
        "attestation_sha256": sha256_file(attestation_path),
        "lineage_identity_bindings": lineage_identity_bindings,
        "restricted_source": source,
        "release": {
            "root_name": install_root.name,
            "attested_artifacts": len(artifacts),
            "restricted_quantized_artifacts": sum(
                str(value["artifact_class"]) == "quantized-parameters"
                for value in restricted_artifacts
            ),
            "restricted_text_bearing_artifacts": sum(
                str(value["artifact_class"]) in text_bearing_classes
                for value in restricted_artifacts
            ),
            **statistics,
        },
        "entity_catalog": {
            "sha256": sha256_file(entity_hash_path),
            "entries": sum(len(values) for values in entity_hashes.values()),
            "plaintext_entities_in_report": False,
        },
        "entity_matches": entity_matches,
        "excerpt_matches": excerpt_matches,
        "errors": errors,
        "source_text_written_to_evidence": False,
    }
    return report
