"""Freeze pronoun-choice cases (他/她/它) from held-out text for the primary-column decision.

Sources and splits (no training text is read):
- general: the frozen corpus validation (80-89) and test (90-99) sentence buckets (Simplified copy,
  buckets from the source text), words as tokenized;
- lyrics: the prepared validation and test songs (previous line as context), words by jieba;
- wiki: Wikipedia articles whose sha256('cnime-pronoun-20261008|wiki|' + id) bucket is 90-94
  (validation) or 95-99 (test), words by jieba.

Every pronoun occurrence (not 其他/其它/吉他) is a candidate; occurrences are drawn uniformly per
source, so the pronouns keep their natural proportions. One case per occurrence, in one of three
shapes chosen by the occurrence hash: the pronoun starts the typed span (45%), the pronoun is inside
it (35%), or the pronoun is typed alone after a Han context (20%). Context is the preceding text of
the same line or paragraph (and the previous lyric line), at most 64 characters.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import random
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))
from cnime_train.pronoun_agreement import PRONOUNS, han, is_pronoun
from cnime_train.script_normalization import lockstep

SEED = "cnime-pronoun-cases-20261008-v1"
CONTEXT = 64


def bucket_split(text: str) -> str:
    value = hashlib.sha256(("cnime-language-20260915-v1|" + text).encode()).digest()
    bucket = int.from_bytes(value[:8], "big") % 100
    return "train" if bucket < 80 else "validation" if bucket < 90 else "test"


def raw_pinyin(text: str) -> str | None:
    from pypinyin import Style, lazy_pinyin
    import re
    syllables = lazy_pinyin(text, style=Style.NORMAL, errors=lambda value: ["?"] * len(value))
    raw = "".join(syllables).replace("ü", "v").replace("u:", "v")
    return raw if re.fullmatch("[a-z]+", raw) else None


def word_starts(text: str, tokens: list[str] | None) -> set[int]:
    """Character offsets where a word starts (and the end offset)."""
    if tokens is None:
        import jieba
        tokens = jieba.lcut(text, HMM=False)
    starts, at = set(), 0
    for token in tokens:
        starts.add(at)
        at += len(token)
    starts.add(at)
    return starts


def han_run(text: str, index: int) -> tuple[int, int]:
    """Bounds of the Han run around `index`."""
    start = index
    while start > 0 and han(text[start - 1]):
        start -= 1
    end = index
    while end < len(text) and han(text[end]):
        end += 1
    return start, end


def make_case(text: str, index: int, tokens, prefix: str, identity: str):
    """One case for the pronoun at text[index]; `prefix` is context before `text` (lyrics)."""
    priority = hashlib.sha256(f"{SEED}|{identity}".encode()).digest()
    roll = priority[0] % 100
    start_run, end_run = han_run(text, index)
    starts = word_starts(text[start_run:end_run], tokens(start_run, end_run) if tokens else None)
    starts = {start_run + value for value in starts}
    plural = index + 1 < len(text) and text[index + 1] == "们"
    pronoun_end = index + (2 if plural else 1)
    after = sorted(value for value in starts if value > pronoun_end)
    if roll < 20:
        shape, begin, end = "alone", index, pronoun_end
    elif roll < 55:
        shape, begin = "inside", None
        before = sorted((value for value in starts if start_run <= value < index and index - value <= 4), reverse=True)
        if not before or not after:
            shape = "start"
        else:
            begin = before[priority[1] % len(before)]
            ends = [value for value in after if value - begin <= 8]
            if not ends:
                shape = "start"
            else:
                end = ends[priority[2] % len(ends)]
    else:
        shape = "start"
    if shape == "start":
        begin = index
        ends = [value for value in after if 2 <= value - begin <= 7]
        if not ends:
            return None, "no_word_aligned_span"
        end = ends[priority[3] % len(ends)]
    target = text[begin:end]
    context = (prefix + text[:begin])[-CONTEXT:]
    if shape == "alone" and not (context and han(context[-1])):
        return None, "alone_without_han_context"
    if not all(han(character) for character in target):
        return None, "non_han_target"
    pinyin = raw_pinyin(target)
    if pinyin is None:
        return None, "unresolved_pronunciation"
    return {"context": context, "target": target, "raw_pinyin": pinyin, "shape": shape,
            "pronoun": text[index], "pronoun_offset": index - begin}, None


def general_occurrences(corpus: Path, converted: Path, split: str):
    for raw, line in lockstep(corpus, converted):
        if bucket_split("".join(raw.decode("utf-8").split())) != split:
            continue
        tokens = line.split()
        text = "".join(tokens)
        if not any(character in PRONOUNS for character in text):
            continue
        offsets, at = [], 0
        for token in tokens:
            offsets.append((at, at + len(token)))
            at += len(token)
        def token_slice(start, end, offsets=offsets, tokens=tokens):
            return [tokens[i][max(0, start - a):end - a] for i, (a, b) in enumerate(offsets) if b > start and a < end]
        for index in range(len(text)):
            if is_pronoun(text, index):
                yield text, index, token_slice, ""


def lyric_occurrences(path: Path):
    previous = ""
    for line in path.read_text(encoding="utf-8").splitlines():
        text = "，".join(line.split())
        for index in range(len(text)):
            if is_pronoun(text, index):
                yield text, index, None, previous + "，" if previous else ""
        previous = text


def wiki_occurrences(path: Path, split: str):
    with path.open(encoding="utf-8") as stream:
        for line in stream:
            label, _, paragraph = line.rstrip("\n").split("\t", 2)
            if label != split:
                continue
            for index in range(len(paragraph)):
                if is_pronoun(paragraph, index):
                    yield paragraph, index, None, ""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--general-corpus", type=Path, required=True)
    parser.add_argument("--general-converted", type=Path, required=True)
    parser.add_argument("--lyrics-dir", type=Path, required=True)
    parser.add_argument("--wiki", type=Path, required=True, help="paragraphs.t2s.txt from dump-wiki.py")
    parser.add_argument("--per-source", type=int, nargs=3, default=[700, 400, 700], metavar=("GENERAL", "LYRICS", "WIKI"))
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    import jieba
    jieba.setLogLevel(60)
    summary = {}
    for split in ("validation", "test"):
        rows, audit = [], Counter()
        sources = [("general", lambda: general_occurrences(args.general_corpus, args.general_converted, split)),
                   ("lyrics", lambda: lyric_occurrences(args.lyrics_dir / f"{split}.lines.txt")),
                   ("wiki", lambda: wiki_occurrences(args.wiki, split))]
        for (name, occurrences), quota in zip(sources, args.per_source):
            # Reservoir-free uniform draw: rank every occurrence by a keyed hash, keep the best.
            ranked = []
            for number, (text, index, tokens, prefix) in enumerate(occurrences()):
                identity = f"{name}|{split}|{number}"
                key = hashlib.sha256(f"{SEED}|draw|{identity}".encode()).digest()[:8]
                ranked.append((key, identity, text, index, tokens, prefix))
            ranked.sort(key=lambda item: item[0])
            audit[f"{name}:occurrences"] = len(ranked)
            kept = 0
            seen_targets = set()
            for _, identity, text, index, tokens, prefix in ranked:
                if kept == quota:
                    break
                case, reason = make_case(text, index, tokens, prefix, identity)
                if case is None:
                    audit[f"{name}:{reason}"] += 1
                    continue
                key = (case["context"][-8:], case["target"])
                if key in seen_targets:
                    audit[f"{name}:duplicate"] += 1
                    continue
                seen_targets.add(key)
                kept += 1
                audit[f"{name}:{case['shape']}:{case['pronoun']}"] += 1
                rows.append({"case_id": f"pronoun-{split}-{name}-{hashlib.sha256(identity.encode()).hexdigest()[:16]}",
                             "split": split, "domain": f"pronoun-{name}", "source_kind": f"{name}-heldout",
                             "label_status": "automatic-pypinyin-not-candidate-corrected", **case})
            del ranked
        path = args.out / f"pronoun-{split}.jsonl"
        with path.open("x", encoding="utf-8") as stream:
            for row in rows:
                stream.write(json.dumps(row, ensure_ascii=False) + "\n")
        summary[split] = {"cases": len(rows), "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                          "audit": dict(sorted(audit.items()))}
        print(json.dumps({split: summary[split]["cases"]}), flush=True)
    (args.out / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main()
