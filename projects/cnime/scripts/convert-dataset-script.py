"""Derive a Simplified-script copy of a local text dataset (line-aligned, OpenCC T2s).

The copy is a new data-local dataset version. Output line N is the conversion of source line N,
so trainers keep computing train/validation/test buckets from the SOURCE text and read text from
this copy; converting first and re-splitting would move sentences across held-out buckets.
"""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
TOOL = ROOT / "target/release/cnime-script-convert.exe"


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def count_lines(path: Path) -> int:
    with path.open("rb") as stream:
        return sum(1 for _ in stream)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True, help="source dataset version directory (with manifest.json)")
    parser.add_argument("--asset-id", required=True)
    parser.add_argument("--file", action="append", required=True, help="manifest path of a text file to convert")
    args = parser.parse_args()
    source = json.loads((args.source / "manifest.json").read_text(encoding="utf-8-sig"))
    files = {entry["path"]: entry for entry in source["files"]}
    staging = ROOT / "data-local/datasets" / args.asset_id / ".staging"
    staging.mkdir(parents=True, exist_ok=False)
    converted, audit = [], {}
    for name in args.file:
        entry = files[name]
        source_path = args.source / name
        if digest(source_path) != entry["sha256"].lower():
            raise ValueError(f"source file changed: {name}")
        target = staging / name
        target.parent.mkdir(parents=True, exist_ok=True)
        result = subprocess.run([str(TOOL), str(source_path), str(target)], capture_output=True, text=True, check=True)
        stats = dict(re.findall(r"(\w+)=(\d+)", result.stderr))
        lines = count_lines(source_path)
        if int(stats["lines"]) != lines or count_lines(target) != lines:
            raise ValueError(f"line count changed: {name}")
        audit[name] = {"lines": lines, "changed_lines": int(stats["changed"])}
        converted.append({"path": name, "bytes": target.stat().st_size, "sha256": digest(target), "storage": "file"})
    content_id = hashlib.sha256("".join(f"{f['path']}:{f['sha256']}\n" for f in converted).encode()).hexdigest().upper()
    version_dir = ROOT / "data-local/datasets" / args.asset_id / content_id
    if version_dir.exists():
        raise FileExistsError(version_dir)
    staging.rename(version_dir)
    metadata = dict(source.get("metadata") or {})
    metadata.update({
        "role": f"{metadata.get('role', 'dataset')}-simplified-script",
        "script_normalization": {
            "tool": "tools/cnime-script-convert (OpenCC T2s, ferrous-opencc =0.4.0; same configuration as the TIP model context)",
            "tool_sha256": digest(TOOL),
            "line_aligned": True,
            "split_rule": "compute buckets from the source line, read text from this line",
            "derived_from": {"asset_id": source["asset_id"], "content_id": source["content_id"],
                             "files": {name: files[name]["sha256"] for name in args.file}},
            "audit": audit,
        },
    })
    manifest = {"schema": "cnime-data-asset-v1", "kind": source.get("kind", "dataset"), "asset_id": args.asset_id,
                "version": f"{source.get('version', 'v1')}-t2s", "content_id": content_id,
                "created_at_utc": datetime.now(timezone.utc).isoformat(), "metadata": metadata, "files": converted}
    (version_dir / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"asset_id": args.asset_id, "content_id": content_id, "audit": audit,
                      "files": {f["path"]: f["sha256"] for f in converted}}, ensure_ascii=False))


if __name__ == "__main__":
    main()
