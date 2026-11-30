#!/usr/bin/env python3
"""Import locked adopted assets into the canonical CNIME data root."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.asset_pipeline import (
    import_asset,
    initialize_layout,
    resolve_data_root,
    sha256_file,
)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--lock",
        type=Path,
        default=ROOT
        / "experiments/asset-consolidation/active-assets.lock.json",
    )
    parser.add_argument("--root", type=Path)
    args = parser.parse_args()
    lock_path = args.lock.resolve(strict=True)
    lock = json.loads(lock_path.read_text(encoding="utf-8"))
    if lock.get("schema") != "cnime-active-assets-lock-v1":
        parser.error("unsupported active asset lock")
    data_root = resolve_data_root(args.root)
    initialize_layout(data_root)
    outputs = []
    for asset in lock["assets"]:
        paths = []
        for file in asset["files"]:
            path = (ROOT / str(file["path"])).resolve(strict=True)
            if (
                path.stat().st_size != int(file["bytes"])
                or sha256_file(path) != file["sha256"]
            ):
                raise ValueError(f"locked active asset changed: {path}")
            paths.append(path)
        result = import_asset(
            data_root,
            kind=str(asset["kind"]),
            asset_id=str(asset["asset_id"]),
            version=str(asset["version"]),
            inputs=paths,
            metadata=asset["metadata"],
            storage_mode="hardlink",
        )
        outputs.append(
            {
                "kind": result["kind"],
                "asset_id": result["asset_id"],
                "content_id": result["content_id"],
            }
        )
    receipt = {
        "schema": "cnime-active-assets-import-v1",
        "lock": str(lock_path),
        "data_root": str(data_root),
        "assets": outputs,
    }
    (data_root / "active-assets.json").write_text(
        json.dumps(receipt, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(receipt, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
