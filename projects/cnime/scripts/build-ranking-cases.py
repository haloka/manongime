"""Freeze ranker training cases (docs/111).

The ranker stacks on the language models, so its cases must come from text those models were not
trained on: `--bucket validation` uses the frozen general-corpus validation bucket (80-89; every
validation case's sentence is excluded by the sampled-target policy below); the test bucket is
never read.

Shapes follow the validation sets the decision layer is selected on:
- general (frozen corpus, the --bucket chosen by the sentence sha256 bucket, Simplified copy, words
  as tokenized): `long` 7-14 characters and `short` 3-6 characters starting at a random word with the
  preceding text as context, `start` 4-12 characters from the line start without context, and
  `word` one 2-4 character word with context;
- lyrics (prepared train songs): one phrase of 4-12 characters with the previous line as context;
- finance (prepared train split, tokenized): a 4-12 character span with the preceding text.

Sentences containing an evaluation target (the --exclude / --exclude-sampled policy of the language
model trainers) are skipped, and each target text is used once. Pinyin comes from pypinyin
(automatic, not candidate-corrected), like every validation set.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))
from cnime_train.primary_language import HAN, SubstringFilter, exclusion_key, read_json_rows
from cnime_train.script_normalization import convert_texts, lockstep

SEED = "cnime-ranker-cases-20261008-v1"
# Lines considered per general shape: about SAMPLE/256 of the chosen bucket (bounded memory).
SAMPLE = 8
DOMAINS = [("conversation", 1000000), ("encyclopedia", 1000000), ("office-governance", 104806),
           ("public-current", 21651), ("technical-scholarly", 380141)]


def bucket(text: str) -> str:
    value = hashlib.sha256(("cnime-language-20260915-v1|" + text).encode()).digest()
    number = int.from_bytes(value[:8], "big") % 100
    return "train" if number < 80 else "validation" if number < 90 else "test"


def key(*parts) -> bytes:
    return hashlib.sha256("|".join([SEED, *map(str, parts)]).encode()).digest()


def raw_pinyin(text: str) -> str | None:
    from pypinyin import Style, lazy_pinyin
    syllables = lazy_pinyin(text, style=Style.NORMAL, errors=lambda value: ["?"] * len(value))
    raw = "".join(syllables).replace("ü", "v").replace("u:", "v")
    return raw if re.fullmatch("[a-z]+", raw) else None


def span_from(tokens, start, minimum, maximum):
    chosen = []
    for token in tokens[start:]:
        if not HAN.fullmatch(token) or sum(map(len, chosen)) + len(token) > maximum:
            break
        chosen.append(token)
        if sum(map(len, chosen)) >= minimum:
            break
    target = "".join(chosen)
    return target if minimum <= len(target) <= maximum else None


def load_exclusions(args):
    spans, sentences = set(), set()
    for paths, short_target in ((args.exclude, 4), (args.exclude_sampled, 7)):
        for path in sorted(set(path.resolve() for path in paths)):
            for row in read_json_rows(path):
                found = exclusion_key(row, short_target, 4)
                if found:
                    (spans if found[0] == "span" else sentences).add(found[1])
    spans |= set(convert_texts(sorted(spans)))
    sentences |= set(convert_texts(sorted(sentences)))
    return SubstringFilter(spans), sentences


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--general-corpus", type=Path, required=True)
    parser.add_argument("--general-converted", type=Path, required=True)
    parser.add_argument("--lyrics", type=Path, required=True, help="prepared lyrics train.lines.txt (Simplified)")
    parser.add_argument("--finance", type=Path, required=True, help="finance train-union.tokens.txt (Simplified)")
    parser.add_argument("--exclude", type=Path, action="append", default=[])
    parser.add_argument("--exclude-sampled", type=Path, action="append", default=[])
    parser.add_argument("--quota", type=json.loads, default={"long": 12000, "short": 12000, "start": 6000, "word": 6000,
                                                             "lyrics": 6000, "finance": 4000})
    parser.add_argument("--bucket", choices=["train", "validation"], default="validation",
                        help="general-corpus bucket; 'validation' holds sentences no language model was trained on")
    parser.add_argument("--sample", type=int, default=8, help="lines considered per general shape: about SAMPLE/256")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    global SAMPLE
    SAMPLE = args.sample
    spans, excluded_sentences = load_exclusions(args)
    excluded = lambda text: spans.search(text) is not None or "".join(HAN.findall(text)) in excluded_sentences
    # Candidates per shape ranked by a keyed hash; the best `quota` with distinct targets are kept.
    pools = {shape: [] for shape in args.quota}
    audit = Counter()
    line_number, domain_index, domain_end = 0, 0, DOMAINS[0][1]
    for raw, converted in lockstep(args.general_corpus, args.general_converted):
        line_number += 1
        while line_number > domain_end:
            domain_index += 1
            domain_end += DOMAINS[domain_index][1]
        domain = DOMAINS[domain_index][0]
        if bucket("".join(raw.decode("utf-8").split())) != args.bucket:
            continue
        tokens = converted.split()
        text = "".join(tokens)
        if not tokens or excluded(text):
            audit["general:excluded_or_empty"] += 1
            continue
        h = key("general", line_number)
        start = h[0] % len(tokens)
        context = "".join(tokens[:start])[-64:]
        for shape, minimum, maximum, from_start in (("long", 7, 14, False), ("short", 3, 6, False), ("start", 4, 12, True)):
            rank = key(shape, line_number)
            if rank[0] >= SAMPLE:
                continue
            target = span_from(tokens, 0 if from_start else start, minimum, maximum)
            if target:
                pools[shape].append((rank, {"context": "" if from_start else context, "target": target,
                                            "domain": domain, "source_line": line_number}))
        rank = key("word", line_number)
        words = [i for i, token in enumerate(tokens) if HAN.fullmatch(token) and 2 <= len(token) <= 4 and i > 0]
        if words and rank[0] < SAMPLE:
            i = words[h[1] % len(words)]
            pools["word"].append((rank, {"context": "".join(tokens[:i])[-64:], "target": tokens[i],
                                         "domain": domain, "source_line": line_number}))
    print(f"general scanned={line_number}", flush=True)
    previous = ""
    lyrics_lines = args.lyrics.read_text(encoding="utf-8").splitlines() if args.quota.get("lyrics") else []
    for number, line in enumerate(lyrics_lines, 1):
        phrases = line.split()
        joined = "".join(phrases)
        context, previous = (previous + "，" if previous else ""), "，".join(phrases)
        if not phrases or excluded(joined):
            continue
        eligible = [i for i, phrase in enumerate(phrases) if HAN.fullmatch(phrase) and 4 <= len(phrase) <= 12]
        h = key("lyrics", number)
        if eligible and h[1] < 24:
            i = eligible[h[0] % len(eligible)]
            pools["lyrics"].append((h, {"context": (context + "，".join(phrases[:i]) + ("，" if i else ""))[-64:],
                                        "target": phrases[i], "domain": "lyrics", "source_line": number}))
    finance_lines = args.finance.read_text(encoding="utf-8").splitlines() if args.quota.get("finance") else []
    for number, line in enumerate(finance_lines, 1):
        tokens = line.split()
        if not tokens or excluded("".join(tokens)):
            continue
        h = key("finance", number)
        start = h[0] % len(tokens)
        target = span_from(tokens, start, 4, 12)
        if target:
            pools["finance"].append((h, {"context": "".join(tokens[:start])[-64:], "target": target, "domain": "finance",
                                         "source_line": number}))
    rows, used = [], set()
    pools = {shape: pool for shape, pool in pools.items() if args.quota.get(shape)}
    for shape, quota in args.quota.items():
        kept = 0
        for _, row in sorted(pools[shape], key=lambda item: item[0]):
            if kept == quota:
                break
            if row["target"] in used:
                audit[f"{shape}:duplicate_target"] += 1
                continue
            pinyin = raw_pinyin(row["target"])
            if pinyin is None:
                audit[f"{shape}:unresolved_pronunciation"] += 1
                continue
            used.add(row["target"])
            kept += 1
            identity = hashlib.sha256(f"{SEED}|{shape}|{row['domain']}|{row['source_line']}".encode()).hexdigest()[:20]
            rows.append({"case_id": f"rank-{shape}-{identity}", "split": "train", "shape": shape, **row,
                         "raw_pinyin": pinyin, "label_status": "automatic-pypinyin-not-candidate-corrected"})
        audit[f"{shape}:cases"] = kept
        audit[f"{shape}:pool"] = len(pools[shape])
    args.out.mkdir(parents=True, exist_ok=False)
    path = args.out / "ranking-train.jsonl"
    with path.open("x", encoding="utf-8", newline="\n") as stream:
        for row in rows:
            stream.write(json.dumps(row, ensure_ascii=False) + "\n")
    summary = {"cases": len(rows), "sha256": hashlib.sha256(path.read_bytes()).hexdigest(), "audit": dict(sorted(audit.items()))}
    (args.out / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"cases": len(rows), **{k: v for k, v in audit.items() if k.endswith(":cases")}}))


if __name__ == "__main__":
    main()
