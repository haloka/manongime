"""Aligned character and syllable streams for the conditional pinyin-to-character model (B, docs/112).

Input is the sentence stream of the neural character language model (`prepare-neural-language-corpus.py`:
train bucket, evaluation targets excluded, clauses joined by "|"), so the model learns from exactly the
text the shipped models were trained on and the ranker's validation-bucket cases stay unseen. Every
clause gets toneless pypinyin readings (ü written v, as the lexicon writes it); each position stores its
character id and its syllable id. A clause mark becomes the separator character with no syllable. The
character vocabulary is the most frequent training characters; the syllable inventory is every toneless
reading in pypinyin's character dictionary. The homophone table gives, for every vocabulary character,
its heteronym readings plus every reading the training stream produced at least twice.

Outputs in --out: {train,validation}.chars.u16 and .syllables.u16 (aligned, one entry per position),
{train,validation}.offsets.u32 (sentence starts plus the end) and vocabulary.json.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
from multiprocessing import Pool
from pathlib import Path
import re
import time

import numpy as np

SPECIALS = ["<pad>", "<unk>", "<sep>", "<cls>"]
PAD, UNK, SEP, CLS = range(len(SPECIALS))
NO_SYLLABLE = 0
SYLLABLE = re.compile("[a-z]+")
_CHARS: dict[str, int] = {}
_SYLLABLES: dict[str, int] = {}


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def toneless(value: str) -> str:
    return value.replace("ü", "v").replace("u:", "v")


def inventory() -> list[str]:
    """Every toneless reading of pypinyin's character dictionary."""
    from pypinyin import Style, pinyin
    from pypinyin.pinyin_dict import pinyin_dict
    found = set()
    for code in pinyin_dict:
        for value in pinyin(chr(code), style=Style.NORMAL, heteronym=True)[0]:
            value = toneless(value)
            if SYLLABLE.fullmatch(value):
                found.add(value)
    return sorted(found)


def setup(chars: dict[str, int], syllables: dict[str, int]):
    global _CHARS, _SYLLABLES
    _CHARS, _SYLLABLES = chars, syllables


def encode(lines: list[str]) -> tuple[bytes, bytes, bytes, int]:
    """Character ids, syllable ids and sentence lengths of a chunk; unreadable positions get no syllable."""
    from pypinyin import Style, lazy_pinyin
    chars, syllables, lengths, unreadable = [], [], [], 0
    for line in lines:
        start = len(chars)
        for index, clause in enumerate(line.split("|")):
            if index:
                chars.append(SEP)
                syllables.append(NO_SYLLABLE)
            if not clause:
                continue
            values = lazy_pinyin(clause, style=Style.NORMAL, errors=lambda value: ["?"] * len(value))
            if len(values) != len(clause):
                values = ["?"] * len(clause)
            for character, value in zip(clause, values):
                chars.append(_CHARS.get(character, UNK))
                syllable = _SYLLABLES.get(toneless(value), NO_SYLLABLE)
                unreadable += syllable == NO_SYLLABLE
                syllables.append(syllable)
        lengths.append(len(chars) - start)
    return (np.asarray(chars, dtype=np.uint16).tobytes(), np.asarray(syllables, dtype=np.uint16).tobytes(),
            np.asarray(lengths, dtype=np.uint32).tobytes(), unreadable)


def chunks(path: Path, size: int):
    batch = []
    with path.open(encoding="utf-8") as stream:
        for line in stream:
            line = line.strip()
            if line:
                batch.append(line)
                if len(batch) == size:
                    yield batch
                    batch = []
    if batch:
        yield batch


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True, help="directory with train/validation.sentences.txt")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--vocabulary", type=int, default=8192)
    parser.add_argument("--fixed-vocabulary", type=Path,
                        help="vocabulary.json of an earlier run: keep its characters, syllables and readings "
                             "(a model trained on it can continue on this corpus)")
    parser.add_argument("--workers", type=int, default=16)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    train_path, validation_path = args.corpus / "train.sentences.txt", args.corpus / "validation.sentences.txt"
    fixed = json.loads(args.fixed_vocabulary.read_text(encoding="utf-8")) if args.fixed_vocabulary else None
    if fixed:
        characters, syllables = fixed["characters"], fixed["syllables"]
    else:
        counts = Counter()
        with train_path.open(encoding="utf-8") as stream:
            for line in stream:
                counts.update(line.strip().replace("|", ""))
        ranked = sorted(counts.items(), key=lambda item: (-item[1], item[0]))
        characters = SPECIALS + [character for character, _ in ranked[: args.vocabulary - len(SPECIALS)]]
        syllables = ["<none>"] + inventory()
    char_index = {character: position for position, character in enumerate(characters)}
    syllable_index = {syllable: position for position, syllable in enumerate(syllables)}
    pairs = np.zeros(len(characters) * len(syllables), dtype=np.int64)
    report = {}
    with Pool(args.workers, initializer=setup, initargs=(char_index, syllable_index)) as pool:
        for split, path in (("train", train_path), ("validation", validation_path)):
            lengths_total, positions, unreadable = [], 0, 0
            with (args.out / f"{split}.chars.u16").open("wb") as char_file, \
                    (args.out / f"{split}.syllables.u16").open("wb") as syllable_file:
                for chars, sylls, lengths, bad in pool.imap(encode, chunks(path, 2000), chunksize=1):
                    char_file.write(chars)
                    syllable_file.write(sylls)
                    lengths_total.append(np.frombuffer(lengths, dtype=np.uint32))
                    unreadable += bad
                    if split == "train":
                        c = np.frombuffer(chars, dtype=np.uint16).astype(np.int64)
                        s = np.frombuffer(sylls, dtype=np.uint16).astype(np.int64)
                        keep = (c >= len(SPECIALS)) & (s != NO_SYLLABLE)
                        pairs += np.bincount(c[keep] * len(syllables) + s[keep], minlength=pairs.size)
            lengths = np.concatenate(lengths_total)
            offsets = np.concatenate([[0], np.cumsum(lengths, dtype=np.int64)])
            offsets.astype(np.uint32).tofile(args.out / f"{split}.offsets.u32")
            report[split] = {"sentences": int(lengths.size), "positions": int(offsets[-1]), "unreadable": unreadable}
            print(json.dumps({"split": split, **report[split], "seconds": round(time.monotonic() - started)}), flush=True)
    from pypinyin import Style, pinyin
    observed = pairs.reshape(len(characters), len(syllables))
    readings = {}
    for position, character in enumerate(characters):
        if position < len(SPECIALS):
            continue
        if fixed:
            readings[character] = fixed["readings"][character]
            continue
        values = {toneless(value) for value in pinyin(character, style=Style.NORMAL, heteronym=True)[0]}
        values |= {syllables[s] for s in np.nonzero(observed[position] >= 2)[0]}
        readings[character] = sorted(value for value in values if value in syllable_index)
    vocabulary = {"schema": "cnime-p2c-vocabulary-v1", "specials": SPECIALS, "characters": characters,
                  "syllables": syllables, "readings": readings,
                  "syllable_counts": {syllables[s]: int(n) for s, n in enumerate(observed.sum(axis=0)) if s},
                  "corpus_report_sha256": digest(args.corpus / "corpus-report.json"),
                  "train_sha256": digest(train_path), "validation_sha256": digest(validation_path),
                  "fixed_vocabulary_sha256": digest(args.fixed_vocabulary) if fixed else None,
                  "splits": report, "test_used": False, "seconds": round(time.monotonic() - started)}
    (args.out / "vocabulary.json").write_text(json.dumps(vocabulary, ensure_ascii=False), encoding="utf-8")
    print(json.dumps({"characters": len(characters), "syllables": len(syllables),
                      "readings_per_character": round(sum(map(len, readings.values())) / len(readings), 3),
                      "seconds": vocabulary["seconds"]}), flush=True)


if __name__ == "__main__":
    main()
