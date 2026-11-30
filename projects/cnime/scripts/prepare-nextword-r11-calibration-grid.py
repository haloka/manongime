#!/usr/bin/env python3
"""Create a validation-only R11 general-residual calibration grid."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path


DEFAULT_SCALES = (
    1.0 / 1024.0,
    1.0 / 512.0,
    1.0 / 256.0,
    1.0 / 128.0,
    1.0 / 64.0,
    1.0 / 32.0,
    1.0 / 16.0,
    1.0 / 8.0,
    1.0 / 4.0,
    1.0 / 2.0,
    1.0,
)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def scale_slug(scale: float) -> str:
    return f"{scale:.9f}".rstrip("0").rstrip(".").replace(".", "p")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--ranker", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--scales", type=float, nargs="*")
    args = parser.parse_args()
    if args.out.exists():
        parser.error(f"--out already exists: {args.out}")
    scales = tuple(args.scales or DEFAULT_SCALES)
    if (
        not scales
        or len(set(scales)) != len(scales)
        or any(not 0.0 < value <= 1.0 for value in scales)
    ):
        parser.error("scales must be unique values in (0, 1]")
    ranker_sha256 = sha256_file(args.ranker)
    args.out.mkdir(parents=True)
    entries = []
    for scale in sorted(scales):
        name = f"scale-{scale_slug(scale)}.json"
        payload = {
            "schema": "cnime-nextword-r11-fusion-calibration-v1",
            "milestone": "M0.8/Q1.5-R11-05",
            "feature_schema": 1,
            "general_residual_scale": scale,
            "bank_query_policy": "unchanged-full-r11-score",
            "ranker_sha256": ranker_sha256,
            "selection_boundary": "existing validation only; no frozen/test read",
        }
        path = args.out / name
        path.write_text(
            json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
        entries.append(
            {
                "path": name,
                "general_residual_scale": scale,
                "bytes": path.stat().st_size,
                "sha256": sha256_file(path),
            }
        )
    manifest = {
        "schema": "cnime-nextword-r11-fusion-calibration-grid-v1",
        "milestone": "M0.8/Q1.5-R11-05",
        "ranker": {
            "path": str(args.ranker.resolve()),
            "bytes": args.ranker.stat().st_size,
            "sha256": ranker_sha256,
        },
        "selection_objective": (
            "maximize validation macro Top-1 versus the existing heuristic "
            "subject to every locked R11 promotion gate; tie prefers the "
            "smaller residual scale"
        ),
        "frozen_test_read": False,
        "entries": entries,
    }
    (args.out / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(manifest, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
