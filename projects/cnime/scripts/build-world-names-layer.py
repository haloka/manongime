#!/usr/bin/env python3
"""Build the CC0 Wikidata residual proper-name supplement layer (CNIMEWN1).

Pure CC0 + first-party inputs only:
- Wikidata simplified Chinese labels (`wikidata-names.tsv.xz`, CC0-1.0)
- Wikimedia Chinese pageviews (`names.tsv.xz`, CC0-1.0 pageview counts)
- Existing first-party `system.lexicon` (`CNIMELX4`) to filter already-listed terms and
  derive multi-character/single-character pinyin readings without external pinyin libraries.
- Repository benchmark forbidden-candidate denylist (`benchmarks/*.jsonl`, tier gate script).
- Wikidata item domains (`domains.tsv`, the docs/147 survey of CC0 Wikidata classes), so a
  person's polyphonic surname gets its surname reading (曾 zeng, 朴 piao, 单 shan, ...).
"""
from __future__ import annotations

import argparse
from collections import defaultdict
import hashlib
import json
import lzma
from pathlib import Path
import re
import struct
import zlib

MAGIC_LX4 = b"CNIMELX4"
HEADER_LX4 = 80

MAGIC_WN1 = b"CNIMEWN1"
VERSION_WN1 = 1
HEADER_WN1 = 32


def is_cjk_unified(text: str) -> bool:
    return 2 <= len(text) <= 8 and all("\u4e00" <= ch <= "\u9fff" for ch in text)


def load_denylist(benchmarks_dir: Path, tiers_ps1: Path) -> set[str]:
    denied: set[str] = set()
    if benchmarks_dir.is_dir():
        for path in sorted(benchmarks_dir.glob("*.jsonl")):
            for line in path.read_text(encoding="utf-8-sig").splitlines():
                line = line.strip()
                if not line:
                    continue
                row = json.loads(line)
                for key in ("forbidden_complete", "forbidden"):
                    vals = row.get(key)
                    if isinstance(vals, list):
                        for v in vals:
                            if isinstance(v, str) and v:
                                denied.add(v)
    if tiers_ps1.is_file():
        text = tiers_ps1.read_text(encoding="utf-8-sig")
        for match in re.finditer(r"forbidden\s*=\s*@\(([^)]*)\)", text, re.DOTALL):
            for quoted in re.findall(r"'([^']+)'", match.group(1)):
                denied.add(quoted)
    return denied


def load_system_lexicon(path: Path):
    data = path.read_bytes()
    if data[:8] != MAGIC_LX4 or struct.unpack_from("<I", data, 8)[0] != 4:
        raise ValueError(f"not a format-4 system lexicon: {path}")
    if struct.unpack_from("<Q", data, 16)[0] != len(data):
        raise ValueError(f"size mismatch in {path}")
    if (zlib.crc32(data[HEADER_LX4:]) & 0xFFFFFFFF) != struct.unpack_from("<I", data, 24)[0]:
        raise ValueError(f"CRC32 mismatch in {path}")

    entry_count, key_count, _syl_count, _max_syl = struct.unpack_from("<IIII", data, 28)
    _syl_off, key_off, entry_off, blob_off = struct.unpack_from("<QQQQ", data, 48)
    blob = data[blob_off:]

    firsts = [
        struct.unpack_from("<I", data, key_off + idx * 12 + 8)[0]
        for idx in range(key_count)
    ]
    firsts.append(entry_count)

    existing_terms: set[str] = set()
    multi_best: dict[str, tuple[str, float]] = {}
    single_best: dict[str, tuple[str, float]] = {}

    for k_idx in range(key_count):
        rel, length, _syls = struct.unpack_from("<IHH", data, key_off + k_idx * 12)
        key = blob[rel : rel + length].decode("ascii")
        syls = key.split(" ")
        n_syls = len(syls)
        valid_reading = all(s.isalpha() and s.isascii() for s in syls)

        start, end = firsts[k_idx], firsts[k_idx + 1]
        for e_idx in range(start, end):
            t_rel, t_len, flags, w_bits = struct.unpack_from(
                "<IHHI", data, entry_off + e_idx * 12
            )
            term = blob[t_rel : t_rel + t_len].decode("utf-8")
            weight = struct.unpack("<f", struct.pack("<I", w_bits))[0]
            trusted = bool(flags & 1)
            if len(term) >= 2:
                existing_terms.add(term)
            if not valid_reading or len(term) != n_syls:
                continue
            if n_syls == 1:
                if weight >= 50.0:
                    prev = single_best.get(term)
                    if prev is None or weight > prev[1]:
                        single_best[term] = (key, weight)
            elif 2 <= n_syls <= 4 and trusted and weight >= 200.0:
                prev = multi_best.get(term)
                if prev is None or weight > prev[1]:
                    multi_best[term] = (key, weight)

    return existing_terms, multi_best, single_best


def load_wikidata_names(path: Path) -> set[str]:
    names: set[str] = set()
    with lzma.open(path, "rt", encoding="utf-8") as stream:
        for line in stream:
            parts = line.rstrip("\n").split("\t")
            if not parts:
                continue
            name = parts[0]
            if is_cjk_unified(name):
                names.add(name)
    return names


# Surnames whose name reading differs from the character's everyday reading. A person's name is
# read with these first (曾博恩 is zeng, not ceng; 朴智贤 is piao); surnames read both ways get one
# entry per reading. Works and places keep the everyday reading (查德 cha, 单恋原声带 dan).
SURNAME_READINGS: dict[str, tuple[str, ...]] = {
    "曾": ("zeng",),
    "朴": ("piao",),
    "单": ("shan",),
    "仇": ("qiu",),
    "解": ("xie",),
    "区": ("ou",),
    "查": ("zha",),
    "缪": ("miao",),
    "薄": ("bo",),
    "秘": ("bi",),
    "种": ("chong",),
    "繁": ("po",),
    "员": ("yun",),
    "能": ("nai",),
    "祭": ("zhai",),
    "召": ("shao",),
    "冼": ("xian",),
    "洗": ("xian",),
    "莘": ("shen",),
    "尉": ("wei",),
    "都": ("du",),
    "句": ("gou",),
    "蕃": ("pi",),
    "盖": ("ge", "gai"),
    "乐": ("yue", "le"),
    "覃": ("qin", "tan"),
    "翟": ("zhai", "di"),
    "宓": ("fu", "mi"),
}
COMPOUND_SURNAME_READINGS: dict[str, tuple[str, ...]] = {
    "尉迟": ("yu chi",),
    "万俟": ("mo qi",),
    "单于": ("chan yu",),
    "长孙": ("zhang sun",),
    "澹台": ("tan tai",),
}


def load_domains(path: Path) -> dict[str, str]:
    """Wikidata item -> coarse domain (person, work, place, ...), from the docs/147 survey."""
    domains: dict[str, str] = {}
    if path.is_file():
        for line in path.read_text(encoding="utf-8").splitlines():
            parts = line.split("\t")
            if len(parts) >= 2:
                domains[parts[0]] = parts[1]
    return domains


def derive_readings(
    name: str,
    is_person: bool,
    multi_best: dict[str, tuple[str, float]],
    single_best: dict[str, tuple[str, float]],
) -> list[str]:
    if is_person:
        for surname, readings in COMPOUND_SURNAME_READINGS.items():
            if name.startswith(surname) and len(name) > len(surname):
                rest = derive_pinyin(name[len(surname) :], multi_best, single_best)
                return [] if rest is None else [f"{reading} {rest}" for reading in readings]
        readings = SURNAME_READINGS.get(name[0])
        if readings and len(name) >= 2:
            rest = derive_pinyin(name[1:], multi_best, single_best)
            return [] if rest is None else [f"{reading} {rest}" for reading in readings]
    pinyin = derive_pinyin(name, multi_best, single_best)
    return [] if pinyin is None else [pinyin]


def derive_pinyin(
    name: str,
    multi_best: dict[str, tuple[str, float]],
    single_best: dict[str, tuple[str, float]],
) -> str | None:
    syllables: list[str] = []
    i = 0
    n = len(name)
    while i < n:
        matched = False
        for span in range(min(4, n - i), 1, -1):
            sub = name[i : i + span]
            entry = multi_best.get(sub)
            if entry is not None:
                syllables.extend(entry[0].split(" "))
                i += span
                matched = True
                break
        if matched:
            continue
        single = single_best.get(name[i])
        if single is None:
            return None
        syllables.append(single[0])
        i += 1
    if len(syllables) != n:
        return None
    return " ".join(syllables)


def build_layer(args: argparse.Namespace) -> None:
    denied = load_denylist(Path(args.benchmarks_dir), Path(args.tiers_ps1))
    print(f"loaded denylist: {len(denied):,} blocked terms")

    existing_terms, multi_best, single_best = load_system_lexicon(Path(args.system_lexicon))
    print(
        f"loaded system lexicon: {len(existing_terms):,} multi-char terms, "
        f"{len(multi_best):,} trusted reading chunks, {len(single_best):,} single chars"
    )

    wikidata_names = load_wikidata_names(Path(args.wikidata))
    print(f"loaded CC0 Wikidata labels (2..8 Han): {len(wikidata_names):,}")
    domains = load_domains(Path(args.domains))
    print(f"loaded item domains: {len(domains):,}")

    best_views: dict[str, tuple[int, str]] = {}
    with lzma.open(args.names, "rt", encoding="utf-8") as stream:
        for line in stream:
            parts = line.rstrip("\n").split("\t")
            if len(parts) < 2:
                continue
            name = parts[0]
            views = int(parts[1])
            item = parts[2] if len(parts) > 2 else ""
            if views < args.min_views:
                continue
            if not is_cjk_unified(name):
                continue
            if name not in wikidata_names:
                continue
            if name in existing_terms or name in denied:
                continue
            prev = best_views.get(name, (0, ""))
            if views > prev[0]:
                best_views[name] = (views, item)

    print(f"residual CC0 candidates with views >= {args.min_views}: {len(best_views):,}")

    ranked_raw = sorted(best_views.items(), key=lambda kv: (-kv[1][0], kv[0]))
    by_key: dict[str, list[tuple[str, str, int]]] = defaultdict(list)
    total_selected = 0
    unresolved_pinyin = 0
    surname_read = 0

    for name, (views, item) in ranked_raw:
        if total_selected >= args.max_entries:
            break
        is_person = domains.get(item) == "person"
        readings = derive_readings(name, is_person, multi_best, single_best)
        if not readings:
            unresolved_pinyin += 1
            continue
        if readings != [derive_pinyin(name, multi_best, single_best)]:
            surname_read += 1
        for pinyin in readings:
            raw_key = pinyin.replace(" ", "")
            if not raw_key.isascii() or not raw_key.isalpha():
                unresolved_pinyin += 1
                continue
            bucket = by_key[raw_key]
            if len(bucket) >= args.max_per_key or any(entry[0] == name for entry in bucket):
                continue
            bucket.append((name, pinyin, min(views, 0xFFFFFFFF)))
            total_selected += 1
    print(f"person names read with their surname reading: {surname_read:,}")

    print(
        f"selected {total_selected:,} entries across {len(by_key):,} keys "
        f"(skipped {unresolved_pinyin:,} missing reliable char readings)"
    )

    sorted_keys = sorted(by_key.keys())
    blob = bytearray()
    blob_cache: dict[bytes, tuple[int, int]] = {}

    def intern(text: str) -> tuple[int, int]:
        encoded = text.encode("utf-8")
        cached = blob_cache.get(encoded)
        if cached is not None:
            return cached
        off = len(blob)
        blob.extend(encoded)
        val = (off, len(encoded))
        blob_cache[encoded] = val
        return val

    key_records = bytearray()
    entry_records = bytearray()
    first_entry = 0
    actual_entries = 0

    for raw_key in sorted_keys:
        entries = sorted(by_key[raw_key], key=lambda item: (-item[2], item[0]))
        rk_off, rk_len = intern(raw_key)
        key_records.extend(struct.pack("<IHHI", rk_off, rk_len, len(entries), first_entry))
        for term, pinyin, views in entries:
            t_off, t_len = intern(term)
            p_off, p_len = intern(pinyin)
            entry_records.extend(struct.pack("<IHIHI", t_off, t_len, p_off, p_len, views))
            first_entry += 1
            actual_entries += 1

    blob_offset = HEADER_WN1 + len(key_records) + len(entry_records)
    body = bytes(key_records) + bytes(entry_records) + bytes(blob)
    crc = zlib.crc32(body) & 0xFFFFFFFF
    header = struct.pack(
        "<8sIIIIII",
        MAGIC_WN1,
        VERSION_WN1,
        len(sorted_keys),
        actual_entries,
        blob_offset,
        crc,
        0,
    )
    payload = header + body

    out_bin = Path(args.out_bin)
    out_bin.parent.mkdir(parents=True, exist_ok=True)
    out_bin.write_bytes(payload)

    sha256 = hashlib.sha256(payload).hexdigest()
    manifest = {
        "schema": "cnime-world-names-v1",
        "license": "CC0-1.0",
        "sources": [
            "wikidata-labels (CC0-1.0)",
            "wikimedia-zh-pageviews (CC0-1.0)",
            "system.lexicon (first-party phonetic readings)",
        ],
        "min_views": args.min_views,
        "max_per_key": args.max_per_key,
        "max_entries": args.max_entries,
        "key_count": len(sorted_keys),
        "entry_count": actual_entries,
        "bytes": len(payload),
        "crc32": f"{crc:08x}",
        "sha256": sha256,
    }
    out_manifest = Path(args.out_manifest)
    out_manifest.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n"
    )
    print(f"wrote {out_bin} ({len(payload):,} bytes, sha256={sha256[:16]}...)")


def main() -> None:
    root = Path(__file__).resolve().parents[3]
    default_sys = (
        root
        / "u/app-containers-20261125/engines/package-Z/versions/"
        "CE4BFD9D806A35189A26E2A17764F55C1742C40D5C5D473DA168A27CA1CAD92B/system.lexicon"
    )
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wikidata", default=str(root / "u/world-lexicon-20261113/data/wikidata-names.tsv.xz"))
    parser.add_argument("--names", default=str(root / "u/world-lexicon-20261113/data/names.tsv.xz"))
    parser.add_argument("--domains", default=str(root / "u/world-lexicon-20261113/data/domains.tsv"))
    parser.add_argument("--system-lexicon", default=str(default_sys))
    parser.add_argument("--benchmarks-dir", default=str(root / "projects/cnime/benchmarks"))
    parser.add_argument(
        "--tiers-ps1", default=str(root / "projects/cnime/scripts/check-product-candidate-tiers.ps1")
    )
    parser.add_argument("--out-bin", default=str(root / "projects/cnime/assets/lexicon/cnime-world-names.bin"))
    parser.add_argument(
        "--out-manifest",
        default=str(root / "projects/cnime/assets/lexicon/cnime-world-names.manifest.json"),
    )
    parser.add_argument("--min-views", type=int, default=300)
    parser.add_argument("--max-per-key", type=int, default=2)
    parser.add_argument("--max-entries", type=int, default=50000)
    build_layer(parser.parse_args())


if __name__ == "__main__":
    main()
