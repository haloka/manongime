#!/usr/bin/env python3
"""Remove retired CNIME experiment payloads after canonical assets are verified.

The default mode is a read-only inventory. Pass ``--apply`` only after reviewing
the printed target list. The script intentionally uses a closed allow-list of
directories and refuses paths outside this project's legacy artifact root.
"""

from __future__ import annotations

import argparse
import json
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path


PROJECT_ROOT = Path(__file__).resolve().parents[1]
LEGACY_ROOT = (PROJECT_ROOT / "artifacts").resolve()
QUALITY_ROOT = LEGACY_ROOT / "quality" / "accuracy-association-v5"
DATA_ROOT = (PROJECT_ROOT / "data-local").resolve()

# These whole trees are superseded by content-addressed sources, adopted active
# assets and the compact final-evidence archive in data-local.
EXACT_DIRECTORIES = (
    LEGACY_ROOT / "local-ceiling-v1",
    LEGACY_ROOT / "local-ceiling-v2",
    LEGACY_ROOT / "corpus",
    LEGACY_ROOT / "ngram",
    LEGACY_ROOT / "mkn",
    LEGACY_ROOT / "g2pw" / "downloads",
    LEGACY_ROOT / "hf-jobs" / "20260728-092001-q1-5-causal",
    QUALITY_ROOT / "q1.5-fivegram-distill-top8",
    QUALITY_ROOT / "q1.5-multi-baseline",
    QUALITY_ROOT / "q1.5-r12-aligned-frozen-v1",
    QUALITY_ROOT / "q1.5-r12-bank-view-v1",
    QUALITY_ROOT / "r12-independent-sources",
    QUALITY_ROOT / "q1.5-r6-aligned-frozen-v1",
    QUALITY_ROOT / "q1.5-r7-aligned-frozen-v1",
    QUALITY_ROOT / "q1.5-r8-aligned-frozen-v1",
    QUALITY_ROOT / "q1.5-r9-aligned-frozen-v1",
    QUALITY_ROOT / "q1.5-r10-aligned-test-r9-v1",
    QUALITY_ROOT / "q1.5-r10-aligned-validation-r9-v1",
)

# Failed or superseded model families. Compact conclusions were archived before
# deleting their checkpoints, candidate streams, grids and temporary bundles.
QUALITY_PREFIXES = (
    "hf-nextword-r10-",
    "hf-nextword-r11-",
    "q1.5-ar-",
    "q1.5-causal-",
    "q1.5-dynamic-slots-",
    "q1.5-hybrid-",
    "q1.5-index-ar-",
    "q1.5-sequence-",
    "q1.5-r2-hierarchical-",
    "q1.5-r3-composed-",
    "q1.5-r3-multi-",
    "q1.5-r3-span-pools-",
    "q1.5-r4-neural-",
    "q1.5-r4-pool-cache-",
)

REQUIRED_MANIFESTS = (
    DATA_ROOT / "active-assets.json",
    DATA_ROOT / "evidence" / "legacy-final" / "pre-r13-20260730" / "manifest.json",
    DATA_ROOT
    / "sources"
    / "wikimedia-wikipedia-20231101-zh"
    / "7846EAE0D119C34DCB3A33F795CCA0AB794FDE9D630A2945AFA08EF9DEC27BA1"
    / "manifest.json",
    DATA_ROOT
    / "sources"
    / "thu-coai-lccc-base"
    / "219FDEABB21D3AC42F2B5E7C6E9A3C5871FD29CFFE9AC9B1AD22C50DA12344FC"
    / "manifest.json",
    DATA_ROOT
    / "sources"
    / "opencsg-cimd"
    / "FA7345507F34ABB6D6BF98E47BA9560CB5002F2F1EA9FAD824A7F486BDE754FA"
    / "manifest.json",
    DATA_ROOT
    / "datasets"
    / "legacy-five-domain-frozen"
    / "1ACD3370231ADCC4903185509E344AA2C23C78D033F9EEFBA339BB52B8C06BB2"
    / "manifest.json",
)


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


def directory_stats(path: Path) -> tuple[int, int]:
    files = 0
    size = 0
    for item in path.rglob("*"):
        if item.is_file():
            files += 1
            size += item.stat().st_size
    return files, size


def assert_safe_target(path: Path) -> Path:
    resolved = path.resolve(strict=True)
    if not resolved.is_dir():
        raise ValueError(f"cleanup target is not a directory: {resolved}")
    if resolved == LEGACY_ROOT or LEGACY_ROOT not in resolved.parents:
        raise ValueError(f"cleanup target escaped the artifact root: {resolved}")
    if resolved.is_symlink():
        raise ValueError(f"cleanup target may not be a symlink: {resolved}")
    return resolved


def verify_prerequisites() -> None:
    missing = [str(path) for path in REQUIRED_MANIFESTS if not path.is_file()]
    if missing:
        raise FileNotFoundError(
            "canonical archive is incomplete; refusing cleanup:\n"
            + "\n".join(missing)
        )

    sys.path.insert(0, str(PROJECT_ROOT / "python"))
    from cnime_train.asset_pipeline import KINDS, verify_asset

    for directory in KINDS.values():
        for manifest in (DATA_ROOT / directory).glob("*/*/manifest.json"):
            parsed = json.loads(manifest.read_text(encoding="utf-8"))
            if parsed.get("schema") == "cnime-data-asset-v1":
                verify_asset(manifest)


def targets() -> list[Path]:
    selected = {path.resolve() for path in EXACT_DIRECTORIES if path.is_dir()}
    if QUALITY_ROOT.is_dir():
        for path in QUALITY_ROOT.iterdir():
            if path.is_dir() and path.name.startswith(QUALITY_PREFIXES):
                selected.add(path.resolve())
    return sorted(selected, key=lambda value: str(value).lower())


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--apply",
        action="store_true",
        help="delete the reviewed closed allow-list; default is dry-run",
    )
    args = parser.parse_args()
    verify_prerequisites()

    rows = []
    for candidate in targets():
        safe = assert_safe_target(candidate)
        file_count, byte_count = directory_stats(safe)
        rows.append(
            {
                "path": str(safe.relative_to(PROJECT_ROOT)).replace("\\", "/"),
                "files": file_count,
                "logical_bytes": byte_count,
            }
        )

    before_free = shutil.disk_usage(PROJECT_ROOT).free
    if args.apply:
        for row in rows:
            target = assert_safe_target(PROJECT_ROOT / str(row["path"]))
            shutil.rmtree(target)
    after_free = shutil.disk_usage(PROJECT_ROOT).free

    receipt = {
        "schema": "cnime-retired-assets-cleanup-v1",
        "created_at_utc": utc_now(),
        "mode": "apply" if args.apply else "dry-run",
        "artifact_root": str(LEGACY_ROOT),
        "target_count": len(rows),
        "file_count": sum(int(row["files"]) for row in rows),
        "logical_bytes": sum(int(row["logical_bytes"]) for row in rows),
        "disk_free_bytes_before": before_free,
        "disk_free_bytes_after": after_free,
        "disk_free_bytes_delta": after_free - before_free,
        "recovery": (
            "adopted assets and raw sources are in data-local; removed "
            "experiment payloads are reproducible, not directly recoverable"
        ),
        "targets": rows,
    }
    print(json.dumps(receipt, ensure_ascii=False, indent=2))
    if args.apply:
        receipt_dir = DATA_ROOT / "evidence" / "cleanup"
        receipt_dir.mkdir(parents=True, exist_ok=True)
        stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
        (receipt_dir / f"pre-r13-{stamp}.json").write_text(
            json.dumps(receipt, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
