#!/usr/bin/env python3
"""Run a deterministic G2PW smoke set and write a hashed JSON report."""

from __future__ import annotations

import argparse
import hashlib
import json
import platform
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

from cnime_train.g2pw_onnx import G2PWOnnx


CASES = {
    "银行": ("yin2", "hang2"),
    "行动": ("xing2", "dong4"),
    "音乐": ("yin1", "yue4"),
    "快乐": ("kuai4", "le4"),
    "重庆": ("chong2", "qing4"),
    "重复": ("chong2", "fu4"),
    "长大": ("zhang3", "da4"),
    "长度": ("chang2", "du4"),
}


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest().upper()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--model-dir", required=True, type=Path)
    parser.add_argument("--vocab", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()

    started = time.perf_counter()
    converter = G2PWOnnx(args.model_dir, args.vocab)
    load_ms = (time.perf_counter() - started) * 1000
    inference_started = time.perf_counter()
    predictions = converter.convert(CASES)
    inference_ms = (time.perf_counter() - inference_started) * 1000
    rows = []
    for (text, expected), prediction in zip(CASES.items(), predictions):
        actual = tuple(item for item in prediction.pinyin if item is not None)
        rows.append(
            {
                "text": text,
                "expected": list(expected),
                "actual": list(actual),
                "confidence": list(prediction.confidence),
                "passed": actual == expected,
            }
        )
    report = {
        "schema": "cnime-g2pw-probe-v1",
        "generated_at_utc": datetime.now(timezone.utc).isoformat(),
        "python": sys.version,
        "platform": platform.platform(),
        "model_sha256": sha256(args.model_dir / "g2pw.onnx"),
        "vocab_sha256": sha256(args.vocab),
        "load_ms": round(load_ms, 3),
        "inference_ms": round(inference_ms, 3),
        "passed": all(row["passed"] for row in rows),
        "cases": rows,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if report["passed"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
