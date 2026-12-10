"""Independent context-aware pronunciation review; never reads decoder predictions."""
from __future__ import annotations

import argparse
import hashlib
import json
import re
from pathlib import Path

from cnime_train.g2pw_onnx import G2PWOnnx


def sha(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frozen", type=Path, required=True)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    manifest = json.loads((args.frozen / "manifest.json").read_text(encoding="utf-8"))
    args.out.mkdir(parents=True, exist_ok=False)
    model = G2PWOnnx(args.model, args.model / "vocab.txt", threads=2)
    changes = []
    outputs = {}
    coverage = {"target_characters": 0, "resolved_characters": 0, "accepted_changes": 0}
    for split in ("calibration", "acceptance"):
        source = args.frozen / f"{split}.jsonl"
        if sha(source) != manifest["outputs"][split]["sha256"]:
            raise ValueError("frozen source mismatch")
        cases = [json.loads(line) for line in source.read_text(encoding="utf-8").splitlines()]
        for offset in range(0, len(cases), 32):
            batch = cases[offset:offset+32]
            contexts = [case["context"][-32:] for case in batch]
            texts = [context + case["target"] for context, case in zip(contexts, batch)]
            positions = [range(len(context), len(text)) for context, text in zip(contexts, texts)]
            readings = model.convert(texts, batch_size=32, query_positions=positions)
            with (args.out / "g2pw-raw.jsonl").open("a", encoding="utf-8") as raw_stream:
                for case, context, reading in zip(batch, contexts, readings):
                    raw_stream.write(json.dumps({"case_id": case["case_id"], "split": split,
                        "pinyin_with_tones": reading.pinyin[len(context):],
                        "confidence": reading.confidence[len(context):]}, ensure_ascii=False) + "\n")
            for case, context, reading in zip(batch, contexts, readings):
                old = case["pinyin"].split()
                new = old.copy()
                decisions = []
                for i, (syllable, confidence) in enumerate(zip(reading.pinyin[len(context):], reading.confidence[len(context):])):
                    coverage["target_characters"] += 1
                    if syllable is None:
                        continue
                    syllable = syllable.lower().replace("ü", "v").replace("u:", "v")
                    syllable = re.sub(r"[1-5]$", "", syllable)
                    if re.fullmatch("[a-z]+", syllable):
                        coverage["resolved_characters"] += 1
                    if syllable != old[i] and re.fullmatch("[a-z]+", syllable):
                        accepted = confidence is not None and confidence >= 0.95
                        decisions.append({"offset": i, "character": case["target"][i], "original": old[i],
                                          "proposed": syllable, "confidence": confidence, "accepted": accepted})
                        if accepted:
                            new[i] = syllable
                            coverage["accepted_changes"] += 1
                case["pinyin_original"] = case["pinyin"]
                case["pinyin"] = " ".join(new)
                case["raw_pinyin"] = "".join(new)
                case["pronunciation_review"] = decisions
                case["over_decode_limit"] = len(case["raw_pinyin"]) > 64
                if decisions:
                    changes.append({"case_id": case["case_id"], "split": split, "target": case["target"], "decisions": decisions})
            print(f"pinyin reviewed {split} {min(offset+32,len(cases))}/{len(cases)}", flush=True)
        destination = args.out / f"{split}.jsonl"
        with destination.open("x", encoding="utf-8") as stream:
            for case in cases:
                stream.write(json.dumps(case, ensure_ascii=False) + "\n")
        outputs[split] = {**manifest["outputs"][split], "sha256": sha(destination),
                          "over_decode_limit": sum(case["over_decode_limit"] for case in cases)}
    manifest.update({"outputs": outputs, "parent_manifest_sha256": sha(args.frozen / "manifest.json"),
                     "pronunciation_review": "G2PW with source left context, target positions only; >=0.95 disagreements replace pypinyin; no decoder outputs read; lower confidence retained for manual review",
                     "g2pw_model_sha256": sha(args.model / "g2pw.onnx")})
    manifest["pronunciation_coverage"] = coverage
    (args.out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    (args.out / "pronunciation-review.json").write_text(json.dumps(changes, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"cases_with_disagreement": len(changes), "coverage": coverage, "outputs": outputs}), flush=True)


if __name__ == "__main__":
    main()
