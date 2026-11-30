"""Sentence-level context association for homophone dictionary words (primary-column feature).

For each target word in a homophone group (pypinyin grouping of frequent 2-4 character corpus
words), keep up to K preceding-clause cue words whose lower-bound pointwise mutual information
with the target is positive. Only the general-corpus train bucket is read, and every evaluation
exclusion used for the character model removes its sentences here too.
"""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.primary_language import HAN, SubstringFilter, exclusion_key, read_json_rows
from cnime_train.script_normalization import convert_texts, lockstep, text_identity

spec = importlib.util.spec_from_file_location(
    "language_freeze", Path(__file__).with_name("prepare-language-ranking-experiment.py")
)
freeze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(freeze)

STOP = set("这个 那个 我们 你们 他们 她们 就是 还是 可以 没有 什么 因为 所以 但是 如果 一个 自己 已经 需要 能够 进行 "
           "这些 那些 时候 现在 然后 这样 那样 怎么 为什么 不是 也是 这种 那种 一些 一下 一样 非常 比较 还有 或者 以及 "
           "通过 对于 关于 由于 其中 以后 之后 之前 以前 目前 今天 明天 昨天 起来 出来 下来 上来".split())


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def pinyin_key(word: str) -> str | None:
    from pypinyin import Style, lazy_pinyin
    syllables = lazy_pinyin(word, style=Style.NORMAL, errors=lambda value: ["?"] * len(value))
    key = " ".join(syllables).replace("ü", "v")
    return None if "?" in key else key


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--corpus-sha256", required=True)
    parser.add_argument("--recipe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--exclude", type=Path, action="append", default=[])
    parser.add_argument("--exclude-sampled", type=Path, action="append", default=[])
    parser.add_argument("--converted-corpus", type=Path, help="line-aligned Simplified copy of --corpus")
    parser.add_argument("--converted-corpus-sha256")
    parser.add_argument("--drop-converted", action="store_true",
                        help="with --converted-corpus: use only sentences the conversion left unchanged")
    args = parser.parse_args()
    if bool(args.converted_corpus) != bool(args.converted_corpus_sha256):
        raise ValueError("--converted-corpus needs --converted-corpus-sha256")
    if args.drop_converted and not args.converted_corpus:
        raise ValueError("--drop-converted needs --converted-corpus")
    recipe = json.loads(args.recipe.read_text(encoding="utf-8"))
    association = recipe["association"]
    spans, sentences, excluded_files = set(), set(), []
    for paths, short_target, group in ((args.exclude, recipe["short_target_characters"], "reported-or-frozen"),
                                       (args.exclude_sampled, recipe["sampled_short_target_characters"], "sampled-heldout")):
        for path in sorted(set(path.resolve() for path in paths)):
            keys = {exclusion_key(row, short_target, recipe["context_tail_characters"]) for row in read_json_rows(path)}
            keys.discard(None)
            spans.update(text for kind, text in keys if kind == "span")
            sentences.update(text for kind, text in keys if kind == "sentence")
            excluded_files.append({"path": str(path), "sha256": digest(path), "group": group})
    if args.converted_corpus:
        spans |= set(convert_texts(sorted(spans)))
        sentences |= set(convert_texts(sorted(sentences)))
        if digest(args.converted_corpus) != args.converted_corpus_sha256.lower():
            raise ValueError("converted corpus changed")
    filter_ = SubstringFilter(spans)
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()

    # Pass 1: sentence frequencies of tokens in the admitted train sentences.
    audit, df, seen = Counter(), Counter(), set()
    corpus_hash = hashlib.sha256()
    kept_path = args.out / "admitted-token-sentences.txt"
    heldout = set()
    if args.converted_corpus:
        for raw, converted in lockstep(args.corpus, args.converted_corpus):
            if freeze.split_for("".join(raw.decode("utf-8").split()))[0] != "train":
                heldout.add(text_identity("".join(converted.split())))

    def rows():
        if args.converted_corpus:
            yield from lockstep(args.corpus, args.converted_corpus)
        else:
            with args.corpus.open("rb") as source:
                for raw in source:
                    yield raw, None

    with kept_path.open("x", encoding="utf-8") as kept:
        for raw, converted in rows():
            corpus_hash.update(raw)
            tokens = raw.decode("utf-8").split()
            text = "".join(tokens)
            split, identity = freeze.split_for(text)
            if split != "train":
                audit["heldout_sentence"] += 1
                continue
            if converted is not None:
                source_text = text
                tokens = converted.split()
                text = "".join(tokens)
                identity = text_identity(text)
                if identity in heldout:
                    audit["heldout_duplicate_after_conversion"] += 1
                    continue
                if args.drop_converted and text != source_text:
                    audit["dropped_traditional_source"] += 1
                    continue
            if filter_.search(text) is not None or "".join(HAN.findall(text)) in sentences:
                audit["excluded_evaluation_sentence"] += 1
                continue
            if identity in seen:
                audit["duplicate_sentence"] += 1
                continue
            seen.add(identity)
            unique = {token for token in tokens if 2 <= len(token) <= 8 and HAN.fullmatch(token)}
            df.update(unique)
            kept.write(" ".join(sorted(unique)) + "\n")
            audit["training_sentence"] += 1
    if corpus_hash.hexdigest() != args.corpus_sha256.lower():
        raise ValueError("training corpus changed")
    del seen
    total = audit["training_sentence"]
    print(f"pass1 sentences={total} tokens={len(df)} seconds={time.monotonic() - started:.0f}", flush=True)

    # Homophone target words and generic-cue filter.
    groups = defaultdict(list)
    for word, count in df.items():
        if 2 <= len(word) <= 4 and count >= association["minimum_target_sentences"]:
            key = pinyin_key(word)
            if key:
                groups[key].append(word)
    targets = {word for members in groups.values() if len(members) >= 2 for word in members}
    generic = max(1, int(total * association["generic_cue_fraction"]))
    cues = {word for word, count in df.items()
            if count >= association["minimum_cue_sentences"] and count <= generic and word not in STOP}
    ids = {word: index for index, word in enumerate(sorted(targets | cues))}
    target_ids = {ids[word] for word in targets}
    cue_ids = {ids[word] for word in cues}
    width = len(ids)
    print(f"targets={len(targets)} cues={len(cues)} groups={sum(len(m) >= 2 for m in groups.values())}", flush=True)

    # Pass 2: co-occurrence of target words with cue words in the same sentence.
    pairs = Counter()
    with kept_path.open(encoding="utf-8") as source:
        for line in source:
            present = [ids[token] for token in line.split() if token in ids]
            here_targets = [token for token in present if token in target_ids]
            if not here_targets:
                continue
            here_cues = [token for token in present if token in cue_ids]
            for target in here_targets:
                base = target * width
                for cue in here_cues:
                    if cue != target:
                        pairs[base + cue] += 1
    kept_path.unlink()
    words = sorted(ids, key=ids.get)
    table = defaultdict(list)
    for key, count in pairs.items():
        if count < association["minimum_pair_sentences"]:
            continue
        target, cue = divmod(key, width)
        lower = count - 1.96 * math.sqrt(count)
        if lower <= 0:
            continue
        score = math.log(lower * total / (df[words[cue]] * df[words[target]]))
        if score > association["minimum_lower_pmi"]:
            table[words[target]].append((words[cue], round(score, 4)))
    entries = {}
    for target, features in table.items():
        features.sort(key=lambda item: (-item[1], item[0]))
        entries[target] = features[: association["maximum_cues_per_target"]]
    (args.out / "context-association.json").write_text(json.dumps({
        "schema": "cnime-context-association-v1", "targets": len(entries),
        "features": sum(len(v) for v in entries.values()), "entries": entries}, ensure_ascii=False), encoding="utf-8")
    report = {
        "schema": "cnime-context-association-training-v1", "corpus": str(args.corpus.resolve()),
        "corpus_sha256": corpus_hash.hexdigest(), "recipe_sha256": digest(args.recipe), "recipe": association,
        "split_rule": "sha256('cnime-language-20260915-v1|' + sentence) mod 100 < 80",
        "converted_corpus": ({"path": str(args.converted_corpus.resolve()), "sha256": args.converted_corpus_sha256.lower(),
                              "buckets": "source text", "normalization": "OpenCC T2s via tools/cnime-script-convert",
                              "converted_sentences": "dropped" if args.drop_converted else "used"}
                             if args.converted_corpus else None),
        "excluded_files": excluded_files, "training_audit": dict(audit), "candidate_targets": len(targets),
        "cue_words": len(cues), "kept_targets": len(entries), "kept_features": sum(len(v) for v in entries.values()),
        "association_sha256": digest(args.out / "context-association.json"),
        "seconds": round(time.monotonic() - started, 1), "test_used_for_selection": False,
    }
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({key: report[key] for key in ("training_audit", "kept_targets", "kept_features", "seconds")}))


if __name__ == "__main__":
    main()
