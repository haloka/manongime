"""Attach a trained pronoun agreement section to a version-2 CNIMECL2 model (writes version 3).

The section comes from train-pronoun-agreement.py; the n-gram tables and the association section
are copied unchanged, so every language and association score stays identical.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.primary_language import PrimaryLanguageModel, attach_pronoun


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True, help="version-2 primary-language.bin")
    parser.add_argument("--section", type=Path, required=True, help="pronoun-agreement.section")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    section = args.section.read_bytes()
    data = attach_pronoun(args.model.read_bytes(), section)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("xb") as output:
        output.write(data)
    loaded = PrimaryLanguageModel(args.out)
    if loaded.pronoun is None or loaded.pronoun.end != len(data):
        raise ValueError("pronoun section round trip failed")
    report = {"schema": "cnime-primary-language-package-v1", "model": str(args.model.resolve()),
              "model_sha256": digest(args.model), "pronoun_section": str(args.section.resolve()),
              "pronoun_section_sha256": hashlib.sha256(section).hexdigest(),
              "pronoun_features": len(loaded.pronoun.keys), "out": str(args.out.resolve()),
              "out_bytes": args.out.stat().st_size, "out_sha256": digest(args.out)}
    args.out.with_suffix(".json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    main()
