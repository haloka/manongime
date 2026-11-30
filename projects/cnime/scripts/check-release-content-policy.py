#!/usr/bin/env python3
"""Apply the restricted training-text policy to one install set."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.release_content_policy import check_release


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--install-set", required=True, type=Path)
    parser.add_argument("--restricted-source-manifest", required=True, type=Path)
    parser.add_argument(
        "--policy",
        type=Path,
        default=ROOT / "config/restricted-training-output-policy.json",
    )
    parser.add_argument(
        "--attestation",
        type=Path,
        default=ROOT / "config/release-content-attestation.json",
    )
    parser.add_argument(
        "--entity-hashes",
        type=Path,
        default=ROOT / "config/lexicon/restricted-novel-entity-hashes.tsv",
    )
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()

    report = check_release(
        install_root=args.install_set.resolve(strict=True),
        restricted_source_manifest=args.restricted_source_manifest.resolve(
            strict=True
        ),
        policy_path=args.policy.resolve(strict=True),
        attestation_path=args.attestation.resolve(strict=True),
        entity_hash_path=args.entity_hashes.resolve(strict=True),
    )
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0 if report["status"] == "passed" else 2


if __name__ == "__main__":
    raise SystemExit(main())
