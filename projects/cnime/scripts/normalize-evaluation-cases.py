"""Write Simplified-script (v2) copies of evaluation case files.

Targets and contexts are converted with the same OpenCC T2s converter as the training data and the
TIP model context. Case IDs and splits are kept. Automatic pypinyin labels of converted targets are
recomputed from the Simplified text (pypinyin's phrase readings mostly cover Simplified, so labels made
from Traditional text were often wrong, e.g. 樂團 -> le tuan); reviewed labels are kept and only
listed when pypinyin disagrees. Cases whose converted target changes length are dropped and listed.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))
from cnime_train.script_normalization import convert_texts

spec = importlib.util.spec_from_file_location("lab", Path(__file__).with_name("run-language-decision-lab.py"))
lab = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lab)


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pair", nargs=2, action="append", required=True, metavar=("INPUT", "OUTPUT"))
    parser.add_argument("--manifest", type=Path, required=True)
    args = parser.parse_args()
    report = {"schema": "cnime-evaluation-script-normalization-v1",
              "normalization": "OpenCC T2s via tools/cnime-script-convert (same as training data and TIP model context)",
              "labels": "automatic labels of converted targets recomputed from Simplified; reviewed labels kept", "files": []}
    for source, target in args.pair:
        source, target = Path(source), Path(target)
        rows = [json.loads(line) for line in source.read_text(encoding="utf-8-sig").splitlines() if line.strip()]
        targets = convert_texts([row["target"] for row in rows])
        contexts = convert_texts([row.get("context", "") if isinstance(row.get("context"), str) else "" for row in rows])
        kept, dropped, pinyin_review, relabeled = [], [], [], []
        changed_targets = changed_contexts = 0
        for row, new_target, new_context in zip(rows, targets, contexts):
            if len(new_target) != len(row["target"]):
                dropped.append({"case_id": row["case_id"], "target": row["target"], "converted": new_target})
                continue
            out = dict(row)
            if new_target != row["target"]:
                changed_targets += 1
                out["target_source_script"] = row["target"]
                out["target"] = new_target
                fresh = lab.raw_pinyin(new_target)
                if fresh != row["raw_pinyin"]:
                    if "automatic" in str(row.get("label_status", "")) and fresh is not None:
                        out["raw_pinyin_source_script"] = row["raw_pinyin"]
                        out["raw_pinyin"] = fresh
                        if "pinyin" in row:
                            from pypinyin import Style, lazy_pinyin
                            out["pinyin"] = " ".join(lazy_pinyin(new_target, style=Style.NORMAL)).replace("ü", "v")
                        relabeled.append({"case_id": row["case_id"], "target": new_target, "before": row["raw_pinyin"],
                                          "after": fresh})
                    else:
                        pinyin_review.append({"case_id": row["case_id"], "target": new_target, "kept": row["raw_pinyin"],
                                              "pypinyin": fresh})
            if isinstance(row.get("context"), str) and new_context != row["context"]:
                changed_contexts += 1
                out["context_source_script"] = row["context"]
                out["context"] = new_context
            if new_target != row["target"] or (isinstance(row.get("context"), str) and new_context != row["context"]):
                out["script_normalized"] = True
            kept.append(out)
        target.parent.mkdir(parents=True, exist_ok=True)
        with target.open("x", encoding="utf-8") as stream:
            for row in kept:
                stream.write(json.dumps(row, ensure_ascii=False) + "\n")
        entry = {"input": str(source.resolve()), "input_sha256": digest(source), "output": str(target.resolve()),
                 "output_sha256": digest(target), "rows": len(rows), "kept": len(kept), "changed_targets": changed_targets,
                 "changed_contexts": changed_contexts, "dropped_length_change": dropped, "relabeled": relabeled,
                 "pinyin_review": pinyin_review}
        report["files"].append(entry)
        print(f"{target.name:32s} rows {len(rows):5d} targets changed {changed_targets:3d} contexts changed {changed_contexts:3d} "
              f"dropped {len(dropped)} relabeled {len(relabeled)} kept-reviewed {len(pinyin_review)}")
    args.manifest.parent.mkdir(parents=True, exist_ok=True)
    args.manifest.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main()
