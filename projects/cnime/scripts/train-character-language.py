"""Train a pruned 5-gram on a frozen sentence split, with no candidate/test-based tuning."""
from __future__ import annotations

import argparse
from array import array
from collections import Counter
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import sys
import time

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.character_language import HAN, BITS, BOS, EOS, build_order

spec = importlib.util.spec_from_file_location("language_freeze", Path(__file__).with_name("prepare-language-ranking-experiment.py"))
freeze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(freeze)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--freeze", type=Path, required=True)
    parser.add_argument("--recipe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--extra-exclude", type=Path, action="append", default=[])
    args = parser.parse_args()
    manifest = json.loads((args.freeze / "manifest.json").read_text(encoding="utf-8"))
    recipe = json.loads(args.recipe.read_text(encoding="utf-8"))
    inputs = [json.loads(line) for line in (args.freeze / "inputs.jsonl").read_text(encoding="utf-8").splitlines()]
    if freeze.digest_file(args.freeze / "inputs.jsonl") != manifest["inputs_sha256"]:
        raise ValueError("frozen inputs changed")
    excluded = {row["target"] for row in inputs if row["split"] != "train"}
    for path in args.extra_exclude:
        excluded.update(json.loads(line)["target"] for line in path.read_text(encoding="utf-8-sig").splitlines())
    for entry in manifest["excluded_files"]:
        path = Path(entry["path"])
        if freeze.digest_file(path) != entry["sha256"]:
            raise ValueError("reported-case exclusions changed")
        excluded.update(json.loads(line)["target"] for line in path.read_text(encoding="utf-8-sig").splitlines())
    forbidden = re.compile("|".join(re.escape(text) for text in sorted(excluded) if text))
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    frequencies = Counter()
    audit = Counter()
    seen = set()
    training_text = args.out / "training-spans.txt"
    corpus_hash = hashlib.sha256()
    with Path(manifest["corpus"]).open("rb") as source, training_text.open("x", encoding="utf-8") as output:
        for index, raw in enumerate(source, 1):
            corpus_hash.update(raw)
            text = "".join(raw.decode("utf-8").split())
            split, identity = freeze.split_for(text)
            if split != "train":
                audit["heldout_sentence"] += 1
                continue
            if forbidden.search(text):
                audit["heldout_target_span"] += 1
                continue
            if identity in seen:
                audit["duplicate_sentence"] += 1
                continue
            seen.add(identity)
            audit["training_sentence"] += 1
            for span in HAN.findall(text):
                if len(span) < 2:
                    continue
                output.write(span + "\n")
                frequencies.update(span)
                audit["training_characters"] += len(span)
            if index % 250000 == 0:
                print(f"scanned={index} chars={audit['training_characters']}", flush=True)
    if corpus_hash.hexdigest() != manifest["corpus_sha256"]:
        raise ValueError("training corpus changed")
    del seen
    vocabulary = ["<unk>", "<bos>", "<eos>"] + [char for char, _ in sorted(frequencies.items(), key=lambda item: (-item[1], item[0]))[:recipe["vocabulary_size"] - 3]]
    ids = {char: index for index, char in enumerate(vocabulary)}
    (args.out / "vocab.json").write_text(json.dumps(vocabulary, ensure_ascii=False), encoding="utf-8")
    unknown_characters = 0
    with training_text.open(encoding="utf-8") as source, (args.out / "training-ids.bin").open("xb") as output:
        for line in source:
            values = [ids.get(char, 0) for char in line.strip()]
            unknown_characters += values.count(0)
            array("H", [BOS] * 4 + values + [EOS]).tofile(output)
    values = np.memmap(args.out / "training-ids.bin", dtype="<u2", mode="r")
    packed = np.asarray(values, dtype=np.uint64)
    model_bytes = 0
    order_stats = []
    for order in range(1, 6):
        if order > 1:
            packed = (packed[:-1] << np.uint64(BITS)) | values[order - 1:]
        valid = values[order - 1:] >= EOS
        keys, counts = np.unique(packed[valid], return_counts=True)
        if order == 1:
            unigram = np.full(len(vocabulary), 0.1, dtype=np.float64)
            unigram[keys.astype(int)] += counts
            unigram /= unigram.sum()
            np.save(args.out / "unigram.npy", unigram.astype(np.float32))
            retained = len(keys)
        else:
            arrays = build_order(keys, counts, recipe["minimum_counts_by_order"][order - 1])
            for field, result in zip(("keys", "observed", "contexts", "backoff"), arrays):
                np.save(args.out / f"order-{order}-{field}.npy", result)
                model_bytes += result.nbytes
            retained = len(arrays[0])
        order_stats.append({"order": order, "observed_types": len(keys), "retained_types": retained})
        print(json.dumps({**order_stats[-1], "model_bytes": model_bytes, "seconds": time.monotonic() - started}), flush=True)
        del keys, counts
    report = {"schema": "cnime-character-language-training-v1", "corpus_sha256": corpus_hash.hexdigest(),
              "freeze_sha256": freeze.digest_file(args.freeze / "manifest.json"),
              "recipe_sha256": freeze.digest_file(args.recipe), "training_audit": dict(audit),
              "extra_exclusions": [{"path":str(path.resolve()), "sha256":freeze.digest_file(path)} for path in args.extra_exclude],
              "vocabulary_size": len(vocabulary), "unknown_training_characters": unknown_characters,
              "orders": order_stats, "numeric_model_bytes": model_bytes,
              "seconds": time.monotonic() - started, "candidate_targets_injected": False,
              "novels_used": False, "runtime_enabled": False, "test_used_for_selection": False}
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
