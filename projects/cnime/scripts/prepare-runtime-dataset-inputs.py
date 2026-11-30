"""Freeze book-disjoint and domain-balanced inputs before collecting any candidates."""
from __future__ import annotations
import argparse
import collections
import hashlib
import heapq
import importlib.metadata
import json
from pathlib import Path
import re

HAN = re.compile(r"^[\u3400-\u4dbf\u4e00-\u9fff]+$")


def read_rows(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8-sig").splitlines() if line.strip()]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frozen", type=Path, required=True)
    parser.add_argument("--general-root", type=Path, required=True)
    parser.add_argument("--general-validation", type=Path, required=True)
    parser.add_argument("--general-test", type=Path, required=True)
    parser.add_argument("--reported", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--per-domain", type=int, default=500)
    parser.add_argument("--validation-count", type=int, default=500)
    parser.add_argument("--test-count", type=int, default=1000)
    args = parser.parse_args()
    calibration = read_rows(args.frozen / "calibration.jsonl")
    acceptance = read_rows(args.frozen / "acceptance.jsonl")
    books = sorted({row["book_id"] for row in calibration}, key=lambda value: hashlib.sha256(("runtime-books-v1|" + value).encode()).digest())
    validation_books = set(books[:max(2, len(books) // 5)])
    acceptance_books = {row["book_id"] for row in acceptance}
    if set(books) & acceptance_books:
        raise ValueError("frozen calibration and acceptance books overlap")
    rows = []
    for item in calibration:
        split = "validation" if item["book_id"] in validation_books else "train"
        rows.append({"case_id": "novel-" + item["case_id"], "split": split,
                     "source_group": "book-" + item["book_id"], "source_class": "local-private", "source_kind": "book",
                     "book_id": item["book_id"], "context": item["context"], "target": item["target"],
                     "pinyin": item["pinyin"], "raw_pinyin": item["raw_pinyin"], "label_status": item["label_status"]})
    for path, split, count in [(args.general_validation, "validation", args.validation_count), (args.general_test, "test", args.test_count)]:
        source = sorted(read_rows(path), key=lambda row: hashlib.sha256(("runtime-general-eval-v1|" + row["case_id"]).encode()).digest())[:count]
        for item in source:
            rows.append({"case_id": f"general-{split}-{item['case_id']}", "split": split,
                         "source_group": f"general-{split}", "source_class": item["source_class"], "source_kind": "general-corpus",
                         "context": item["context"], "target": item["target"], "pinyin": item["pinyin"],
                         "raw_pinyin": "".join(item["pinyin"].split()), "label_status": "existing-frozen-label"})
    heldout = {row["target"] for row in acceptance}
    heldout.update(row["target"] for row in rows if row["split"] != "train")
    heldout.update(row["target"] for row in read_rows(args.reported))
    rows = [row for row in rows if row["split"] != "train" or row["target"] not in heldout]
    metadata_path = args.general_root / "files/tokenized-corpus.json"
    metadata = json.loads(metadata_path.read_text(encoding="utf-8-sig"))["splits"]["train"]
    sources = metadata["sources"]
    pools = {source["domain"]: [] for source in sources}
    digest = hashlib.sha256()
    source_index, source_end = 0, sources[0]["lines"]
    tokens_path = args.general_root / "files/train.tokens.txt"
    for line_number, raw_line in enumerate(tokens_path.open("rb"), 1):
        digest.update(raw_line)
        while line_number > source_end:
            source_index += 1
            source_end += sources[source_index]["lines"]
        domain = sources[source_index]["domain"]
        priority_bytes = hashlib.sha256(b"runtime-general-train-v1|" + raw_line).digest()
        priority = int.from_bytes(priority_bytes, "big")
        pool = pools[domain]
        if len(pool) >= args.per_domain and -priority <= pool[0][0]:
            continue
        tokens = raw_line.decode("utf-8").strip().split()
        if not tokens:
            continue
        start = priority_bytes[0] % len(tokens)
        selected, length = [], 0
        for token in tokens[start:]:
            if not HAN.fullmatch(token) or length + len(token) > 16:
                break
            selected.append(token)
            length += len(token)
            if length >= 7:
                break
        target = "".join(selected)
        if length < 7 or target in heldout:
            continue
        context = "".join(tokens[:start])[-128:]
        entry = (-priority, line_number, target, context)
        if len(pool) < args.per_domain:
            heapq.heappush(pool, entry)
        else:
            heapq.heapreplace(pool, entry)
    if digest.hexdigest() != metadata["sha256"] or line_number != metadata["sentences"]:
        raise ValueError("general train snapshot hash or line count mismatch")
    from pypinyin import lazy_pinyin, Style
    for domain, pool in pools.items():
        for _, line_number, target, context in sorted(pool, reverse=True):
            pinyin = lazy_pinyin(target, style=Style.NORMAL, errors="default")
            raw = "".join(pinyin)
            label_status = "automatic-pypinyin-not-candidate-corrected" if raw.isascii() and raw.isalpha() else "unrepresentable-pronunciation"
            rows.append({"case_id": f"general-train-{domain}-{line_number}", "split": "train",
                         "source_group": "general-train-" + domain, "source_kind": "general-corpus",
                         "source_class": "local-private", "source_line": line_number, "context": context,
                         "target": target, "pinyin": " ".join(pinyin), "raw_pinyin": raw,
                         "label_status": label_status})
    args.out.mkdir(parents=True, exist_ok=False)
    (args.out / "inputs.jsonl").write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows), encoding="utf-8")
    manifest = {"schema": "cnime-runtime-input-freeze-v1", "counts": dict(collections.Counter(row["split"] for row in rows)),
                "training_book_ids": sorted(set(books) - validation_books), "validation_book_ids": sorted(validation_books),
                "reserved_acceptance_book_ids": sorted(acceptance_books), "acceptance_used_only_for_deduplication": True,
                "general_training_domains": {domain: len(pool) for domain, pool in pools.items()},
                "general_train_sha256": digest.hexdigest(), "pinyin_version": importlib.metadata.version("pypinyin"),
                "sampled_before_decoding": True, "full_ime_acceptance_passed": False,
                "historical_model_exposure": "prior installed models used all 46 books; new model training excludes reserved acceptance books"}
    (args.out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({key: manifest[key] for key in ("counts", "general_training_domains")}), flush=True)


if __name__ == "__main__":
    main()
