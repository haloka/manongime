#!/usr/bin/env python3
"""Create a deterministic, local-only cleaned corpus from an audit manifest."""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import re
import sys
import unicodedata
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path
from types import ModuleType


SENTENCE_BOUNDARY_RE = re.compile(r"[。！？!?；;]+")
SECONDARY_BOUNDARY_RE = re.compile(r"[，,：:]+")
WHITESPACE_RE = re.compile(r"[\t \u3000]+")
AUTHOR_RE = re.compile(r"作者[：:]\s*([^.]*)\.txt$", re.IGNORECASE)
BAD_UNICODE_RE = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f\ue000-\uf8ff\ufffd]")
MOJIBAKE_MARKERS = ("锟斤拷", "烫烫烫", "屯屯屯")
DEFAULT_SPLIT_SEED = "cnime-corpus-split-v1:3979"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Clean and split an audited local corpus.")
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--audit", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument(
        "--mode", required=True, choices=("local-research-only", "release-training")
    )
    parser.add_argument("--seed", default=DEFAULT_SPLIT_SEED)
    return parser.parse_args()


def load_audit_module() -> ModuleType:
    path = Path(__file__).with_name("audit-corpus.py")
    spec = importlib.util.spec_from_file_location("cnime_audit_corpus", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def author_group(relative_path: str) -> str:
    match = AUTHOR_RE.search(relative_path)
    if match:
        return "author:" + match.group(1).strip()
    return "work:" + relative_path


def fixed_split_assignments(groups: dict[str, int], seed: str) -> dict[str, str]:
    assignments: dict[str, str] = {}
    observed = defaultdict(int)
    for group in sorted(groups):
        digest = hashlib.sha256(f"{seed}\0{group}".encode("utf-8")).digest()
        bucket = int.from_bytes(digest[:8], "big") / 2**64
        split = "test" if bucket < 0.10 else "validation" if bucket < 0.20 else "train"
        assignments[group] = split
        observed[split] += groups[group]
    if any(observed[name] == 0 for name in ("train", "validation", "test")):
        raise RuntimeError("fixed source-level split produced an empty partition")
    return assignments


def source_processing_order(
    rows: list[dict[str, object]], assignments: dict[str, str]
) -> list[dict[str, object]]:
    # Holdout sources win exact-line deduplication, so adding a new training
    # source cannot silently remove existing validation or test examples.
    priority = {"validation": 0, "test": 1, "train": 2}
    return sorted(
        rows,
        key=lambda row: (
            priority[assignments[author_group(str(row["path"]))]],
            str(row["path"]),
        ),
    )


def prepared_content_id(
    source_content_id: str,
    mode: str,
    seed: str,
    split_stats: dict[str, dict[str, object]],
) -> str:
    digest = hashlib.sha256(b"cnime-prepared-corpus-v2\0")
    digest.update(source_content_id.encode("ascii"))
    digest.update(b"\0")
    digest.update(mode.encode("ascii"))
    digest.update(b"\0")
    digest.update(seed.encode("utf-8"))
    for split in ("train", "validation", "test"):
        digest.update(b"\0")
        digest.update(split.encode("ascii"))
        digest.update(bytes.fromhex(str(split_stats[split]["sha256"])))
    return digest.hexdigest().upper()


def split_long_segment(segment: str, maximum: int = 300) -> list[str]:
    if len(segment) <= maximum:
        return [segment]
    pieces = [piece.strip() for piece in SECONDARY_BOUNDARY_RE.split(segment) if piece.strip()]
    output: list[str] = []
    buffer = ""
    for piece in pieces:
        if len(piece) > maximum:
            if buffer:
                output.append(buffer)
                buffer = ""
            output.extend(piece[index : index + maximum] for index in range(0, len(piece), maximum))
        elif not buffer:
            buffer = piece
        elif len(buffer) + 1 + len(piece) <= maximum:
            buffer += "，" + piece
        else:
            output.append(buffer)
            buffer = piece
    if buffer:
        output.append(buffer)
    return output


def main() -> int:
    args = parse_args()
    source = args.source.resolve(strict=True)
    audit_path = args.audit.resolve(strict=True)
    audit = json.loads(audit_path.read_text(encoding="utf-8"))
    if audit.get("schema_version") != 1:
        raise ValueError("unsupported audit schema")
    if audit["summary"]["technical_gate"] != "pass":
        raise ValueError("technical gate is not pass")
    if args.mode == "release-training" and audit["summary"]["release_gate"] != "pass":
        raise ValueError("release-training requires a passed release gate")

    audit_module = load_audit_module()
    rows = audit["files"]
    groups: dict[str, int] = defaultdict(int)
    for row in rows:
        groups[author_group(row["path"])] += int(row["candidate_training_characters"])
    group_splits = fixed_split_assignments(groups, args.seed)

    output = args.out.resolve()
    output.mkdir(parents=True, exist_ok=True)
    temp_paths = {name: output / f"{name}.txt.tmp" for name in ("train", "validation", "test")}
    final_paths = {name: output / f"{name}.txt" for name in temp_paths}
    handles = {name: path.open("w", encoding="utf-8", newline="\n") for name, path in temp_paths.items()}
    split_hashes = {name: hashlib.sha256() for name in handles}
    split_stats = {
        name: {"sources": 0, "sentences": 0, "characters": 0, "bytes": 0}
        for name in handles
    }
    seen_substantive: set[bytes] = set()
    dropped = defaultdict(int)
    source_manifest: list[dict[str, object]] = []

    try:
        ordered_rows = source_processing_order(rows, group_splits)
        for index, row in enumerate(ordered_rows, start=1):
            relative = row["path"]
            path = source / Path(relative)
            data = path.read_bytes()
            actual_hash = hashlib.sha256(data).hexdigest()
            if actual_hash != row["sha256"]:
                raise ValueError(f"source changed after audit: {relative}")
            encoding, text, status = audit_module.detect_and_decode(data)
            if status != "ok" or encoding != row["encoding"]:
                raise ValueError(f"decode result changed after audit: {relative}")

            group = author_group(relative)
            split = group_splits[group]
            split_stats[split]["sources"] += 1
            source_kept = 0
            source_dropped = 0
            print(f"[{index}/{len(rows)}] {split}: {relative}", file=sys.stderr)

            for raw_line in text.splitlines():
                line = unicodedata.normalize("NFC", raw_line).strip().lstrip("\ufeff")
                line = WHITESPACE_RE.sub(" ", line)
                if len(line) < 2:
                    dropped["empty-or-short"] += 1
                    source_dropped += 1
                    continue
                if BAD_UNICODE_RE.search(line) or any(marker in line for marker in MOJIBAKE_MARKERS):
                    dropped["bad-unicode"] += 1
                    source_dropped += 1
                    continue
                if audit_module.URL_RE.search(line):
                    dropped["url"] += 1
                    source_dropped += 1
                    continue
                if audit_module.HTML_RE.search(line):
                    dropped["html"] += 1
                    source_dropped += 1
                    continue
                if audit_module.BOILERPLATE_RE.search(line):
                    dropped["boilerplate"] += 1
                    source_dropped += 1
                    continue
                if audit_module.CHAPTER_RE.search(line):
                    dropped["chapter-heading"] += 1
                    source_dropped += 1
                    continue

                if len(line) >= 20:
                    digest = hashlib.blake2b(line.encode("utf-8"), digest_size=16).digest()
                    if digest in seen_substantive:
                        dropped["exact-substantive-duplicate"] += 1
                        source_dropped += 1
                        continue
                    seen_substantive.add(digest)

                emitted = False
                for segment in SENTENCE_BOUNDARY_RE.split(line):
                    segment = segment.strip(" \t\r\n\"'“”‘’《》【】[]（）()—-…·")
                    if len(segment) < 2:
                        continue
                    for piece in split_long_segment(segment):
                        if len(piece) < 2:
                            continue
                        encoded = (piece + "\n").encode("utf-8")
                        handles[split].write(piece + "\n")
                        split_hashes[split].update(encoded)
                        split_stats[split]["sentences"] += 1
                        split_stats[split]["characters"] += len(piece)
                        split_stats[split]["bytes"] += len(encoded)
                        source_kept += 1
                        emitted = True
                if not emitted:
                    dropped["no-sentence-after-split"] += 1
                    source_dropped += 1

            source_manifest.append(
                {
                    "path": relative,
                    "sha256": actual_hash,
                    "author_group": group,
                    "split": split,
                    "sentences_kept": source_kept,
                    "lines_dropped": source_dropped,
                }
            )
    finally:
        for handle in handles.values():
            handle.close()

    for split in final_paths:
        os.replace(temp_paths[split], final_paths[split])
        split_stats[split]["sha256"] = split_hashes[split].hexdigest()

    source_content_id = str(
        audit.get("source_content_id")
        or audit.get("summary", {}).get("source_content_id")
        or ""
    )
    if len(source_content_id) != 64:
        raise ValueError("audit is missing a valid source_content_id")
    report = {
        "schema_version": 1,
        "generated_at_utc": datetime.now(timezone.utc).isoformat(),
        "mode": args.mode,
        "source": str(source),
        "source_content_id": source_content_id,
        "audit_sha256": hashlib.sha256(audit_path.read_bytes()).hexdigest(),
        "split_algorithm": "author-grouped-fixed-sha256-bucket-v2",
        "split_seed": args.seed,
        "normalization": "Unicode NFC; strict source encoding; UTF-8 LF output",
        "deduplication": (
            "global exact line deduplication for normalized lines >=20 chars; "
            "validation then test then train source priority"
        ),
        "splits": split_stats,
        "dropped": dict(sorted(dropped.items())),
        "sources": source_manifest,
    }
    report["prepared_content_id"] = prepared_content_id(
        source_content_id, args.mode, args.seed, split_stats
    )
    (output / "prepared-corpus.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(json.dumps({"splits": split_stats, "dropped": report["dropped"]}, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
