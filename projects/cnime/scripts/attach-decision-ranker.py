"""Attach trained decision rankers to a version-3 CNIMECL2 model (writes version 4; docs/111).

Each ranker.json comes from `train-decision-ranker.py` (`features`, `margin`, optional `word_margin`
for homophone word lists, and logit `weights`/`bias` or the LightGBM `trees` dump); --word-margin
MODE=VALUE overrides a model's word-list margin; the n-gram tables, association and pronoun sections are copied
unchanged, so every other score stays identical. `check-decision-ranker-parity.py` then compares
the section's scores with the trained model and with the Host's traced scores.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.decision_ranker import RankerSection, encode_section, feature_blocks
from cnime_train.primary_language import PrimaryLanguageModel, attach_ranker


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True, help="version-3 primary-language.bin")
    parser.add_argument("--base", type=Path, help="ranker.json of the base mode")
    parser.add_argument("--enhanced", type=Path, help="ranker.json of the enhanced mode")
    parser.add_argument("--word-margin", nargs="*", default=[], help="MODE=VALUE (mode base or enh)")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    word_margins = {mode: float(value) for mode, value in (item.split("=", 1) for item in args.word_margin)}
    models = []
    for mode, path in (("base", args.base), ("enh", args.enhanced)):
        if path is None:
            continue
        stored = json.loads(path.read_text(encoding="utf-8"))
        feature_blocks(stored["features"])  # FEATURES followed by whole blocks, or ValueError
        if mode in word_margins:
            stored["word_margin"] = word_margins[mode]
        models.append({"mode": mode, **stored})
    if not models:
        raise ValueError("no ranker given")
    section = encode_section(models)
    data = attach_ranker(args.model.read_bytes(), section)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("xb") as output:
        output.write(data)
    loaded = PrimaryLanguageModel(args.out)
    if loaded.ranker is None or loaded.ranker.end != len(data):
        raise ValueError("decision ranker section round trip failed")
    summary = {}
    for model in models:
        read = loaded.ranker.models[model["mode"]]
        summary[model["mode"]] = {"kind": read["kind"], "margin": read["margin"], "word_margin": read["word_margin"],
                                  "trees": len(read["trees"]) if read["kind"] == "trees" else None}
    report = {"schema": "cnime-primary-language-package-v1", "model": str(args.model.resolve()),
              "model_sha256": digest(args.model),
              "rankers": {m["mode"]: {"path": str((args.base if m["mode"] == "base" else args.enhanced).resolve()),
                                      "sha256": digest(args.base if m["mode"] == "base" else args.enhanced)}
                          for m in models},
              "ranker_section_sha256": hashlib.sha256(section).hexdigest(), "ranker_section_bytes": len(section),
              "models": summary, "out": str(args.out.resolve()), "out_bytes": args.out.stat().st_size,
              "out_sha256": digest(args.out)}
    args.out.with_suffix(".json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    main()
