"""Deterministic layered source builder for the CNIME LEX-XL lexicon."""

from __future__ import annotations

import collections
import contextlib
import hashlib
import json
import math
import os
import shutil
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import TextIO


SCHEMA = "cnime-lex-xl-layers-v1"
LAYERS = ("core", "general", "tail", "external", "domain")
LAYER_QUALITY = {
    "core": "A",
    "general": "B",
    "tail": "C",
    "external": "B",
    "domain": "A",
}


@dataclass(frozen=True)
class ParsedRow:
    term: str
    pinyin: str
    weight: float
    recovered: bool
    contains_ambiguous_character: bool


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        while block := source.read(1024 * 1024):
            digest.update(block)
    return digest.hexdigest().upper()


def active_files(main: Path) -> list[Path]:
    main = main.resolve(strict=True)
    values = [main]
    in_imports = False
    for raw in main.read_text(encoding="utf-8").split("\n"):
        raw = raw.removesuffix("\r")
        stripped = raw.strip()
        if stripped == "...":
            break
        if stripped == "import_tables:":
            in_imports = True
            continue
        if in_imports and not raw.startswith((" ", "\t")):
            in_imports = False
        if not in_imports or not stripped.startswith("- "):
            continue
        relative = stripped[2:].split("#", 1)[0].strip()
        if not relative:
            continue
        path = main.parent / relative
        if not path.suffix:
            path = path.with_suffix(".dict.yaml")
        values.append(path.resolve(strict=True))
    return sorted(set(values))


def body_rows(path: Path):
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
        yield line_number, raw.split("\t")


def parse_number(value: str) -> float | None:
    try:
        parsed = float(value.strip().removesuffix("%"))
    except ValueError:
        return None
    return parsed if math.isfinite(parsed) and parsed >= 0.0 else None


def canonical_pinyin(value: str) -> str:
    return " ".join(value.strip().lower().replace("ü", "v").split())


def validate_term(term: str, path: Path, line: int) -> str:
    term = term.strip()
    utf16_units = len(term.encode("utf-16-le")) // 2
    if (
        not term
        or any(value in term for value in ("\t", "\r", "\n"))
        or len(term.encode("utf-8")) > 1024
        or utf16_units > 128
    ):
        raise ValueError(f"{path}:{line}: term violates CNIME format limits")
    return term


def primary_readings(
    files: list[Path],
) -> tuple[dict[str, str], set[str]]:
    readings: dict[str, list[tuple[float, str]]] = collections.defaultdict(list)
    for path in files:
        for line, fields in body_rows(path):
            if len(fields) < 2 or not fields[1].strip():
                continue
            if parse_number(fields[1]) is not None:
                continue
            term = validate_term(fields[0], path, line)
            pinyin = canonical_pinyin(fields[1])
            syllables = pinyin.split()
            if len(term) != 1 or len(syllables) != 1:
                continue
            weight = 100.0
            if len(fields) >= 3 and fields[2].strip():
                parsed = parse_number(fields[2])
                if parsed is None:
                    raise ValueError(f"{path}:{line}: invalid weight {fields[2]}")
                weight = parsed
            readings[term].append((weight, syllables[0]))

    primary: dict[str, str] = {}
    ambiguous: set[str] = set()
    for char, values in readings.items():
        values.sort(key=lambda row: (-row[0], row[1]))
        primary[char] = values[0][1]
        if len({pinyin for _, pinyin in values}) > 1:
            ambiguous.add(char)
    return primary, ambiguous


def source_layer(path: Path, source_root: Path) -> str:
    relative = path.relative_to(source_root).as_posix()
    if relative in {"cn_dicts/8105.dict.yaml", "cn_dicts/base.dict.yaml"}:
        return "core"
    if relative == "cn_dicts/tencent.dict.yaml":
        return "tail"
    return "general"


def parse_rime_row(
    path: Path,
    line: int,
    fields: list[str],
    primary: dict[str, str],
    ambiguous: set[str],
    weight_scale: float,
) -> ParsedRow:
    if not fields:
        raise ValueError(f"{path}:{line}: empty Rime row")
    term = validate_term(fields[0], path, line)
    explicit = (
        len(fields) >= 2
        and bool(fields[1].strip())
        and parse_number(fields[1]) is None
    )
    if explicit:
        if len(fields) > 3:
            raise ValueError(f"{path}:{line}: Rime row has extra TSV columns")
        pinyin = canonical_pinyin(fields[1])
        weight = 100.0
        if len(fields) >= 3 and fields[2].strip():
            parsed = parse_number(fields[2])
            if parsed is None:
                raise ValueError(f"{path}:{line}: invalid weight {fields[2]}")
            weight = parsed
        recovered = False
    else:
        unknown = sorted({char for char in term if char not in primary})
        if unknown:
            shown = "".join(unknown[:8])
            raise ValueError(
                f"{path}:{line}: cannot derive pinyin for unknown characters {shown}"
            )
        pinyin = " ".join(primary[char] for char in term)
        weight = 100.0
        if len(fields) >= 2 and fields[1].strip():
            parsed = parse_number(fields[1])
            if parsed is None:
                raise ValueError(f"{path}:{line}: invalid derived-row weight")
            weight = parsed
        elif len(fields) >= 3 and fields[2].strip():
            parsed = parse_number(fields[2])
            if parsed is None:
                raise ValueError(f"{path}:{line}: invalid weight {fields[2]}")
            weight = parsed
        recovered = True
    if not pinyin or len(pinyin.encode("utf-8")) > 256:
        raise ValueError(f"{path}:{line}: pinyin violates CNIME format limits")
    return ParsedRow(
        term=term,
        pinyin=pinyin,
        weight=weight * weight_scale,
        recovered=recovered,
        contains_ambiguous_character=any(char in ambiguous for char in term),
    )


def parse_overlay_row(path: Path, line: int, raw: str) -> ParsedRow | None:
    if not raw.strip() or raw.lstrip().startswith("#"):
        return None
    if line == 1 and raw.startswith("term\tpinyin"):
        return None
    fields = raw.removesuffix("\r").split("\t")
    if not 2 <= len(fields) <= 3:
        raise ValueError(f"{path}:{line}: expected 2 or 3 TSV columns")
    term = validate_term(fields[0], path, line)
    pinyin = canonical_pinyin(fields[1])
    if not pinyin:
        raise ValueError(f"{path}:{line}: domain overlay requires explicit pinyin")
    weight = 100.0
    if len(fields) == 3 and fields[2].strip():
        parsed = parse_number(fields[2])
        if parsed is None:
            raise ValueError(f"{path}:{line}: invalid weight {fields[2]}")
        weight = parsed
    return ParsedRow(term, pinyin, weight, False, False)


def weight_text(value: float) -> str:
    return format(value, ".9g")


def write_row(target: TextIO, row: ParsedRow) -> None:
    target.write(f"{row.term}\t{row.pinyin}\t{weight_text(row.weight)}\n")


def build_layers(
    source: Path,
    output: Path,
    *,
    domain_overlays: list[Path] | None = None,
    external_overlays: list[Path] | None = None,
    tail_weight_scale: float = 0.85,
) -> dict[str, object]:
    if not 0.0 < tail_weight_scale <= 1.0:
        raise ValueError("tail weight scale must be in (0, 1]")
    source = source.resolve(strict=True)
    source_root = source.parent
    output = output.resolve()
    if output.exists():
        raise FileExistsError(f"LEX-XL output already exists: {output}")
    files = active_files(source)
    overlays = [path.resolve(strict=True) for path in (domain_overlays or [])]
    external = [path.resolve(strict=True) for path in (external_overlays or [])]
    primary, ambiguous = primary_readings(files)
    if not primary:
        raise ValueError("active Rime source has no single-character reading table")

    staging = output.with_name(f"{output.name}.tmp-{os.getpid()}-{uuid.uuid4().hex}")
    staging.mkdir(parents=True)
    counts: dict[str, collections.Counter[str]] = {
        layer: collections.Counter() for layer in LAYERS
    }
    source_counts: dict[str, collections.Counter[str]] = {}
    try:
        with contextlib.ExitStack() as stack:
            handles = {
                layer: stack.enter_context(
                    (staging / f"{layer}.tsv").open(
                        "w", encoding="utf-8", newline="\n"
                    )
                )
                for layer in LAYERS
            }
            for layer, handle in handles.items():
                handle.write("term\tpinyin\tweight\n")
                runtime_role = "recall-only" if layer == "external" else "trusted"
                handle.write(
                    f"# schema={SCHEMA}; layer={layer}; quality={LAYER_QUALITY[layer]}; "
                    f"runtime_role={runtime_role}\n"
                )

            for path in files:
                relative = path.relative_to(source_root).as_posix()
                layer = source_layer(path, source_root)
                scale = tail_weight_scale if layer == "tail" else 1.0
                per_source: collections.Counter[str] = collections.Counter()
                for line, fields in body_rows(path):
                    row = parse_rime_row(
                        path, line, fields, primary, ambiguous, scale
                    )
                    write_row(handles[layer], row)
                    counts[layer]["rows"] += 1
                    per_source["rows"] += 1
                    if row.recovered:
                        counts[layer]["recovered"] += 1
                        per_source["recovered"] += 1
                    if row.contains_ambiguous_character:
                        counts[layer]["ambiguous"] += 1
                        per_source["ambiguous"] += 1
                source_counts[relative] = per_source

            for layer, paths in (("external", external), ("domain", overlays)):
                for path in paths:
                    per_source = collections.Counter()
                    for line, raw in enumerate(
                        path.read_text(encoding="utf-8").split("\n"), start=1
                    ):
                        row = parse_overlay_row(path, line, raw)
                        if row is None:
                            continue
                        write_row(handles[layer], row)
                        counts[layer]["rows"] += 1
                        per_source["rows"] += 1
                    source_counts[f"overlay:{layer}:{path}"] = per_source

        layer_files = []
        for layer in LAYERS:
            path = staging / f"{layer}.tsv"
            layer_files.append(
                {
                    "layer": layer,
                    "quality_grade": LAYER_QUALITY[layer],
                    "runtime_role": "recall-only" if layer == "external" else "trusted",
                    "path": path.name,
                    "bytes": path.stat().st_size,
                    "sha256": sha256_file(path),
                    "rows": counts[layer]["rows"],
                    "recovered_rows": counts[layer]["recovered"],
                    "ambiguous_character_rows": counts[layer]["ambiguous"],
                }
            )
        manifest: dict[str, object] = {
            "schema": SCHEMA,
            "source": {
                "root_label": source_root.name,
                "main": source.name,
            },
            "source_files": [
                {
                    "path": path.relative_to(source_root).as_posix(),
                    "bytes": path.stat().st_size,
                    "sha256": sha256_file(path),
                    "layer": source_layer(path, source_root),
                    **dict(sorted(source_counts[path.relative_to(source_root).as_posix()].items())),
                }
                for path in files
            ],
            "domain_overlays": [
                {
                    "path": path.name,
                    "bytes": path.stat().st_size,
                    "sha256": sha256_file(path),
                    **dict(sorted(source_counts[f"overlay:domain:{path}"].items())),
                }
                for path in overlays
            ],
            "external_overlays": [
                {
                    "path": path.name,
                    "bytes": path.stat().st_size,
                    "sha256": sha256_file(path),
                    **dict(sorted(source_counts[f"overlay:external:{path}"].items())),
                }
                for path in external
            ],
            "single_character_readings": {
                "characters": len(primary),
                "ambiguous_characters": len(ambiguous),
                "selection": "highest-weight-active-reading-then-lexical",
            },
            "policy": {
                "runtime_layout": "single-compact-mmap-after-global-term-pinyin-max-weight-dedupe",
                "correction_evidence": "external recall-only entries remain selectable but cannot suppress typo recovery",
                "missing_pinyin": "derive-from-active-primary-character-table-or-fail-closed",
                "tail_weight_scale": tail_weight_scale,
                "raw_source_excerpt_embedded": False,
            },
            "totals": {
                "rows": sum(value["rows"] for value in counts.values()),
                "recovered_rows": sum(
                    value["recovered"] for value in counts.values()
                ),
                "ambiguous_character_rows": sum(
                    value["ambiguous"] for value in counts.values()
                ),
            },
            "layers": layer_files,
        }
        (staging / "layers-manifest.json").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        output.parent.mkdir(parents=True, exist_ok=True)
        os.replace(staging, output)
        return manifest
    except BaseException:
        shutil.rmtree(staging, ignore_errors=True)
        raise
