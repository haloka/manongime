"""Write the sentence streams for the offline neural character language model experiment.

Training sentences are admitted exactly like train-primary-language-model.py (same train bucket,
evaluation-target exclusions and de-duplication), but each sentence is kept whole: its Han runs are
joined by "|" so a model can learn across clause boundaries. The validation stream (general
validation bucket and held-out lyric songs) is only for early stopping; the test bucket is never read.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import importlib.util
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.primary_language import HAN, SubstringFilter, exclusion_key, read_json_rows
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
    parser.add_argument("--exclude", type=Path, action="append", default=[])
    parser.add_argument("--exclude-sampled", type=Path, action="append", default=[])
    parser.add_argument("--extra-corpus", nargs=3, action="append", default=[], metavar=("NAME", "PATH", "SHA256"))
    parser.add_argument("--extra-tokenized-corpus", nargs=3, action="append", default=[],
                        metavar=("NAME", "PATH", "SHA256"),
                        help="like --extra-corpus, but spaces separate words (as in --corpus), not phrases")
    parser.add_argument("--extra-repeat", nargs=2, action="append", default=[], metavar=("NAME", "COPIES"),
                        help="write each admitted sentence of an extra corpus this many times (domain upsampling)")
    parser.add_argument("--lyrics-validation", type=Path, required=True)
    parser.add_argument("--validation-per-mille", type=int, default=100,
                        help="share of general validation-bucket sentences kept for early stopping")
    parser.add_argument("--lyrics-validation-lines", type=int, default=20000)
    parser.add_argument("--converted-corpus", type=Path, help="line-aligned Simplified copy of --corpus")
    parser.add_argument("--converted-corpus-sha256")
    args = parser.parse_args()
    if bool(args.converted_corpus) != bool(args.converted_corpus_sha256):
        raise ValueError("--converted-corpus needs --converted-corpus-sha256")
    recipe = json.loads(args.recipe.read_text(encoding="utf-8"))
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
            excluded_files.append({"path": str(path), "sha256": digest(path), "group": kind_name})
    if args.converted_corpus:
        span_texts |= set(convert_texts(sorted(span_texts)))
        sentence_texts |= set(convert_texts(sorted(sentence_texts)))
        if digest(args.converted_corpus) != args.converted_corpus_sha256.lower():
            raise ValueError("converted corpus changed")
    spans = SubstringFilter(span_texts)
    repeats = {name: int(copies) for name, copies in args.extra_repeat}
    if any(not 1 <= copies <= 16 for copies in repeats.values()):
        raise ValueError("--extra-repeat copies must be 1..16")
    args.out.mkdir(parents=True, exist_ok=False)
    audit, seen = Counter(), set()

    def admit(text, segmented, identity, source, output):
        # Identical admission order and counters to train-primary-language-model.py.
        if spans.search(text) is not None:
            audit[f"{source}:excluded_evaluation_span"] += 1
            return
        if "".join(HAN.findall(text)) in sentence_texts:
            audit[f"{source}:excluded_evaluation_sentence"] += 1
            return
        if identity in seen:
            audit[f"{source}:duplicate_sentence"] += 1
            return
        seen.add(identity)
        audit[f"{source}:training_sentence"] += 1
        runs = HAN.findall(segmented)
        audit[f"{source}:training_characters_spans_ge2"] += sum(len(run) for run in runs if len(run) >= 2)
        if runs:
            copies = repeats.get(source, 1)
            output.write(("|".join(runs) + "\n") * copies)
            audit[f"{source}:written_characters"] += copies * sum(len(run) for run in runs)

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

    validation = []
    with (args.out / "train.sentences.txt").open("x", encoding="utf-8") as output:
        corpus_hash = hashlib.sha256()
        for raw, converted in rows():
            corpus_hash.update(raw)
            text = "".join(raw.decode("utf-8").split())
            split, identity = freeze.split_for(text)
            if converted is not None:
                simplified = "".join(converted.split())
            if split != "train":
                audit["general:heldout_sentence"] += 1
                if split == "validation" and identity[8] * 1000 // 256 < args.validation_per_mille:
                    runs = HAN.findall(simplified if converted is not None else text)
                    if runs:
                        validation.append("|".join(runs))
                continue
            if converted is not None:
                text, identity = simplified, text_identity(simplified)
                if identity in heldout:
                    audit["general:heldout_duplicate_after_conversion"] += 1
                    continue
            admit(text, text, identity, "general", output)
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
                    admit(text, text if tokenized else line, hashlib.sha256(text.encode()).digest(), name, output)
            if extra_hash.hexdigest() != expected.lower():
                raise ValueError(f"extra corpus changed: {name}")
    general_validation = len(validation)
    lyric_lines = [line.strip() for line in args.lyrics_validation.read_text(encoding="utf-8").splitlines() if line.strip()]
    step = max(1, len(lyric_lines) // args.lyrics_validation_lines)
    for line in lyric_lines[::step][: args.lyrics_validation_lines]:
        runs = HAN.findall(line)
        if runs:
            validation.append("|".join(runs))
    with (args.out / "validation.sentences.txt").open("x", encoding="utf-8") as output:
        output.write("\n".join(validation) + "\n")
    report = {"schema": "cnime-neural-language-corpus-v1", "audit": dict(audit),
              "validation": {"general": general_validation, "lyrics": len(validation) - general_validation,
                             "source": "general validation bucket (80-89) sample and held-out lyric songs; test bucket never read"},
              "corpus_sha256": args.corpus_sha256.lower(), "extra": [[n, str(Path(p).resolve()), s] for n, p, s in args.extra_corpus],
              "extra_tokenized": [[n, str(Path(p).resolve()), s] for n, p, s in args.extra_tokenized_corpus],
              "extra_repeat": repeats,
              "converted_corpus": ({"path": str(args.converted_corpus.resolve()), "sha256": args.converted_corpus_sha256.lower(),
                                    "buckets": "source text"} if args.converted_corpus else None),
              "excluded_files": excluded_files, "recipe": str(args.recipe.resolve()), "recipe_sha256": digest(args.recipe),
              "train_sha256": digest(args.out / "train.sentences.txt"),
              "validation_sha256": digest(args.out / "validation.sentences.txt")}
    (args.out / "corpus-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report["audit"], ensure_ascii=False))


if __name__ == "__main__":
    main()
