"""Compact mmap-friendly phrase index shared by the R4 exporter and parity gate."""

from __future__ import annotations

import hashlib
import json
import math
import mmap
import shutil
import struct
import tempfile
from collections.abc import Iterator, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path

MAGIC = b"CNIMEPI1"
VERSION = 1
HASH_ID_FNV1A64 = 1
MAX_TERM_COUNT = 1 << 24
MAX_COMPACT_BYTES = 160 * 1024 * 1024
TERM_BLOCK_SIZE = 32
MAX_SCORE_Q = 63

HEADER = struct.Struct("<8sIIQQIIQQQQQQQII32s24s")
SECTION = struct.Struct("<IBBHIIII")
BUCKET = struct.Struct("<QI")
CANDIDATE = struct.Struct("<I")
assert HEADER.size == 160
assert SECTION.size == 24
assert BUCKET.size == 12
assert CANDIDATE.size == 4


@dataclass(frozen=True)
class SectionSpec:
    section_id: int
    name: str
    key_arity: int
    fixed_span: int
    buckets: Mapping[object, Sequence[tuple[str, int, int]]] | None
    kind_tag: int = 0
    filter_span: int | None = None
    candidate_limit: int | None = None
    singleton: Sequence[tuple[str, int, int]] | None = None

    def iter_buckets(
        self,
    ) -> Iterator[tuple[tuple[str, ...], Sequence[tuple[str, int, int]]]]:
        if self.singleton is not None:
            yield (), self._select(self.singleton)
            return
        assert self.buckets is not None
        for raw_key, values in self.buckets.items():
            key = (
                tuple(str(value) for value in raw_key)
                if isinstance(raw_key, tuple)
                else (str(raw_key),)
            )
            selected = self._select(values)
            if selected:
                yield key, selected

    def _select(
        self,
        values: Sequence[tuple[str, int, int]],
    ) -> Sequence[tuple[str, int, int]]:
        if self.filter_span is None:
            return values
        selected = [
            value for value in values if int(value[2]) == self.filter_span
        ]
        return (
            selected[: self.candidate_limit]
            if self.candidate_limit is not None
            else selected
        )


@dataclass(frozen=True)
class CompactCandidate:
    term: str
    score_q: int
    span: int
    rank: int


def _lookup(mapping: Mapping[object, object], key: int) -> object:
    if key in mapping:
        return mapping[key]
    return mapping.get(str(key), {})


def section_specs(
    index: Mapping[str, object],
    *,
    direct_limit: int = 128,
    context_limit: int = 8,
    association_direct_limit: int = 16,
    association_context_limit: int = 4,
    domain_direct_limit: int = 16,
    domain_context_limit: int = 4,
) -> list[SectionSpec]:
    word = index["word"]
    char = index["char"]
    chain = index.get("chain", {})
    bridge = index.get("bridge", {})
    multi_context = index.get("multi_context", {})
    assert isinstance(word, Mapping)
    assert isinstance(char, Mapping)
    assert isinstance(chain, Mapping)
    assert isinstance(bridge, Mapping)
    assert isinstance(multi_context, Mapping)
    result = [
        SectionSpec(order, f"word{order}", order, 0, _lookup(word, order))
        for order in range(1, 5)
    ]
    result.extend(
        SectionSpec(
            section_id,
            f"char{width}",
            1,
            0,
            _lookup(char, width),
        )
        for section_id, width in ((5, 4), (6, 8), (7, 16))
    )
    result.extend(
        (
            SectionSpec(8, "domain", 1, 0, index["domain"]),
            SectionSpec(
                9,
                "global",
                0,
                0,
                None,
                singleton=index["global"],
            ),
            SectionSpec(10, "chain2", 1, 2, _lookup(chain, 2)),
            SectionSpec(11, "chain3", 1, 3, _lookup(chain, 3)),
            SectionSpec(12, "bridge2", 2, 2, _lookup(bridge, 2)),
            SectionSpec(13, "bridge3", 2, 3, _lookup(bridge, 3)),
        )
    )
    direct = index.get("multi_direct", {})
    result.extend(
        SectionSpec(
            12 + span,
            f"direct_multi{span}",
            1,
            span,
            direct,
            filter_span=span,
            candidate_limit=direct_limit,
        )
        for span in (2, 3)
    )
    for order in sorted(int(value) for value in multi_context):
        buckets = _lookup(multi_context, order)
        for span in (2, 3):
            result.append(
                SectionSpec(
                    16 + (order - 2) * 2 + (span - 2),
                    f"context{order}_multi{span}",
                    order,
                    span,
                    buckets,
                    filter_span=span,
                    candidate_limit=context_limit,
                )
            )
    longtail_direct = index.get("longtail_direct", {})
    association_direct = index.get("association_direct", {})
    if longtail_direct and association_direct:
        raise ValueError("compact index cannot mix tail and association extras")
    if association_direct:
        result.extend(
            SectionSpec(
                20 + span,
                f"direct_multi{span}_assoc",
                1,
                span,
                association_direct,
                kind_tag=1,
                filter_span=span,
                candidate_limit=association_direct_limit,
            )
            for span in (2, 3)
        )
    elif longtail_direct:
        result.extend(
            SectionSpec(
                20 + span,
                f"direct_multi{span}_tail",
                1,
                span,
                longtail_direct,
                filter_span=span,
            )
            for span in (2, 3)
        )
    longtail_context = index.get("longtail_context", {})
    association_context = index.get("association_context", {})
    if longtail_context and association_context:
        raise ValueError("compact index cannot mix tail and association contexts")
    if isinstance(association_context, Mapping) and association_context:
        for order in sorted(int(value) for value in association_context):
            buckets = _lookup(association_context, order)
            for span in (2, 3):
                result.append(
                    SectionSpec(
                        24 + (order - 2) * 2 + (span - 2),
                        f"context{order}_multi{span}_assoc",
                        order,
                        span,
                        buckets,
                        kind_tag=1,
                        filter_span=span,
                        candidate_limit=association_context_limit,
                    )
                )
    elif isinstance(longtail_context, Mapping):
        for order in sorted(int(value) for value in longtail_context):
            buckets = _lookup(longtail_context, order)
            for span in (2, 3):
                result.append(
                    SectionSpec(
                        24 + (order - 2) * 2 + (span - 2),
                        f"context{order}_multi{span}_tail",
                        order,
                        span,
                        buckets,
                        filter_span=span,
                    )
                )
    domain_direct = index.get("domain_direct", {})
    if isinstance(domain_direct, Mapping) and domain_direct:
        result.extend(
            SectionSpec(
                28 + span,
                f"domain_direct_multi{span}_assoc",
                2,
                span,
                domain_direct,
                kind_tag=1,
                filter_span=span,
                candidate_limit=domain_direct_limit,
            )
            for span in (2, 3)
        )
    domain_context2 = index.get("domain_context2", {})
    if isinstance(domain_context2, Mapping) and domain_context2:
        result.extend(
            SectionSpec(
                30 + span,
                f"domain_context2_multi{span}_assoc",
                3,
                span,
                domain_context2,
                kind_tag=1,
                filter_span=span,
                candidate_limit=domain_context_limit,
            )
            for span in (2, 3)
        )
    ids = [value.section_id for value in result]
    if len(ids) != len(set(ids)):
        raise ValueError("compact phrase section identifiers overlap")
    return sorted(result, key=lambda value: value.section_id)


def key_hash(section_id: int, key: Sequence[str]) -> int:
    result = 0xCBF29CE484222325
    for byte in int(section_id).to_bytes(4, "little"):
        result ^= byte
        result = (result * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    for value in key:
        encoded = value.encode("utf-8")
        for byte in len(encoded).to_bytes(4, "little"):
            result ^= byte
            result = (result * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
        for byte in encoded:
            result ^= byte
            result = (result * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return result


def quantized_scores(
    values: Sequence[tuple[str, int, int]],
) -> list[int]:
    maximum = max((int(value[1]) for value in values), default=0)
    denominator = math.log1p(maximum)
    if denominator <= 0.0:
        return [0] * len(values)
    return [
        max(
            0,
            min(
                MAX_SCORE_Q,
                round(
                    math.log1p(int(value[1]))
                    / denominator
                    * MAX_SCORE_Q
                ),
            ),
        )
        for value in values
    ]


def pack_candidate(term_id: int, span: int, score_q: int) -> int:
    if not 0 <= term_id < MAX_TERM_COUNT:
        raise ValueError("compact phrase term identifier exceeds 24 bits")
    if span not in {1, 2, 3}:
        raise ValueError("compact phrase span must be 1..=3")
    if not 0 <= score_q <= MAX_SCORE_Q:
        raise ValueError("compact phrase score exceeds 7 bits")
    return term_id | ((span - 1) << 24) | (score_q << 26)


def unpack_candidate(value: int) -> tuple[int, int, int]:
    return value & ((1 << 24) - 1), ((value >> 24) & 0x3) + 1, value >> 26


def _sha256(path: Path) -> bytes:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.digest()


def _align(value: int, alignment: int) -> int:
    return (value + alignment - 1) // alignment * alignment


def _write_small_length(sink: object, value: int) -> None:
    if value < 255:
        sink.write(bytes((value,)))
    elif value <= 0xFFFF:
        sink.write(b"\xff")
        sink.write(struct.pack("<H", value))
    else:
        raise ValueError("front-coded phrase component exceeds u16")


def _read_small_length(source: mmap.mmap, offset: int) -> tuple[int, int]:
    value = source[offset]
    if value < 255:
        return value, offset + 1
    return struct.unpack_from("<H", source, offset + 1)[0], offset + 3


def _common_prefix(left: bytes, right: bytes) -> int:
    limit = min(len(left), len(right))
    index = 0
    while index < limit and left[index] == right[index]:
        index += 1
    return index


def export_compact_phrase_index(
    index: Mapping[str, object],
    *,
    source_index_path: Path,
    output_path: Path,
    fixture_path: Path,
    manifest_path: Path,
    direct_limit: int = 128,
    context_limit: int = 8,
    association_direct_limit: int = 16,
    association_context_limit: int = 4,
    domain_direct_limit: int = 16,
    domain_context_limit: int = 4,
    fixture_queries: int = 1024,
    maximum_bytes: int = MAX_COMPACT_BYTES,
    milestone: str = "M0.8/Q1.5-R4-03",
) -> dict[str, object]:
    if maximum_bytes <= 0:
        raise ValueError("compact phrase index maximum bytes must be positive")
    if not milestone.strip():
        raise ValueError("compact phrase index milestone must not be empty")
    specs = section_specs(
        index,
        direct_limit=direct_limit,
        context_limit=context_limit,
        association_direct_limit=association_direct_limit,
        association_context_limit=association_context_limit,
        domain_direct_limit=domain_direct_limit,
        domain_context_limit=domain_context_limit,
    )
    terms: set[str] = set()
    first_pass = []
    for spec in specs:
        bucket_count = 0
        candidate_count = 0
        hashes: set[int] = set()
        for key, values in spec.iter_buckets():
            fingerprint = key_hash(spec.section_id, key)
            if fingerprint in hashes:
                raise ValueError(
                    f"hash collision in compact section {spec.name}"
                )
            hashes.add(fingerprint)
            bucket_count += 1
            candidate_count += len(values)
            terms.update(str(value[0]) for value in values)
        first_pass.append((spec, bucket_count, candidate_count))
    ordered_terms = sorted(terms)
    if len(ordered_terms) >= MAX_TERM_COUNT:
        raise ValueError(
            "compact phrase vocabulary "
            f"{len(ordered_terms)} exceeds 24-bit identifier"
        )
    term_ids = {term: index for index, term in enumerate(ordered_terms)}
    total_buckets = sum(value[1] for value in first_pass)
    total_candidates = sum(value[2] for value in first_pass)
    section_offset = HEADER.size
    if total_candidates >= 1 << 32:
        raise ValueError("compact phrase candidate inventory exceeds u32")

    section_rows = []
    fixtures = []
    global_bucket = 0
    global_candidate = 0
    with tempfile.TemporaryDirectory(prefix="cnime-r4-") as temporary:
        temporary_path = Path(temporary)
        bucket_temp = temporary_path / "buckets.bin"
        candidate_temp = temporary_path / "candidates.bin"
        term_temp = temporary_path / "terms.bin"
        term_block_offsets = []
        with term_temp.open("wb") as term_sink:
            previous = b""
            for term_index, term in enumerate(ordered_terms):
                if term_index % TERM_BLOCK_SIZE == 0:
                    term_block_offsets.append(term_sink.tell())
                    previous = b""
                encoded = term.encode("utf-8")
                prefix = _common_prefix(previous, encoded)
                suffix = encoded[prefix:]
                _write_small_length(term_sink, prefix)
                _write_small_length(term_sink, len(suffix))
                term_sink.write(suffix)
                previous = encoded
            term_block_offsets.append(term_sink.tell())
        term_blob_bytes = term_block_offsets[-1]
        if term_blob_bytes >= 1 << 32:
            raise ValueError("compact phrase string pool exceeds 32 bits")
        term_offsets_offset = section_offset + len(specs) * SECTION.size
        term_blob_offset = (
            term_offsets_offset + len(term_block_offsets) * 4
        )
        bucket_offset = _align(term_blob_offset + term_blob_bytes, 8)
        candidate_offset = _align(
            bucket_offset + total_buckets * BUCKET.size,
            4,
        )
        file_size = candidate_offset + total_candidates * CANDIDATE.size
        with bucket_temp.open("wb") as bucket_sink, candidate_temp.open(
            "wb"
        ) as candidate_sink:
            for spec, expected_buckets, expected_candidates in first_pass:
                refs = [
                    (key_hash(spec.section_id, key), key, values)
                    for key, values in spec.iter_buckets()
                ]
                refs.sort(key=lambda value: (value[0], value[1]))
                if len(refs) != expected_buckets:
                    raise ValueError("compact phrase bucket count drifted")
                section_bucket_start = global_bucket
                section_candidate_start = global_candidate
                fixture_slots = min(
                    len(refs),
                    max(1, math.ceil(fixture_queries / max(1, len(specs)))),
                )
                fixture_indices = {
                    index * len(refs) // fixture_slots
                    for index in range(fixture_slots)
                } if refs else set()
                previous_hash = None
                for bucket_index, (fingerprint, key, values) in enumerate(refs):
                    if fingerprint == previous_hash:
                        raise ValueError(
                            f"hash collision in compact section {spec.name}"
                        )
                    previous_hash = fingerprint
                    bucket_sink.write(
                        BUCKET.pack(fingerprint, global_candidate)
                    )
                    scores = quantized_scores(values)
                    expected = []
                    for rank, ((term, _, span), score_q) in enumerate(
                        zip(values, scores, strict=True),
                        1,
                    ):
                        packed = pack_candidate(
                            term_ids[str(term)],
                            int(span),
                            score_q,
                        )
                        candidate_sink.write(CANDIDATE.pack(packed))
                        if rank <= 8:
                            expected.append(
                                {
                                    "term": str(term),
                                    "score_q": score_q,
                                    "span": int(span),
                                }
                            )
                        global_candidate += 1
                    if bucket_index in fixture_indices:
                        fixtures.append(
                            {
                                "section_id": spec.section_id,
                                "section": spec.name,
                                "key": list(key),
                                "candidate_count": len(values),
                                "expected_prefix": expected,
                            }
                        )
                    global_bucket += 1
                if global_candidate - section_candidate_start != expected_candidates:
                    raise ValueError("compact phrase candidate count drifted")
                section_rows.append(
                    (
                        spec,
                        section_bucket_start,
                        expected_buckets,
                        section_candidate_start,
                        expected_candidates,
                    )
                )

        source_sha = _sha256(source_index_path)
        output_path.parent.mkdir(parents=True, exist_ok=True)
        with output_path.open("wb") as sink:
            sink.write(
                HEADER.pack(
                    MAGIC,
                    VERSION,
                    HEADER.size,
                    file_size,
                    section_offset,
                    len(specs),
                    len(ordered_terms),
                    term_offsets_offset,
                    term_blob_offset,
                    term_blob_bytes,
                    bucket_offset,
                    total_buckets,
                    candidate_offset,
                    total_candidates,
                    CANDIDATE.size,
                    HASH_ID_FNV1A64,
                    source_sha,
                    struct.pack("<I", TERM_BLOCK_SIZE) + b"\0" * 20,
                )
            )
            for spec, bucket_start, bucket_count, candidate_start, candidate_count in section_rows:
                sink.write(
                    SECTION.pack(
                        spec.section_id,
                        spec.key_arity,
                        spec.fixed_span,
                        spec.kind_tag,
                        bucket_start,
                        bucket_count,
                        candidate_start,
                        candidate_count,
                    )
                )
            for offset in term_block_offsets:
                sink.write(struct.pack("<I", offset))
            with term_temp.open("rb") as source:
                shutil.copyfileobj(source, sink)
            sink.write(b"\0" * (bucket_offset - sink.tell()))
            with bucket_temp.open("rb") as source:
                shutil.copyfileobj(source, sink)
            sink.write(b"\0" * (candidate_offset - sink.tell()))
            with candidate_temp.open("rb") as source:
                shutil.copyfileobj(source, sink)
        if output_path.stat().st_size != file_size:
            raise ValueError("compact phrase file size does not match header")

    fixtures = sorted(
        fixtures,
        key=lambda value: (
            int(value["section_id"]),
            tuple(value["key"]),
        ),
    )[:fixture_queries]
    fixture_path.parent.mkdir(parents=True, exist_ok=True)
    with fixture_path.open("w", encoding="utf-8", newline="\n") as sink:
        for value in fixtures:
            sink.write(json.dumps(value, ensure_ascii=False) + "\n")
    compact_sha = _sha256(output_path).hex()
    report = {
        "schema": "cnime-compact-phrase-index-v1-manifest",
        "milestone": milestone,
        "source_index": str(source_index_path.resolve()),
        "source_index_sha256": source_sha.hex(),
        "output": str(output_path.resolve()),
        "output_sha256": compact_sha,
        "bytes": file_size,
        "maximum_bytes": maximum_bytes,
        "size_gate_passed": file_size <= maximum_bytes,
        "mmap_layout": True,
        "candidate_record_bytes": CANDIDATE.size,
        "hash": "fnv1a64-section-length-prefixed-utf8",
        "hash_collision_count": 0,
        "term_count": len(ordered_terms),
        "term_blob_bytes": term_blob_bytes,
        "term_block_size": TERM_BLOCK_SIZE,
        "section_count": len(specs),
        "bucket_count": total_buckets,
        "candidate_count": total_candidates,
        "direct_limit": direct_limit,
        "context_limit": context_limit,
        "association_direct_limit": association_direct_limit,
        "association_context_limit": association_context_limit,
        "domain_direct_limit": domain_direct_limit,
        "domain_context_limit": domain_context_limit,
        "fixture_queries": len(fixtures),
        "test_read": False,
    }
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    manifest_path.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return report


class CompactPhraseIndex:
    def __init__(self, path: Path) -> None:
        self._file = path.open("rb")
        self._mmap = mmap.mmap(
            self._file.fileno(),
            0,
            access=mmap.ACCESS_READ,
        )
        values = HEADER.unpack_from(self._mmap, 0)
        if values[0] != MAGIC or values[1] != VERSION:
            self.close()
            raise ValueError("unsupported compact phrase index")
        if values[2] != HEADER.size or values[3] != len(self._mmap):
            self.close()
            raise ValueError("invalid compact phrase header size")
        self.section_offset = values[4]
        self.section_count = values[5]
        self.term_count = values[6]
        self.term_offsets_offset = values[7]
        self.term_blob_offset = values[8]
        self.term_blob_bytes = values[9]
        self.bucket_offset = values[10]
        self.bucket_count = values[11]
        self.candidate_offset = values[12]
        self.candidate_count = values[13]
        self.term_block_size = struct.unpack_from("<I", values[17], 0)[0]
        if self.term_block_size != TERM_BLOCK_SIZE:
            self.close()
            raise ValueError("unsupported compact phrase term block size")
        self._sections = {}
        for index in range(self.section_count):
            row = SECTION.unpack_from(
                self._mmap,
                self.section_offset + index * SECTION.size,
            )
            self._sections[row[0]] = row

    def section_tag(self, section_id: int) -> int:
        row = self._sections.get(section_id)
        if row is None:
            raise KeyError(f"unknown compact phrase section {section_id}")
        return int(row[3])

    def close(self) -> None:
        if getattr(self, "_mmap", None) is not None:
            self._mmap.close()
            self._mmap = None
        if getattr(self, "_file", None) is not None:
            self._file.close()
            self._file = None

    def __enter__(self) -> "CompactPhraseIndex":
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def term(self, term_id: int) -> str:
        if not 0 <= term_id < self.term_count:
            raise ValueError("compact phrase term identifier is invalid")
        block = term_id // self.term_block_size
        within = term_id % self.term_block_size
        start = struct.unpack_from(
            "<I",
            self._mmap,
            self.term_offsets_offset + block * 4,
        )[0]
        end = struct.unpack_from(
            "<I",
            self._mmap,
            self.term_offsets_offset + (block + 1) * 4,
        )[0]
        if end < start or end > self.term_blob_bytes:
            raise ValueError("compact phrase term offset is invalid")
        cursor = self.term_blob_offset + start
        block_end = self.term_blob_offset + end
        previous = b""
        for index in range(within + 1):
            prefix, cursor = _read_small_length(self._mmap, cursor)
            suffix_length, cursor = _read_small_length(self._mmap, cursor)
            if prefix > len(previous) or cursor + suffix_length > block_end:
                raise ValueError("compact phrase front-coded term is invalid")
            previous = previous[:prefix] + self._mmap[
                cursor : cursor + suffix_length
            ]
            cursor += suffix_length
            if index == within:
                return previous.decode("utf-8")
        raise AssertionError("compact phrase term decoding did not return")

    def query(
        self,
        section_id: int,
        key: Sequence[str],
    ) -> list[CompactCandidate]:
        section = self._sections.get(section_id)
        if section is None:
            raise KeyError(f"unknown compact phrase section {section_id}")
        if len(key) != section[1]:
            raise ValueError("compact phrase query key arity mismatch")
        wanted = key_hash(section_id, key)
        first = section[4]
        count = section[5]
        low = first
        high = first + count
        while low < high:
            middle = (low + high) // 2
            observed = BUCKET.unpack_from(
                self._mmap,
                self.bucket_offset + middle * BUCKET.size,
            )[0]
            if observed < wanted:
                low = middle + 1
            else:
                high = middle
        if low >= first + count:
            return []
        observed, candidate_start = BUCKET.unpack_from(
            self._mmap,
            self.bucket_offset + low * BUCKET.size,
        )
        if observed != wanted:
            return []
        candidate_end = (
            BUCKET.unpack_from(
                self._mmap,
                self.bucket_offset + (low + 1) * BUCKET.size,
            )[1]
            if low + 1 < first + count
            else section[6] + section[7]
        )
        result = []
        for rank, candidate_index in enumerate(
            range(candidate_start, candidate_end),
            1,
        ):
            packed = CANDIDATE.unpack_from(
                self._mmap,
                self.candidate_offset + candidate_index * CANDIDATE.size,
            )[0]
            term_id, span, score_q = unpack_candidate(packed)
            result.append(
                CompactCandidate(
                    term=self.term(term_id),
                    score_q=score_q,
                    span=span,
                    rank=rank,
                )
            )
        return result

    @property
    def sections(self) -> frozenset[int]:
        return frozenset(self._sections)
