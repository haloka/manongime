from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.runtime_dataset import observed_case


SCHEMA = "cnime-structured-rank-case-v2"
SPLIT_ORDER = {"train": 0, "validation": 1, "test": 2}
ASCII_PINYIN = re.compile(r"^[a-z]+$")


@dataclass(frozen=True)
class InputSpec:
    path: Path
    role: str


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Convert candidate recall ledgers into the structured-v2 training contract. "
            "Novel inputs are always train-only; validation and test must be non-novel."
        )
    )
    parser.add_argument("--novel", type=Path, action="append", default=[])
    parser.add_argument("--validation", type=Path, action="append", default=[])
    parser.add_argument("--test", type=Path, action="append", default=[])
    parser.add_argument("--novel-source-manifest", type=Path, required=True)
    parser.add_argument("--corpus-manifest", type=Path, required=True)
    parser.add_argument("--evaluation-manifest", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--manifest-out", type=Path, required=True)
    return parser.parse_args()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def compact_pinyin(value: str) -> tuple[str, list[str]]:
    syllables = value.strip().lower().split()
    raw = "".join(syllables)
    if (
        not syllables
        or len(syllables) > 16
        or not ASCII_PINYIN.fullmatch(raw)
        or len(raw) > 64
        or any(not ASCII_PINYIN.fullmatch(syllable) for syllable in syllables)
    ):
        raise ValueError("invalid pinyin")
    return raw, syllables


def normalize_context(value: str) -> str:
    return "".join(str(value).split())[-512:]


def convert_case(value: dict[str, object], role: str, path: Path, line_number: int) -> dict[str, object]:
    expected_split = "train" if role == "novel" else role
    if role != "novel" and value.get("domain") == "novels":
        raise ValueError(f"{path}:{line_number}: novel data is forbidden in {role}")
    if role != "novel" and value.get("source_class") != "licensed":
        raise ValueError(f"{path}:{line_number}: evaluation data must be licensed non-novel data")

    raw_pinyin, _ = compact_pinyin(str(value["pinyin"]))
    runtime = value.get("runtime_path_record")
    if not isinstance(runtime, dict):
        raise ValueError(f"{path}:{line_number}: real runtime_path_record required; use collect-runtime-training-paths.py instead of inventing word boundaries")
    source_prefix = "novels-all" if role == "novel" else f"general-{role}"
    source = {
        "case_id": f"{source_prefix}-{value['case_id']}",
        "split": expected_split,
        "source_group": source_prefix,
        "source_class": "local-private" if role == "novel" else "licensed",
        "raw_pinyin": raw_pinyin,
        "target": str(value["target"]),
    }
    case, audit = observed_case(source, runtime)
    if case is None:
        raise ValueError(f"{path}:{line_number}: {audit['status']}; preserve this case in the runtime collector audit denominator")
    return case


def input_specs(args: argparse.Namespace) -> Iterable[InputSpec]:
    for path in args.novel:
        yield InputSpec(path, "novel")
    for path in args.validation:
        yield InputSpec(path, "validation")
    for path in args.test:
        yield InputSpec(path, "test")


def main() -> None:
    args = parse_args()
    specs = list(input_specs(args))
    if not args.novel or not args.validation or not args.test:
        raise ValueError("novel, validation, and test inputs are all required")
    for path in [
        *(spec.path for spec in specs),
        args.novel_source_manifest,
        args.corpus_manifest,
        args.evaluation_manifest,
    ]:
        if not path.is_file():
            raise FileNotFoundError(path)

    novel_source = json.loads(args.novel_source_manifest.read_text(encoding="utf-8-sig"))
    source_files = novel_source.get("files")
    if not isinstance(source_files, list) or len(source_files) != 46:
        raise ValueError("the initial model contract requires exactly all 46 declared novels")

    corpus_manifest = json.loads(args.corpus_manifest.read_text(encoding="utf-8-sig"))
    corpus_paths = {str(item.get("path")) for item in corpus_manifest.get("files", [])}
    required_corpus_paths = {
        "files/tokenized/train.tokens.txt",
        "files/tokenized/validation.tokens.txt",
        "files/tokenized/test.tokens.txt",
    }
    if not required_corpus_paths.issubset(corpus_paths):
        raise ValueError("corpus manifest does not declare all three prepared novel partitions")

    evaluation_manifest = json.loads(
        args.evaluation_manifest.read_text(encoding="utf-8-sig")
    )
    evaluation_domains = set(evaluation_manifest.get("domain_order", []))
    required_evaluation_domains = {
        "conversation",
        "encyclopedia",
        "office-governance",
        "public-current",
        "technical-scholarly",
    }
    if evaluation_domains != required_evaluation_domains or any(
        "novel" in str(domain).lower() for domain in evaluation_domains
    ):
        raise ValueError("evaluation manifest must contain the five non-novel domains only")

    cases_by_fingerprint: dict[str, dict[str, object]] = {}
    origin_by_fingerprint: dict[str, str] = {}
    input_audit: list[dict[str, object]] = []
    raw_counts: Counter[str] = Counter()
    duplicate_counts: Counter[str] = Counter()
    for spec in specs:
        lines = 0
        accepted = 0
        with spec.path.open("r", encoding="utf-8") as handle:
            for line_number, line in enumerate(handle, 1):
                if not line.strip():
                    continue
                lines += 1
                case = convert_case(json.loads(line), spec.role, spec.path, line_number)
                raw_counts[str(case["split"])] += 1
                fingerprint_value = "\0".join(
                    (str(case["context"]), str(case["raw_pinyin"]), str(case["target_stable_id"]))
                )
                fingerprint = hashlib.sha256(fingerprint_value.encode("utf-8")).hexdigest()
                previous = cases_by_fingerprint.get(fingerprint)
                if previous is None:
                    cases_by_fingerprint[fingerprint] = case
                    origin_by_fingerprint[fingerprint] = spec.role
                    accepted += 1
                    continue
                previous_split = str(previous["split"])
                current_split = str(case["split"])
                duplicate_counts[f"{previous_split}->{current_split}"] += 1
                # Evaluation wins over training. Test wins over validation. This removes
                # cross-source text reuse from training instead of leaking it into metrics.
                if SPLIT_ORDER[current_split] > SPLIT_ORDER[previous_split]:
                    cases_by_fingerprint[fingerprint] = case
                    origin_by_fingerprint[fingerprint] = spec.role
                    accepted += 1
        input_audit.append(
            {
                "path": str(spec.path.resolve()),
                "role": spec.role,
                "bytes": spec.path.stat().st_size,
                "sha256": sha256_file(spec.path),
                "lines": lines,
                "accepted_before_cross_input_replacement": accepted,
            }
        )

    cases = sorted(
        cases_by_fingerprint.values(),
        key=lambda item: (SPLIT_ORDER[str(item["split"])], str(item["case_id"])),
    )
    final_counts = Counter(str(case["split"]) for case in cases)
    source_classes = Counter(str(case["source_class"]) for case in cases)
    if final_counts["train"] == 0 or final_counts["validation"] == 0 or final_counts["test"] == 0:
        raise ValueError("all three isolated splits must be non-empty")
    if any(case["source_class"] != "local-private" for case in cases if case["split"] == "train"):
        raise ValueError("train contains non-novel data")
    if any(case["source_class"] != "licensed" for case in cases if case["split"] != "train"):
        raise ValueError("evaluation contains novel or private data")

    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("w", encoding="utf-8", newline="\n") as handle:
        for case in cases:
            handle.write(json.dumps(case, ensure_ascii=False, separators=(",", ":")) + "\n")

    manifest = {
        "schema": "cnime-structured-training-dataset-manifest-v1",
        "policy": {
            "training": "all-46-local-novels-only",
            "validation": "licensed-non-novel-only",
            "test": "licensed-non-novel-only",
            "cross_split_duplicate_policy": "evaluation-wins-test-over-validation-over-train",
            "raw_novels_release_eligible": False,
        },
        "declared_novel_source_files": len(source_files),
        "novel_source_manifest": {
            "path": str(args.novel_source_manifest.resolve()),
            "sha256": sha256_file(args.novel_source_manifest),
            "content_id": novel_source.get("content_id"),
            "license_status": novel_source.get("metadata", {}).get("license_status"),
        },
        "corpus_manifest": {
            "path": str(args.corpus_manifest.resolve()),
            "sha256": sha256_file(args.corpus_manifest),
            "content_id": corpus_manifest.get("content_id"),
        },
        "evaluation_manifest": {
            "path": str(args.evaluation_manifest.resolve()),
            "sha256": sha256_file(args.evaluation_manifest),
            "domains": sorted(evaluation_domains),
        },
        "inputs": input_audit,
        "raw_split_counts": dict(sorted(raw_counts.items())),
        "final_split_counts": dict(sorted(final_counts.items())),
        "source_classes": dict(sorted(source_classes.items())),
        "duplicates": dict(sorted(duplicate_counts.items())),
        "output": {
            "path": str(args.out.resolve()),
            "bytes": args.out.stat().st_size,
            "sha256": sha256_file(args.out),
            "cases": len(cases),
        },
    }
    args.manifest_out.parent.mkdir(parents=True, exist_ok=True)
    args.manifest_out.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(
        "built_structured_dataset "
        f"train={final_counts['train']} validation={final_counts['validation']} "
        f"test={final_counts['test']} novels={len(source_files)}"
    )


if __name__ == "__main__":
    main()
