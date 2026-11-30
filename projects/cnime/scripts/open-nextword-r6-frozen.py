#!/usr/bin/env python3
"""Open the sealed R6 set once into a locked evaluation-session copy."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.r6_frozen import authorize_frozen_read, sha256_file


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--frozen-manifest", type=Path, required=True)
    parser.add_argument("--gate", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--receipt", type=Path, required=True)
    args = parser.parse_args()
    consumed = args.gate.with_suffix(args.gate.suffix + ".consumed")
    temporary = args.out.with_suffix(args.out.suffix + ".opening")
    if consumed.exists():
        parser.error(f"one-shot frozen gate is already consumed: {consumed}")
    for output in (args.out, args.receipt, temporary):
        if output.exists():
            parser.error(f"one-shot frozen output already exists: {output}")

    manifest = authorize_frozen_read(args.frozen_manifest, args.gate)
    cases_path = Path(str(manifest["cases"]["path"]))
    args.out.parent.mkdir(parents=True, exist_ok=True)
    count = 0
    domains: dict[str, int] = {}
    with cases_path.open(encoding="utf-8") as source, temporary.open(
        "w", encoding="utf-8", newline="\n"
    ) as sink:
        for line_number, raw in enumerate(source, 1):
            case = json.loads(raw)
            if case.get("split") != "r6-frozen":
                raise ValueError(
                    f"{cases_path}:{line_number}: invalid frozen split"
                )
            domain = str(case["domain"])
            domains[domain] = domains.get(domain, 0) + 1
            sink.write(
                json.dumps(
                    case,
                    ensure_ascii=False,
                    separators=(",", ":"),
                )
                + "\n"
            )
            count += 1
    if count != int(manifest["cases"]["count"]):
        raise ValueError("R6 frozen case count changed after sealing")
    temporary.replace(args.out)
    receipt = {
        "schema": "cnime-nextword-r6-frozen-open-receipt-v1",
        "milestone": "M0.8/Q1.5-R6-05",
        "evaluation_session": "aligned-r4-vs-r6",
        "opened_once": True,
        "opened_after_validation_resource_and_generation_gates": True,
        "used_for_selection": False,
        "frozen_manifest_sha256": sha256_file(args.frozen_manifest),
        "gate_sha256": sha256_file(args.gate),
        "cases": count,
        "domains": dict(sorted(domains.items())),
        "source_family_independent": not bool(
            manifest["same_source_family_as_r5"]
        ),
        "opened_cases": {
            "path": str(args.out.resolve()),
            "bytes": args.out.stat().st_size,
            "sha256": sha256_file(args.out),
        },
    }
    args.receipt.write_text(
        json.dumps(receipt, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    consumed.write_text(
        json.dumps(
            {
                "schema": "cnime-nextword-r6-frozen-gate-consumed-v1",
                "receipt_sha256": sha256_file(args.receipt),
                "opened_cases_sha256": sha256_file(args.out),
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    print(json.dumps(receipt, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
