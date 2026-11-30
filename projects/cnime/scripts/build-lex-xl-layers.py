#!/usr/bin/env python3
"""Build deterministic, provenance-preserving LEX-XL source layers."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.lex_xl import build_layers


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--domain-overlay", type=Path, action="append")
    parser.add_argument("--external-overlay", type=Path, action="append")
    parser.add_argument("--tail-weight-scale", type=float, default=0.85)
    args = parser.parse_args()
    result = build_layers(
        args.source,
        args.out,
        domain_overlays=list(args.domain_overlay or []),
        external_overlays=list(args.external_overlay or []),
        tail_weight_scale=args.tail_weight_scale,
    )
    print(json.dumps(result, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
