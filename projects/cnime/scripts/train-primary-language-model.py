"""Train the primary-column character n-gram on the frozen general-corpus train bucket.

Only sentences in the existing train bucket are read. Every evaluation file passed with
--exclude removes its targets: long targets everywhere, short targets only after their own
context tail. No candidate list, label or test result is used to choose model parameters.
"""
from __future__ import annotations

import argparse
from array import array
from collections import Counter
import hashlib
import importlib.util
import json
from pathlib import Path
import sys
import time

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.character_language import build_order
from cnime_train.primary_language import BOS, EOS, HAN, SubstringFilter, exclusion_key, read_json_rows, write_model
from cnime_train.script_normalization import convert_texts, lockstep, text_identity

spec = importlib.util.spec_from_file_location(
    "language_freeze", Path(__file__).with_name("prepare-language-ranking-experiment.py")
)
freeze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(freeze)


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--corpus-sha256", required=True)
    parser.add_argument("--recipe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--exclude", type=Path, action="append", default=[],
                        help="reported/frozen evaluation rows; targets of short_target_characters or more are spans")
    parser.add_argument("--exclude-sampled", type=Path, action="append", default=[],
                        help="rows sampled from held-out corpus buckets; only sentence-length targets are spans")
    parser.add_argument("--extra-corpus", nargs=3, action="append", default=[], metavar=("NAME", "PATH", "SHA256"),
                        help="line-per-sentence text already restricted to its own train split")
    parser.add_argument("--extra-tokenized-corpus", nargs=3, action="append", default=[],
                        metavar=("NAME", "PATH", "SHA256"),
                        help="like --extra-corpus, but spaces separate words (as in --corpus), not phrases")
    parser.add_argument("--extra-repeat", nargs=2, action="append", default=[], metavar=("NAME", "COPIES"),
                        help="count every admitted sentence of an extra corpus COPIES times (1..16)")
    parser.add_argument("--converted-corpus", type=Path,
                        help="line-aligned Simplified copy of --corpus (convert-dataset-script.py); buckets stay on the source")
    parser.add_argument("--converted-corpus-sha256")
    parser.add_argument("--drop-converted", action="store_true",
                        help="with --converted-corpus: train only on sentences the conversion left unchanged, so "
                             "Traditional-script sources are dropped instead of converted")
    args = parser.parse_args()
    if bool(args.converted_corpus) != bool(args.converted_corpus_sha256):
        raise ValueError("--converted-corpus needs --converted-corpus-sha256")
    if args.drop_converted and not args.converted_corpus:
        raise ValueError("--drop-converted needs --converted-corpus")
    recipe = json.loads(args.recipe.read_text(encoding="utf-8"))
    bits = int(recipe["id_bits"])
    order = int(recipe["maximum_order"])
    thresholds = [int(value) for value in recipe["minimum_counts_by_order"]]
    if not (12 <= bits <= 15) or not (2 <= order <= 5) or len(thresholds) != order:
        raise ValueError("unsupported recipe shape")
    if recipe["vocabulary_size"] > (1 << bits):
        raise ValueError("vocabulary exceeds id width")

    span_texts, sentence_texts, excluded_files = set(), set(), []
    groups = [(args.exclude, recipe["short_target_characters"], "reported-or-frozen"),
              (args.exclude_sampled, recipe["sampled_short_target_characters"], "sampled-heldout")]
    for paths, short_target, kind_name in groups:
        for path in sorted(set(path.resolve() for path in paths)):
            rows = read_json_rows(path)
            keys = {exclusion_key(row, short_target, recipe["context_tail_characters"]) for row in rows}
            keys.discard(None)
            span_texts.update(text for kind, text in keys if kind == "span")
            sentence_texts.update(text for kind, text in keys if kind == "sentence")
            excluded_files.append({"path": str(path), "sha256": digest(path), "group": kind_name,
                                   "rows": len(rows), "keys": len(keys)})
    if args.converted_corpus:
        # Exclude evaluation targets in both scripts; the converted corpus only holds Simplified text.
        span_texts |= set(convert_texts(sorted(span_texts)))
        sentence_texts |= set(convert_texts(sorted(sentence_texts)))
    spans = SubstringFilter(span_texts)
    matched = Counter()

    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    frequencies, audit, seen = Counter(), Counter(), set()
    training_text = args.out / "training-spans.txt"

    repeats = {name: int(copies) for name, copies in args.extra_repeat}
    if any(not 1 <= copies <= 16 for copies in repeats.values()):
        raise ValueError("--extra-repeat copies must be 1..16")
    if set(repeats) - {item[0] for item in args.extra_corpus + args.extra_tokenized_corpus}:
        raise ValueError("--extra-repeat names an unknown extra corpus")

    def admit(text, segmented, identity, source, output, copies=1):
        found = spans.search(text)
        if found is not None:
            audit[f"{source}:excluded_evaluation_span"] += 1
            matched[found] += 1
            return
        if "".join(HAN.findall(text)) in sentence_texts:
            audit[f"{source}:excluded_evaluation_sentence"] += 1
            return
        if identity in seen:
            audit[f"{source}:duplicate_sentence"] += 1
            return
        seen.add(identity)
        audit[f"{source}:training_sentence"] += 1
        for span in HAN.findall(segmented):
            if len(span) < 2:
                continue
            for _ in range(copies):
                output.write(span + "\n")
                frequencies.update(span)
            audit[f"{source}:training_characters"] += len(span) * copies

    sources = [{"name": "general", "path": str(args.corpus.resolve()), "sha256": args.corpus_sha256.lower(),
                "split": "sentence sha256 bucket < 80"}]
    heldout = set()
    if args.converted_corpus:
        if digest(args.converted_corpus) != args.converted_corpus_sha256.lower():
            raise ValueError("converted corpus changed")
        # A training sentence whose Simplified text equals a held-out sentence is removed, so the
        # Traditional and Simplified copies of one sentence never sit on both sides of the split.
        for raw, converted in lockstep(args.corpus, args.converted_corpus):
            if freeze.split_for("".join(raw.decode("utf-8").split()))[0] != "train":
                heldout.add(text_identity("".join(converted.split())))
        sources[0]["converted"] = {"path": str(args.converted_corpus.resolve()),
                                   "sha256": args.converted_corpus_sha256.lower(), "buckets": "source text",
                                   "converted_sentences": "dropped" if args.drop_converted else "used"}

    def general_rows():
        if args.converted_corpus:
            yield from lockstep(args.corpus, args.converted_corpus)
        else:
            with args.corpus.open("rb") as source:
                for raw in source:
                    yield raw, None

    with training_text.open("x", encoding="utf-8") as output:
        corpus_hash = hashlib.sha256()
        for index, (raw, converted) in enumerate(general_rows(), 1):
            corpus_hash.update(raw)
            text = "".join(raw.decode("utf-8").split())
            split, identity = freeze.split_for(text)
            if split != "train":
                audit["general:heldout_sentence"] += 1
                continue
            if converted is not None:
                source_text, text = text, "".join(converted.split())
                identity = text_identity(text)
                if identity in heldout:
                    audit["general:heldout_duplicate_after_conversion"] += 1
                    continue
                if args.drop_converted and text != source_text:
                    audit["general:dropped_traditional_source"] += 1
                    continue
            admit(text, text, identity, "general", output)
            if index % 500000 == 0:
                print(f"general scanned={index}", flush=True)
        if corpus_hash.hexdigest() != args.corpus_sha256.lower():
            raise ValueError("training corpus changed")
        extras = ([(*item, False) for item in args.extra_corpus]
                  + [(*item, True) for item in args.extra_tokenized_corpus])
        for name, path, expected, tokenized in extras:
            path = Path(path)
            extra_hash = hashlib.sha256()
            with path.open("rb") as source:
                for raw in source:
                    extra_hash.update(raw)
                    line = raw.decode("utf-8").strip()
                    text = "".join(line.split())
                    if not text:
                        continue
                    # Spaces inside a lyric line are phrase boundaries, like punctuation; in a
                    # tokenized corpus they only separate words.
                    admit(text, text if tokenized else line, hashlib.sha256(text.encode()).digest(), name, output,
                          repeats.get(name, 1))
            if extra_hash.hexdigest() != expected.lower():
                raise ValueError(f"extra corpus changed: {name}")
            sources.append({"name": name, "path": str(path.resolve()), "sha256": expected.lower(),
                            "split": "prepared train split only", "tokenized": tokenized,
                            "copies": repeats.get(name, 1)})
            print(f"{name} kept={audit[name + ':training_sentence']}", flush=True)
    del seen

    ranked = sorted(frequencies.items(), key=lambda item: (-item[1], item[0]))
    vocabulary = ["<unk>", "<bos>", "<eos>"] + [char for char, _ in ranked[: recipe["vocabulary_size"] - 3]]
    ids = {char: index for index, char in enumerate(vocabulary)}
    unknown_characters = 0
    ids_path = args.out / "training-ids.bin"
    with training_text.open(encoding="utf-8") as source, ids_path.open("xb") as output:
        for line in source:
            values = [ids.get(char, 0) for char in line.strip()]
            unknown_characters += values.count(0)
            array("H", [BOS] * (order - 1) + values + [EOS]).tofile(output)
    values = np.memmap(ids_path, dtype="<u2", mode="r")
    packed = np.asarray(values, dtype=np.uint64)
    orders, stats = [], []
    for level in range(1, order + 1):
        if level > 1:
            packed = (packed[:-1] << np.uint64(bits)) | values[level - 1:]
        valid = values[level - 1:] >= EOS
        keys, counts = np.unique(packed[valid], return_counts=True)
        if level == 1:
            unigram = np.full(len(vocabulary), 0.1, dtype=np.float64)
            unigram[keys.astype(int)] += counts
            unigram /= unigram.sum()
            retained = len(keys)
        else:
            arrays = build_order(keys, counts, thresholds[level - 1], bits)
            orders.append(arrays)
            retained = len(arrays[0])
        stats.append({"order": level, "observed_types": int(len(keys)), "retained_types": int(retained),
                      "retained_by_threshold": {str(t): int((counts >= t).sum()) for t in (1, 2, 3, 4, 5, 6, 8)}})
        print(json.dumps({**stats[-1], "seconds": round(time.monotonic() - started, 1)}), flush=True)
        del keys, counts
    del packed, values
    model_path = args.out / "primary-language.bin"
    write_model(model_path, vocabulary, unigram, orders, bits, int(recipe.get("radix_bits", 16)))
    ids_path.unlink()
    report = {
        "schema": "cnime-primary-language-training-v1",
        "sources": sources,
        "split_rule": "general: sha256('cnime-language-20260915-v1|' + sentence) mod 100 < 80; "
                      "extra corpora: their prepared train split",
        "recipe": recipe, "recipe_sha256": digest(args.recipe),
        "exclusion_policy": "targets with >= short_target_characters exclude every containing sentence; "
                            "shorter targets exclude their own context tail plus target",
        "excluded_files": excluded_files, "excluded_spans": len(spans),
        "excluded_exact_sentences": len(sentence_texts),
        "most_frequent_exclusion_spans": matched.most_common(40),
        "script_normalization": ("OpenCC T2s via tools/cnime-script-convert; buckets from source text; exclusion "
                                 "keys in both scripts; held-out duplicates after conversion removed")
                                if args.converted_corpus else None,
        "training_audit": dict(audit), "vocabulary_size": len(vocabulary),
        "unknown_training_characters": unknown_characters, "orders": stats,
        "model": {"path": model_path.name, "bytes": model_path.stat().st_size, "sha256": digest(model_path)},
        "seconds": round(time.monotonic() - started, 1),
        "candidate_targets_injected": False, "novels_used": False, "test_used_for_selection": False,
    }
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({key: report[key] for key in ("training_audit", "vocabulary_size", "model", "seconds")}, ensure_ascii=False))


if __name__ == "__main__":
    main()
