"""Adjudicate cached G2PW labels using standard phrase/character readings, without predictions."""
from __future__ import annotations
import argparse
import hashlib
import json
import re
from pathlib import Path
from pypinyin import Style, pinyin
from pypinyin.phrases_dict import phrases_dict


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def normalize(value):
    if value is None:
        return None
    value = re.sub(r"[1-5]$", "", value.lower().replace("ü", "v").replace("u:", "v"))
    # Full-spelling aliases for syllabic nasals, not word-specific replacements.
    return {"n": "en", "ng": "eng"}.get(value, value)


def adjudicate(case, raw):
    target = case["target"]
    original = case["pinyin"].split()
    values = list(map(normalize, original))
    if len(values) != len(target) or len(raw["pinyin_with_tones"]) != len(target):
        raise ValueError("pronunciation alignment mismatch")
    protected = set()
    for start in range(len(target)):
        for end in range(start + 2, min(len(target), start + 8) + 1):
            if target[start:end] in phrases_dict:
                protected.update(range(start, end))
    decisions = []
    for index, (tone, confidence) in enumerate(zip(raw["pinyin_with_tones"], raw["confidence"])):
        proposed = normalize(tone)
        if proposed is None or proposed == values[index]:
            continue
        allowed = {normalize(reading) for reading in pinyin(target[index], style=Style.NORMAL, heteronym=True)[0]}
        reason = "accepted"
        if proposed not in allowed:
            reason = "outside-standard-character-readings"
        elif index in protected:
            reason = "preserve-standard-phrase-reading"
        elif confidence is None or confidence < 0.95:
            reason = "low-confidence"
        decisions.append({"offset": index, "character": target[index], "original": values[index],
                          "proposed": proposed, "confidence": confidence, "decision": reason})
        if reason == "accepted":
            values[index] = proposed
    return {**case, "pinyin_original": case["pinyin"], "pinyin": " ".join(values),
            "raw_pinyin": "".join(values), "pronunciation_review": decisions,
            "over_decode_limit": len("".join(values)) > 64}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frozen", type=Path, required=True)
    parser.add_argument("--raw", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    raw_rows = [json.loads(line) for line in args.raw.read_text(encoding="utf-8").splitlines()]
    by_id = {row["case_id"]: row for row in raw_rows}
    if len(by_id) != len(raw_rows):
        raise ValueError("duplicate pronunciation rows")
    manifest = json.loads((args.frozen / "manifest.json").read_text(encoding="utf-8"))
    args.out.mkdir(parents=True, exist_ok=False)
    review = []
    outputs = {}
    seen = set()
    for split in ("calibration", "acceptance"):
        source = args.frozen / f"{split}.jsonl"
        if sha(source) != manifest["outputs"][split]["sha256"]:
            raise ValueError("source hash mismatch")
        cases = [json.loads(line) for line in source.read_text(encoding="utf-8").splitlines()]
        rows = [adjudicate(case, by_id[case["case_id"]]) for case in cases]
        seen.update(case["case_id"] for case in cases)
        output = args.out / f"{split}.jsonl"
        output.write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows), encoding="utf-8")
        outputs[split] = {**manifest["outputs"][split], "sha256": sha(output),
                          "over_decode_limit": sum(row["over_decode_limit"] for row in rows),
                          "changed_pinyin": sum(row["pinyin"] != row["pinyin_original"] for row in rows)}
        review.extend({"case_id": row["case_id"], "split": split, "target": row["target"],
                       "pinyin": row["pinyin"], "decisions": row["pronunciation_review"]}
                      for row in rows if row["pronunciation_review"] or row["pinyin"] != row["pinyin_original"])
    if set(by_id) != seen:
        raise ValueError("pronunciation set does not match frozen cases")
    manifest.update({"outputs": outputs, "parent_manifest_sha256": sha(args.frozen / "manifest.json"),
        "raw_pronunciation_sha256": sha(args.raw),
        "pronunciation_review": "Tone stripping and syllabic-nasal full spelling; accept G2PW >=0.95 only within standard character readings and outside known multi-character phrase anchors. All disagreements retained. No candidate outputs read; no cases removed."})
    (args.out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    (args.out / "pronunciation-review.json").write_text(json.dumps(review, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(outputs, ensure_ascii=False))


if __name__ == "__main__":
    main()
