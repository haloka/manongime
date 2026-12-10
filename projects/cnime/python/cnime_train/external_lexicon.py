"""Quality-graded Wanxiang and Sogou sources for the LEX-XL candidate."""

from __future__ import annotations

import csv
import collections
import hashlib
import json
import math
import os
import re
import shutil
import sqlite3
import struct
import unicodedata
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import Iterator

from .lex_xl import active_files, body_rows, parse_number


SCHEMA = "cnime-lex-xl-external-overlay-v1"
EXTERNAL_RUNTIME_WEIGHT_CAP = 14_000.0
SCEL_PINYIN_OFFSET = 0x1540
SCEL_TERMS_OFFSET = 0x2628
PINYIN = re.compile(r"^[a-z]+$")
UMLAUT = str.maketrans(
    {
        "ü": "v",
        "ǖ": "v",
        "ǘ": "v",
        "ǚ": "v",
        "ǜ": "v",
        "Ü": "v",
        "Ǖ": "v",
        "Ǘ": "v",
        "Ǚ": "v",
        "Ǜ": "v",
    }
)


@dataclass(frozen=True)
class WanxiangSource:
    name: str
    quality_grade: str
    weight_base: float
    weight_log_scale: float
    weight_cap: float
    role: str


WANXIANG_SOURCES = (
    WanxiangSource("jichu", "B", 500.0, 800.0, 12_000.0, "general"),
    WanxiangSource("duoyin", "A", 800.0, 850.0, 14_000.0, "polyphonic"),
    WanxiangSource("lianxiang", "B", 300.0, 650.0, 8_000.0, "long-phrase"),
    WanxiangSource("shici", "C", 200.0, 550.0, 6_000.0, "poetry"),
    WanxiangSource("diming", "B", 300.0, 650.0, 8_000.0, "place"),
    WanxiangSource("yixue", "B", 300.0, 650.0, 8_000.0, "medical"),
    WanxiangSource("huaxue", "B", 300.0, 650.0, 8_000.0, "chemistry"),
    WanxiangSource("yaopin", "B", 300.0, 650.0, 8_000.0, "medicine"),
    WanxiangSource("wuzhong", "B", 300.0, 650.0, 8_000.0, "species"),
)
EXCLUDED_WANXIANG_SOURCES = {
    "cuoyin": "error-channel-training-only; wrong forms cannot be candidates",
    "renming": "unreviewed generated names have excessive pseudo-word risk",
    "yiren": "volatile proper-name inventory",
    "mingren": "volatile proper-name inventory",
    "taifeng": "volatile time-sensitive inventory",
    "fangyan": "dialect inventory needs a separate opt-in domain pack",
    "zi": "single-character table is already supplied by the core lexicon",
}


@dataclass(frozen=True)
class Candidate:
    term: str
    pinyin: str
    weight: float


def load_base_syllable_inventory(source: Path) -> tuple[set[str], dict[str, object]]:
    """Load the runtime grammar from the pinned base dictionary only.

    External dictionaries may add terms and readings, but they must not expand
    the syllable grammar used by typo segmentation.  Doing so turns fragments
    such as ``ng`` into exact syllables and can suppress valid correction paths.
    """

    source = source.resolve(strict=True)
    source_root = source.parent
    files = active_files(source)
    syllables: set[str] = set()
    file_rows: list[dict[str, object]] = []
    for path in files:
        explicit_rows = 0
        for _, fields in body_rows(path):
            if len(fields) < 2 or not fields[1].strip():
                continue
            if parse_number(fields[1]) is not None:
                continue
            explicit_rows += 1
            reading = strip_tones(fields[1])
            values = reading.split()
            if not values or not all(PINYIN.fullmatch(value) for value in values):
                raise ValueError(f"base dictionary has an invalid reading: {path}")
            syllables.update(values)
        file_rows.append(
            {
                "path": path.relative_to(source_root).as_posix(),
                "bytes": path.stat().st_size,
                "sha256": sha256_file(path),
                "explicit_reading_rows": explicit_rows,
            }
        )
    if not syllables:
        raise ValueError("base dictionary has no syllable inventory")
    serialized = "\n".join(sorted(syllables)).encode()
    return syllables, {
        "main": source.name,
        "files": file_rows,
        "syllables": len(syllables),
        "sha256": hashlib.sha256(serialized).hexdigest().upper(),
        "policy": "external readings must use only base-runtime syllables",
    }


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        while block := source.read(1024 * 1024):
            digest.update(block)
    return digest.hexdigest().upper()


def strip_tones(value: str) -> str:
    translated = value.translate(UMLAUT)
    decomposed = unicodedata.normalize("NFD", translated)
    return " ".join(
        "".join(char for char in syllable if not unicodedata.combining(char)).lower()
        for syllable in decomposed.split()
    )


def is_han(char: str) -> bool:
    codepoint = ord(char)
    return (
        0x3400 <= codepoint <= 0x4DBF
        or 0x4E00 <= codepoint <= 0x9FFF
        or 0x20000 <= codepoint <= 0x323AF
    )


def acceptable(term: str, pinyin: str) -> bool:
    if not 2 <= len(term) <= 16 or not all(is_han(char) for char in term):
        return False
    syllables = pinyin.split()
    return len(syllables) == len(term) and all(PINYIN.fullmatch(value) for value in syllables)


def calibrated_weight(raw: float, source: WanxiangSource) -> float:
    return min(
        EXTERNAL_RUNTIME_WEIGHT_CAP,
        source.weight_cap,
        source.weight_base + source.weight_log_scale * math.log1p(max(0.0, raw)),
    )


def rime_rows(
    path: Path,
    source: WanxiangSource,
    allowed_syllables: set[str],
    stats: collections.Counter[str] | None = None,
) -> Iterator[Candidate]:
    stats = stats if stats is not None else collections.Counter()
    in_body = False
    for line_number, raw in enumerate(
        path.read_text(encoding="utf-8").split("\n"), start=1
    ):
        raw = raw.removesuffix("\r")
        if not in_body:
            in_body = raw.strip() == "..."
            continue
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        stats["input_rows"] += 1
        fields = raw.split("\t")
        if len(fields) < 2:
            stats["rejected_malformed"] += 1
            continue
        term = fields[0].strip()
        pinyin = strip_tones(fields[1])
        raw_weight = 0.0
        if len(fields) >= 3 and fields[2].strip():
            try:
                raw_weight = float(fields[2].strip().removesuffix("%"))
            except ValueError:
                stats["rejected_invalid_weight"] += 1
                continue
        else:
            # Missing source frequency is unknown evidence, not a genuine low-frequency count.
            # Keep the entry at this source's calibrated floor instead of inventing a comparable
            # raw value such as 100.
            stats["missing_weight_rows"] += 1
        if not math.isfinite(raw_weight):
            raise ValueError(f"{path}:{line_number}: invalid Wanxiang weight")
        if raw_weight < 0.0:
            stats["rejected_invalid_weight"] += 1
            continue
        if not acceptable(term, pinyin):
            stats["rejected_shape_or_reading"] += 1
            continue
        if not set(pinyin.split()).issubset(allowed_syllables):
            stats["rejected_nonstandard_syllable"] += 1
            continue
        stats["accepted_rows"] += 1
        yield Candidate(term, pinyin, calibrated_weight(raw_weight, source))


def _u16(data: bytes, offset: int) -> int:
    if offset + 2 > len(data):
        raise ValueError("truncated Sogou SCEL u16")
    return struct.unpack_from("<H", data, offset)[0]


def _u32(data: bytes, offset: int) -> int:
    if offset + 4 > len(data):
        raise ValueError("truncated Sogou SCEL u32")
    return struct.unpack_from("<I", data, offset)[0]


def _utf16(data: bytes, offset: int, length: int) -> str:
    if length < 0 or length % 2 or offset + length > len(data):
        raise ValueError("invalid Sogou SCEL UTF-16 range")
    try:
        return data[offset : offset + length].decode("utf-16le")
    except UnicodeDecodeError as error:
        raise ValueError("invalid Sogou SCEL UTF-16 text") from error


def scel_rows(
    path: Path,
    allowed_syllables: set[str] | None = None,
    stats: collections.Counter[str] | None = None,
) -> Iterator[Candidate]:
    stats = stats if stats is not None else collections.Counter()
    data = path.read_bytes()
    if (
        len(data) < SCEL_TERMS_OFFSET
        or data[:4] != b"\x40\x15\x00\x00"
        or data[4] not in (0x44, 0x45)
    ):
        raise ValueError(f"unsupported or truncated Sogou SCEL: {path}")
    expected_words = _u32(data, 0x120)
    if not 1 <= expected_words <= 10_000_000:
        raise ValueError(f"invalid Sogou declared word count: {expected_words}")
    terms_offset = SCEL_TERMS_OFFSET if data[4] == 0x44 else 0x26C4
    offset = SCEL_PINYIN_OFFSET
    pinyin_count = _u32(data, offset)
    offset += 4
    if not 1 <= pinyin_count <= 4096:
        raise ValueError(f"invalid Sogou pinyin table count: {pinyin_count}")
    pinyin: dict[int, str] = {}
    for _ in range(pinyin_count):
        index = _u16(data, offset)
        length = _u16(data, offset + 2)
        offset += 4
        value = strip_tones(_utf16(data, offset, length))
        offset += length
        if not PINYIN.fullmatch(value) or index in pinyin:
            raise ValueError("invalid or duplicate Sogou pinyin table row")
        pinyin[index] = value
    if offset > terms_offset or any(data[offset:terms_offset]):
        raise ValueError(
            f"Sogou pinyin table has non-zero padding: {path}"
        )
    offset = terms_offset

    observed_words = 0
    while observed_words < expected_words:
        same_count = _u16(data, offset)
        pinyin_bytes = _u16(data, offset + 2)
        offset += 4
        if same_count == 0 or pinyin_bytes == 0 or pinyin_bytes % 2:
            raise ValueError(
                f"invalid Sogou homophone group at {offset - 4:#x}: {path}"
            )
        if offset + pinyin_bytes > len(data):
            raise ValueError("truncated Sogou pinyin index sequence")
        ids = struct.unpack_from(
            "<" + "H" * (pinyin_bytes // 2), data, offset
        )
        offset += pinyin_bytes
        try:
            reading = " ".join(pinyin[index] for index in ids)
        except KeyError as error:
            raise ValueError("unknown Sogou pinyin table index") from error
        for _ in range(same_count):
            if observed_words >= expected_words:
                raise ValueError("Sogou group exceeds its declared word count")
            word_bytes = _u16(data, offset)
            offset += 2
            term = _utf16(data, offset, word_bytes)
            offset += word_bytes
            extension_bytes = _u16(data, offset)
            offset += 2
            if offset + extension_bytes > len(data):
                raise ValueError("truncated Sogou word extension")
            extension = data[offset : offset + extension_bytes]
            offset += extension_bytes
            raw_score = _u16(extension, 0) if len(extension) >= 2 else 0
            observed_words += 1
            stats["input_rows"] += 1
            if not acceptable(term, reading):
                stats["rejected_shape_or_reading"] += 1
                continue
            if allowed_syllables is not None and not set(reading.split()).issubset(
                allowed_syllables
            ):
                stats["rejected_nonstandard_syllable"] += 1
                continue
            # Keep official cell dictionaries below high-confidence core terms.
            weight = min(
                EXTERNAL_RUNTIME_WEIGHT_CAP,
                9_000.0,
                400.0 + 650.0 * math.log1p(raw_score),
            )
            stats["accepted_rows"] += 1
            yield Candidate(term, reading, weight)
    # Some SCEL variants append non-dictionary metadata.  The authoritative
    # word count at 0x120 bounds parsing before that opaque tail.
    if observed_words != expected_words:
        raise ValueError("Sogou SCEL word count mismatch")


def load_sogou_lock(path: Path) -> list[dict[str, str]]:
    with path.open(encoding="utf-8-sig", newline="") as source:
        rows = list(csv.DictReader(source, delimiter="\t"))
    required = {
        "source_id",
        "name",
        "updated_at",
        "sha256",
        "local_file",
    }
    if not rows or not required.issubset(rows[0]):
        raise ValueError("invalid Sogou source lock")
    return rows


def _insert_batch(
    connection: sqlite3.Connection,
    rows: list[Candidate],
) -> None:
    connection.executemany(
        """
        INSERT INTO candidates(term, pinyin, weight)
        VALUES (?, ?, ?)
        ON CONFLICT(term, pinyin) DO UPDATE SET
            weight = MAX(weight, excluded.weight)
        """,
        ((row.term, row.pinyin, row.weight) for row in rows),
    )


def build_external_overlay(
    base_rime_source: Path,
    wanxiang_root: Path,
    sogou_root: Path,
    sogou_lock: Path,
    output: Path,
) -> dict[str, object]:
    allowed_syllables, syllable_inventory = load_base_syllable_inventory(
        base_rime_source
    )
    wanxiang_root = wanxiang_root.resolve(strict=True)
    sogou_root = sogou_root.resolve(strict=True)
    sogou_lock = sogou_lock.resolve(strict=True)
    output = output.resolve()
    if output.exists():
        raise FileExistsError(f"external overlay output already exists: {output}")
    staging = output.with_name(f"{output.name}.tmp-{os.getpid()}-{uuid.uuid4().hex}")
    staging.mkdir(parents=True)
    database = staging / "dedupe.sqlite"
    connection = sqlite3.connect(database)
    connection.execute("PRAGMA journal_mode=OFF")
    connection.execute("PRAGMA synchronous=OFF")
    connection.execute("PRAGMA temp_store=MEMORY")
    connection.execute(
        """
        CREATE TABLE candidates(
            term TEXT NOT NULL,
            pinyin TEXT NOT NULL,
            weight REAL NOT NULL,
            PRIMARY KEY(term, pinyin)
        ) WITHOUT ROWID
        """
    )
    source_rows: list[dict[str, object]] = []
    accepted_total = 0
    try:
        for source in WANXIANG_SOURCES:
            path = wanxiang_root / "dicts" / f"{source.name}.dict.yaml"
            path = path.resolve(strict=True)
            accepted = 0
            parse_stats: collections.Counter[str] = collections.Counter()
            batch: list[Candidate] = []
            for row in rime_rows(path, source, allowed_syllables, parse_stats):
                batch.append(row)
                accepted += 1
                if len(batch) >= 10_000:
                    _insert_batch(connection, batch)
                    batch.clear()
            _insert_batch(connection, batch)
            connection.commit()
            accepted_total += accepted
            source_rows.append(
                {
                    "family": "rime-wanxiang",
                    "source_id": source.name,
                    "role": source.role,
                    "quality_grade": source.quality_grade,
                    "path": path.relative_to(wanxiang_root).as_posix(),
                    "bytes": path.stat().st_size,
                    "sha256": sha256_file(path),
                    "accepted_rows": accepted,
                    "parse": dict(sorted(parse_stats.items())),
                }
            )

        sogou_sources = load_sogou_lock(sogou_lock)
        for source in sogou_sources:
            path = (sogou_root / source["local_file"]).resolve(strict=True)
            actual_hash = sha256_file(path)
            if actual_hash.lower() != source["sha256"].lower():
                raise ValueError(f"Sogou source hash mismatch: {path}")
            accepted = 0
            batch = []
            parse_stats = collections.Counter()
            for row in scel_rows(path, allowed_syllables, parse_stats):
                batch.append(row)
                accepted += 1
                if len(batch) >= 10_000:
                    _insert_batch(connection, batch)
                    batch.clear()
            _insert_batch(connection, batch)
            connection.commit()
            accepted_total += accepted
            source_rows.append(
                {
                    "family": "sogou-official-cell",
                    "source_id": source["source_id"],
                    "role": "domain-or-current-terms",
                    "quality_grade": "B",
                    "updated_at": source["updated_at"],
                    "bytes": path.stat().st_size,
                    "sha256": actual_hash,
                    "accepted_rows": accepted,
                    "parse": dict(sorted(parse_stats.items())),
                }
            )

        unique_rows = int(
            connection.execute("SELECT COUNT(*) FROM candidates").fetchone()[0]
        )
        overlay = staging / "external.tsv"
        digest = hashlib.sha256()
        bytes_written = 0
        with overlay.open("wb") as sink:
            for line in (
                b"term\tpinyin\tweight\n",
                b"# schema=cnime-lex-xl-external-overlay-v1; layer=external; "
                b"runtime_role=recall-only; normalization=source-log1p; "
                b"missing-weight=source-floor; weight-cap=14000; globally-deduped=true\n",
            ):
                sink.write(line)
                digest.update(line)
                bytes_written += len(line)
            for term, pinyin, weight in connection.execute(
                "SELECT term, pinyin, weight FROM candidates "
                "ORDER BY pinyin, weight DESC, term"
            ):
                line = f"{term}\t{pinyin}\t{format(weight, '.9g')}\n".encode()
                sink.write(line)
                digest.update(line)
                bytes_written += len(line)
        connection.close()
        database.unlink()
        manifest: dict[str, object] = {
            "schema": SCHEMA,
            "policy": {
                "candidate_filter": "2-to-16 pure-Han chars and one valid pinyin syllable per char",
                "syllable_admission": "base-runtime-inventory-only; external sources cannot expand typo segmentation grammar",
                "dedupe": "global term-pinyin maximum calibrated weight",
                "normalization": "source-specific log1p calibration before cross-source comparison",
                "missing_weight": "unknown; use the source-specific calibrated floor",
                "runtime_role": "recall-only",
                "global_weight_cap": EXTERNAL_RUNTIME_WEIGHT_CAP,
                "core_override": "external weights are capped and cannot override trusted core entries",
                "excluded_wanxiang_sources": EXCLUDED_WANXIANG_SOURCES,
                "raw_source_excerpt_embedded": False,
            },
            "base_syllable_inventory": syllable_inventory,
            "source_lock": {
                "path": str(sogou_lock),
                "bytes": sogou_lock.stat().st_size,
                "sha256": sha256_file(sogou_lock),
            },
            "sources": source_rows,
            "totals": {
                "accepted_before_global_dedupe": accepted_total,
                "unique_rows": unique_rows,
                "duplicate_rows": accepted_total - unique_rows,
            },
            "output": {
                "path": overlay.name,
                "bytes": bytes_written,
                "sha256": digest.hexdigest().upper(),
            },
        }
        (staging / "external-manifest.json").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        output.parent.mkdir(parents=True, exist_ok=True)
        os.replace(staging, output)
        return manifest
    except BaseException:
        connection.close()
        shutil.rmtree(staging, ignore_errors=True)
        raise
