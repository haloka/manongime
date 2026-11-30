#!/usr/bin/env python3
"""Copy compact final evidence before pruning rebuildable local artifacts."""

from __future__ import annotations

import argparse
import json
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.asset_pipeline import resolve_data_root, sha256_file


FINAL_NAMES = {
    "closure.json",
    "selection.json",
    "receipt.json",
    "seal.manifest.json",
    "result.json",
    "summary.json",
    "metrics.json",
    "training-manifest.json",
    "corpus-audit.json",
    "source-manifest.json",
}
EXCLUDED_PARTS = {
    "_vendor-work",
    "sandbox",
    "link-check-target",
    "link-check-target2",
    "link-check-target3",
    "node_modules",
}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--artifacts", type=Path, default=ROOT / "artifacts")
    parser.add_argument("--root", type=Path)
    parser.add_argument("--archive-id", default="pre-r13-20260730")
    parser.add_argument("--maximum-file-bytes", type=int, default=10 * 1024 * 1024)
    args = parser.parse_args()
    artifacts = args.artifacts.resolve(strict=True)
    data_root = resolve_data_root(args.root)
    output = data_root / "evidence" / "legacy-final" / args.archive_id
    if output.exists():
        parser.error(f"archive already exists: {output}")
    files_root = output / "files"
    inventory = []
    for source in sorted(artifacts.rglob("*")):
        if (
            not source.is_file()
            or source.name not in FINAL_NAMES
            or source.stat().st_size > args.maximum_file_bytes
            or any(part in EXCLUDED_PARTS for part in source.parts)
        ):
            continue
        relative = source.relative_to(artifacts)
        target = files_root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target)
        inventory.append(
            {
                "path": relative.as_posix(),
                "bytes": source.stat().st_size,
                "sha256": sha256_file(source),
            }
        )
    if not inventory:
        raise ValueError("no final evidence was selected")
    manifest = {
        "schema": "cnime-final-evidence-archive-v1",
        "created_at_utc": datetime.now(timezone.utc).isoformat(),
        "source_root": str(artifacts),
        "archive_id": args.archive_id,
        "files": inventory,
        "file_count": len(inventory),
        "bytes": sum(int(row["bytes"]) for row in inventory),
        "purpose": "compact evidence only; large candidate and training streams are rebuildable",
    }
    (output / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(manifest, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
