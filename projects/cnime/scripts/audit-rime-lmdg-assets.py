#!/usr/bin/env python3
from __future__ import annotations

import argparse
import collections
import json
import subprocess
import sys
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parents[1]
PYTHON_ROOT = PROJECT_ROOT / "python"
if str(PYTHON_ROOT) not in sys.path:
    sys.path.insert(0, str(PYTHON_ROOT))

from cnime_train.rime_horizontal import (  # noqa: E402
    final_composition,
    normalize_tone_pinyin,
    read_keystroke_cases,
    sha256_file,
    write_json,
)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Audit RIME-LMDG/Wanxiang as an external data asset."
    )
    parser.add_argument("--lmdg-root", type=Path, required=True)
    parser.add_argument("--wanxiang-root", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--gram", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    return parser.parse_args()


def git_revision(path: Path) -> str:
    result = subprocess.run(
        [
            "git",
            "-c",
            f"safe.directory={path.as_posix()}",
            "-C",
            str(path),
            "rev-parse",
            "HEAD",
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    return result.stdout.strip() if result.returncode == 0 else "unknown"


def imported_dictionary_names(main_dictionary: Path) -> list[str]:
    names = []
    in_imports = False
    for raw_line in main_dictionary.read_text(encoding="utf-8-sig").splitlines():
        stripped = raw_line.strip()
        if stripped == "import_tables:":
            in_imports = True
            continue
        if not in_imports:
            continue
        if not raw_line.startswith((" ", "\t")):
            break
        value = stripped.split("#", 1)[0].strip()
        if not value.startswith("- "):
            continue
        name = value[2:].strip().replace("\\", "/")
        if name.startswith("dicts/"):
            name = name[len("dicts/") :]
        if name:
            names.append(name)
    if not names:
        raise ValueError(f"{main_dictionary}: no import_tables")
    return names


def length_bucket(length: int) -> str:
    if length <= 4:
        return str(length)
    if length <= 8:
        return "5-8"
    return "9+"


def main() -> None:
    args = parse_args()
    lmdg_root = args.lmdg_root.resolve()
    wanxiang_root = args.wanxiang_root.resolve()
    cases_path = args.cases.resolve()
    names = imported_dictionary_names(wanxiang_root / "wanxiang.dict.yaml")
    dictionary_paths = [lmdg_root / "dicts" / f"{name}.dict.yaml" for name in names]
    missing = [path for path in dictionary_paths if not path.is_file()]
    if missing:
        raise SystemExit(f"missing imported dictionaries: {missing}")

    cases = read_keystroke_cases(cases_path)
    wanted_codes = {final_composition(case) for case in cases}
    candidates: dict[str, dict[str, tuple[float, int, str]]] = {
        code: {} for code in wanted_codes
    }
    length_buckets: collections.Counter[str] = collections.Counter()
    file_reports = []
    unique_terms = set()
    unique_pairs = set()
    duplicate_pairs = 0
    malformed_rows = 0
    invalid_weights = 0
    syllable_mismatches = 0
    total_entries = 0
    order = 0

    for path in dictionary_paths:
        entries = 0
        explicit_codes = 0
        with path.open("r", encoding="utf-8-sig", errors="strict") as source:
            in_body = False
            for line_no, raw_line in enumerate(source, 1):
                stripped = raw_line.strip()
                if not in_body:
                    if stripped == "...":
                        in_body = True
                    continue
                if not stripped or raw_line.lstrip().startswith("#"):
                    continue
                fields = raw_line.rstrip("\r\n").split("\t")
                if len(fields) < 2:
                    malformed_rows += 1
                    continue
                if len(fields) > 3:
                    malformed_rows += 1
                term = fields[0].strip()
                code_raw = fields[1].strip()
                if not term or not code_raw:
                    malformed_rows += 1
                    continue
                entries += 1
                total_entries += 1
                explicit_codes += 1
                order += 1
                unique_terms.add(term)
                normalized_code = normalize_tone_pinyin(code_raw)
                pair = (term, normalized_code)
                if pair in unique_pairs:
                    duplicate_pairs += 1
                else:
                    unique_pairs.add(pair)
                length = len(term)
                length_buckets[length_bucket(length)] += 1
                if term and all("\u3400" <= char <= "\U000323af" for char in term):
                    if len(code_raw.split()) != len(term):
                        syllable_mismatches += 1
                weight = 100.0
                if len(fields) >= 3 and fields[2].strip():
                    try:
                        weight = float(fields[2].strip().rstrip("%"))
                        if not (weight == weight and abs(weight) != float("inf")):
                            raise ValueError
                    except ValueError:
                        invalid_weights += 1
                        weight = 0.0
                if normalized_code in candidates:
                    current = candidates[normalized_code].get(term)
                    row = (weight, order, path.name)
                    if current is None or row[0] > current[0]:
                        candidates[normalized_code][term] = row
        file_reports.append(
            {
                "name": path.name,
                "bytes": path.stat().st_size,
                "entries": entries,
                "explicit_code_entries": explicit_codes,
                "sha256": sha256_file(path),
            }
        )

    outcomes = []
    top1 = 0
    recall5 = 0
    by_mode: dict[str, list[bool]] = collections.defaultdict(list)
    for case in cases:
        code = final_composition(case)
        ranked = sorted(
            candidates.get(code, {}).items(),
            key=lambda item: (-item[1][0], item[1][1], item[0]),
        )
        terms = [term for term, _data in ranked[:5]]
        rank = terms.index(case.target_text) + 1 if case.target_text in terms else None
        top1 += int(rank == 1)
        recall5 += int(rank is not None)
        by_mode[case.input_mode].append(rank is not None)
        outcomes.append(
            {
                "case_id": case.case_id,
                "input_mode": case.input_mode,
                "composition": code,
                "gold": case.target_text,
                "rank": rank,
                "top5": terms,
            }
        )

    gram = None
    if args.gram:
        gram_path = args.gram.resolve()
        if not gram_path.is_file():
            raise SystemExit(f"Gram asset is missing: {gram_path}")
        gram = {
            "path": str(gram_path),
            "bytes": gram_path.stat().st_size,
            "sha256": sha256_file(gram_path),
        }

    result = {
        "schema": "cnime-rime-lmdg-asset-audit-v1",
        "role": "external_dictionary_and_statistical_language_model_asset",
        "license": "CC-BY-4.0",
        "product_inclusion_allowed": False,
        "source": {
            "lmdg_root": str(lmdg_root),
            "lmdg_revision": git_revision(lmdg_root),
            "wanxiang_root": str(wanxiang_root),
            "wanxiang_revision": git_revision(wanxiang_root),
            "cases": str(cases_path),
            "cases_sha256": sha256_file(cases_path),
        },
        "dictionaries": {
            "files": file_reports,
            "file_count": len(file_reports),
            "bytes": sum(row["bytes"] for row in file_reports),
            "entries": total_entries,
            "unique_terms": len(unique_terms),
            "unique_term_codes": len(unique_pairs),
            "duplicate_term_codes": duplicate_pairs,
            "malformed_rows": malformed_rows,
            "invalid_weights": invalid_weights,
            "syllable_mismatches": syllable_mismatches,
            "length_buckets": dict(sorted(length_buckets.items())),
        },
        "static_weight_ceiling": {
            "scope": "tone-stripped exact code plus raw dictionary weight; not librime",
            "cases": len(cases),
            "top1": top1 / len(cases),
            "recall_at_5": recall5 / len(cases),
            "by_input_mode_recall_at_5": {
                mode: sum(values) / len(values)
                for mode, values in sorted(by_mode.items())
            },
            "outcomes": outcomes,
        },
        "gram": gram,
    }
    write_json(args.out, result)
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
