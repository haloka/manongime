#!/usr/bin/env python3
"""Initialize, import, verify and promote CNIME data assets."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.asset_pipeline import (
    KINDS,
    import_asset,
    initialize_layout,
    promote_asset,
    resolve_data_root,
    verify_asset,
)


def metadata(value: str | None) -> dict[str, object]:
    if value is None:
        return {}
    parsed = json.loads(value)
    if not isinstance(parsed, dict):
        raise ValueError("--metadata-json must contain an object")
    return parsed


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("init")

    importing = commands.add_parser("import")
    importing.add_argument("--kind", choices=sorted(KINDS), required=True)
    importing.add_argument("--asset-id", required=True)
    importing.add_argument("--version", required=True)
    importing.add_argument("--input", type=Path, action="append")
    importing.add_argument(
        "--input-dir",
        type=Path,
        help="recursively import one directory while preserving relative paths",
    )
    importing.add_argument(
        "--storage-mode", choices=("copy", "hardlink"), default="copy"
    )
    importing.add_argument("--metadata-json")

    verifying = commands.add_parser("verify")
    verifying.add_argument("--manifest", type=Path, required=True)

    promoting = commands.add_parser("promote")
    promoting.add_argument("--channel", required=True)
    promoting.add_argument("--manifest", type=Path, required=True)
    promoting.add_argument("--allow-research-only", action="store_true")
    args = parser.parse_args()
    root = resolve_data_root(args.root)
    if args.command == "init":
        result = initialize_layout(root)
    elif args.command == "import":
        inputs = list(args.input or [])
        input_root = None
        if args.input_dir is not None:
            input_root = args.input_dir.resolve(strict=True)
            inputs.extend(
                sorted(
                    (path for path in input_root.rglob("*") if path.is_file()),
                    key=lambda path: path.relative_to(input_root).as_posix(),
                )
            )
        if not inputs:
            parser.error("import requires at least one --input or --input-dir")
        result = import_asset(
            root,
            kind=args.kind,
            asset_id=args.asset_id,
            version=args.version,
            inputs=inputs,
            input_root=input_root,
            metadata=metadata(args.metadata_json),
            storage_mode=args.storage_mode,
        )
    elif args.command == "verify":
        result = verify_asset(args.manifest)
    else:
        result = promote_asset(
            root,
            channel=args.channel,
            manifest_path=args.manifest,
            allow_research_only=args.allow_research_only,
        )
    print(json.dumps(result, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
