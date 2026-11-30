"""Cross-check source pronunciations before decoding. No candidate output is read."""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import sys

os.environ["HF_HUB_OFFLINE"] = "1"
os.environ["TRANSFORMERS_OFFLINE"] = "1"
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))


def normalize(value):
    if value is None:
        return None
    value = re.sub(r"[1-5]$", "", value.lower().replace("ü", "v").replace("u:", "v"))
    return {"n": "en", "ng": "eng"}.get(value, value)


def sha(path):
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(chunk)
    return result.hexdigest()


def label_identity(case):
    content = json.dumps({key: case.get(key) for key in ("case_id", "target", "context", "pronunciation_text",
                         "pronunciation_target_offset", "raw_pinyin", "raw_input_protected")}, ensure_ascii=False, sort_keys=True)
    return hashlib.sha256(content.encode()).hexdigest()


def main():
    from pypinyin import Style, lazy_pinyin, pinyin
    from cnime_train.g2pw_onnx import G2PWOnnx
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir()
    cases = [json.loads(line) for line in args.source.read_text(encoding="utf-8-sig").splitlines()]
    model = G2PWOnnx(args.model, args.model / "vocab.txt", threads=2)
    rows = []
    for start in range(0, len(cases), 24):
        batch = cases[start:start + 24]
        texts, positions, offsets = [], [], []
        for case in batch:
            prefix = case.get("context", "")[-32:]
            text = case.get("pronunciation_text", prefix + case["target"])
            offset = case.get("pronunciation_target_offset", len(prefix))
            if text[offset:offset + len(case["target"])] != case["target"]:
                raise ValueError("source target alignment changed")
            texts.append(text)
            offsets.append(offset)
            positions.append(range(offset, offset + len(case["target"])))
        readings = model.convert(texts, batch_size=24, query_positions=positions)
        for case, text, offset, reading in zip(batch, texts, offsets, readings):
            # Character-aligned placeholders preserve offsets through ASCII and punctuation.
            dictionary = lazy_pinyin(text, style=Style.NORMAL, errors=lambda value: list(value))
            if len(dictionary) != len(text):
                raise ValueError("dictionary pronunciation alignment changed")
            dictionary = [normalize(value) for value in dictionary[offset:offset + len(case["target"])]]
            neural = [normalize(value) for value in reading.pinyin[offset:offset + len(case["target"])]]
            confidences = list(reading.confidence[offset:offset + len(case["target"])] )
            issues, polyphones = [], []
            authored = case.get("author_pinyin", dictionary)
            if len(authored) != len(case["target"]):
                raise ValueError("assistant-authored reading alignment changed")
            for index, char in enumerate(case["target"]):
                allowed = sorted({normalize(value) for value in pinyin(char, style=Style.NORMAL, heteronym=True)[0]})
                if len(allowed) > 1:
                    polyphones.append({"offset": index, "character": char, "allowed": allowed})
                if (dictionary[index] != neural[index] or neural[index] not in allowed
                        or authored[index] != dictionary[index] or authored[index] not in allowed
                        or (len(allowed) > 1 and (confidences[index] is None or confidences[index] < 0.95))):
                    issues.append({"offset": index, "character": char, "dictionary": dictionary[index],
                                   "neural": neural[index], "authored": authored[index],
                                   "confidence": confidences[index], "allowed": allowed})
            rows.append({**case, "label_identity": label_identity(case), "dictionary_pinyin": dictionary,
                         "g2pw_pinyin": neural, "g2pw_confidence": confidences, "polyphones": polyphones,
                         "pronunciation_issues": issues, "pronunciation_status": "needs-review" if issues else "cross-checked"})
        print(f"pronunciation checked={min(start+24,len(cases))}/{len(cases)}", flush=True)
    for name, subset in (("proposals.jsonl", rows), ("review-queue.jsonl", [row for row in rows if row["pronunciation_issues"]])):
        with (args.out / name).open("x", encoding="utf-8") as stream:
            for row in subset:
                stream.write(json.dumps(row, ensure_ascii=False) + "\n")
    manifest = {"schema": "cnime-blind-pronunciation-review-v1", "source_sha256": sha(args.source),
                "g2pw_model_sha256": sha(args.model / "g2pw.onnx"), "proposals_sha256": sha(args.out / "proposals.jsonl"),
                "counts": dict(Counter(row["pronunciation_status"] for row in rows)), "decoder_outputs_read": False,
                "scope": "Context on both sides for pronunciation labeling only; IME receives left context only.",
                "caveat": "Model agreement and confidence are not proof of correct pronunciation; all polyphones remain listed."}
    (args.out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(manifest, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
