"""Attach a trained context-association table to a version-1 CNIMECL2 model (writes version 2)."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.primary_language import PrimaryLanguageModel, attach_association


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--association", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    table = json.loads(args.association.read_text(encoding="utf-8"))
    if table.get("schema") != "cnime-context-association-v1":
        raise ValueError("unexpected association schema")
    entries = {word: [(cue, float(score)) for cue, score in rows] for word, rows in table["entries"].items()}
    data = attach_association(args.model.read_bytes(), entries)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("xb") as output:
        output.write(data)
    loaded = PrimaryLanguageModel(args.out)
    expected = {word for word, rows in entries.items() if any(round(score * 256) > 0 for _, score in rows)}
    if set(loaded.association_table) != expected:
        raise ValueError("association round trip mismatch")
    report = {"schema": "cnime-primary-language-package-v1", "model": str(args.model.resolve()),
              "model_sha256": digest(args.model), "association": str(args.association.resolve()),
              "association_sha256": digest(args.association), "out": str(args.out.resolve()),
              "out_bytes": args.out.stat().st_size, "out_sha256": digest(args.out),
              "targets": len(entries), "features": sum(len(rows) for rows in entries.values())}
    args.out.with_suffix(".json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    main()
