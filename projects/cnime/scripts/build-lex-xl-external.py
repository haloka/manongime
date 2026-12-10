#!/usr/bin/env python3
"""Build the reviewed Wanxiang + Sogou LEX-XL external overlay."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.external_lexicon import build_external_overlay


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-rime-source", type=Path, required=True)
    parser.add_argument("--wanxiang-root", type=Path, required=True)
    parser.add_argument("--sogou-root", type=Path, required=True)
    parser.add_argument("--sogou-lock", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    result = build_external_overlay(
        args.base_rime_source,
        args.wanxiang_root,
        args.sogou_root,
        args.sogou_lock,
        args.out,
    )
    print(json.dumps(result, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
