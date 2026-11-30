"""Learn POS-sequence probabilities from the general training split; no phrase-specific rules."""
from __future__ import annotations
import argparse
from collections import Counter
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import sys
import time
import numpy as np
import jieba.posseg as posseg

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.character_language import HAN, BITS, BOS, EOS, build_order
spec = importlib.util.spec_from_file_location("freeze", Path(__file__).with_name("prepare-language-ranking-experiment.py"))
freeze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(freeze)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--freeze", type=Path, required=True)
    parser.add_argument("--confirmation", type=Path, required=True)
    parser.add_argument("--recipe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    started = time.monotonic()
    manifest = json.loads((args.freeze / "manifest.json").read_text(encoding="utf-8"))
    excluded = {row["target"] for path in (args.freeze / "inputs.jsonl", args.confirmation / "inputs.jsonl")
                for row in [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()] if row["split"] != "train"}
    for entry in manifest["excluded_files"]:
        excluded.update(json.loads(line)["target"] for line in Path(entry["path"]).read_text(encoding="utf-8-sig").splitlines())
    forbidden = re.compile("|".join(re.escape(text) for text in sorted(excluded) if text))
    args.out.mkdir(parents=True, exist_ok=False)
    posseg.dt.initialize()
    tags = ["<unk>", "<bos>", "<eos>"] + sorted(set(posseg.dt.word_tag_tab.values()) | {"x"})
    tag_ids = {tag: index for index, tag in enumerate(tags)}
    word_tags = {word: tag_ids[tag] for word, tag in posseg.dt.word_tag_tab.items()}
    counts = [Counter() for _ in range(4)]
    audit = Counter()
    digest = hashlib.sha256()
    seen = set()
    with Path(manifest["corpus"]).open("rb") as source:
        for index, raw in enumerate(source, 1):
            digest.update(raw)
            tokens = raw.decode("utf-8").split()
            text = "".join(tokens)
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
            history = [BOS] * 3
            for token in [*tokens, "<end>"]:
                if token == "<num>":
                    tag = tag_ids["m"]
                elif HAN.fullmatch(token):
                    tag = word_tags.get(token, tag_ids["x"])
                else:
                    tag = EOS
                history.append(tag)
                key = 0
                for order in range(1, min(4, len(history)) + 1):
                    key |= history[-order] << (BITS * (order - 1))
                    counts[order - 1][key] += 1
                if tag == EOS:
                    history = [BOS] * 3
                else:
                    audit["tagged_tokens"] += 1
            if index % 250000 == 0:
                print(f"scanned={index} tokens={audit['tagged_tokens']}", flush=True)
    if digest.hexdigest() != manifest["corpus_sha256"]:
        raise ValueError("class training source changed")
    dictionary = Path(posseg.dt.tokenizer.get_dict_file().name)
    (args.out / "tags.json").write_text(json.dumps(tags), encoding="utf-8")
    unigram = np.full(len(tags), 0.1)
    for key, count in counts[0].items():
        unigram[key] += count
    unigram /= unigram.sum()
    np.save(args.out / "unigram.npy", unigram.astype(np.float32))
    for order in range(2, 5):
        items = sorted(counts[order - 1].items())
        arrays = build_order([key for key, _ in items], [count for _, count in items], 1)
        for field, values in zip(("keys", "observed", "contexts", "backoff"), arrays):
            np.save(args.out / f"order-{order}-{field}.npy", values)
    with (args.out / "tokenizer.tsv").open("x", encoding="utf-8") as output:
        for word, frequency in sorted(posseg.dt.tokenizer.FREQ.items()):
            if frequency > 0 and HAN.fullmatch(word):
                output.write(f"{word}\t{frequency}\t{word_tags.get(word, tag_ids['x'])}\n")
    report = {"schema": "cnime-class-language-training-v1", "corpus_sha256": digest.hexdigest(),
              "recipe_sha256": freeze.digest_file(args.recipe), "dictionary_sha256": freeze.digest_file(dictionary),
              "dictionary_source": str(dictionary), "tokenizer_total_frequency": posseg.dt.tokenizer.total,
              "classes": len(tags), "training_audit": dict(audit), "orders": [len(order) for order in counts],
              "novels_used": False, "report_targets_in_training": False, "runtime_enabled": False,
              "seconds": time.monotonic() - started}
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
