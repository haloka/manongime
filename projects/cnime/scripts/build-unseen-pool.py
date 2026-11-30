"""Text the neural model never trained on, for distillation requests (docs/106).

LCCC dialogues are admitted only when every prefix of the dialogue (one utterance, two, ...) falls in
the general corpus's training bucket (split_for of the joined text), so no line the validation or test
buckets could have taken is read; dialogues containing an evaluation target (the same exclusion keys
as the language-model training) and dialogues already in the neural training stream are dropped.
Each admitted dialogue is written like the training stream: Han runs joined by "|".
"""
from __future__ import annotations

import argparse
import glob
import hashlib
import importlib.util
import json
from pathlib import Path
import random
import sys

import pyarrow.parquet as pq

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))
from cnime_train.primary_language import HAN, SubstringFilter, exclusion_key, read_json_rows

spec = importlib.util.spec_from_file_location("language_freeze", ROOT / "scripts" / "prepare-language-ranking-experiment.py")
freeze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(freeze)


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lccc", type=Path, action="append", required=True, help="LCCC train parquet file")
    parser.add_argument("--exclude", action="append", default=[], help="evaluation case file or glob")
    parser.add_argument("--recipe", type=Path, required=True)
    parser.add_argument("--training-stream", type=Path, required=True, help="train.sentences.txt of the neural corpus")
    parser.add_argument("--lines", type=int, required=True, help="dialogues to keep (a uniform sample)")
    parser.add_argument("--seed", type=int, default=20261009)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    recipe = json.loads(args.recipe.read_text(encoding="utf-8"))
    spans, sentences, files = set(), set(), []
    for pattern in args.exclude:
        for name in sorted(glob.glob(pattern)):
            path = Path(name)
            for row in read_json_rows(path):
                key = exclusion_key(row, recipe["short_target_characters"], recipe["context_tail_characters"])
                if key is None:
                    continue
                (spans if key[0] == "span" else sentences).add(key[1])
            files.append({"path": str(path.resolve()), "sha256": digest(path)})
    span_filter = SubstringFilter(spans)
    trained = set()
    with args.training_stream.open(encoding="utf-8") as stream:
        for line in stream:
            trained.add(line.strip().replace("|", ""))
    audit = {"dialogues": 0, "heldout_bucket": 0, "evaluation_target": 0, "in_training_stream": 0, "admitted": 0}
    admitted = []
    for path in args.lccc:
        for dialogue in pq.read_table(path).column(0).to_pylist():
            audit["dialogues"] += 1
            utterances = ["".join(u.split()) for u in dialogue if u and u.strip()]
            prefixes = ["".join(utterances[:k]) for k in range(1, len(utterances) + 1)]
            if not prefixes or any(freeze.split_for(p)[0] != "train" for p in prefixes + utterances):
                audit["heldout_bucket"] += 1
                continue
            text = prefixes[-1]
            if span_filter.search(text) is not None or "".join(HAN.findall(text)) in sentences:
                audit["evaluation_target"] += 1
                continue
            if any("".join(HAN.findall(p)) in trained for p in prefixes):
                audit["in_training_stream"] += 1
                continue
            runs = [run for u in utterances for run in HAN.findall(u)]
            if runs:
                admitted.append("|".join(runs))
                audit["admitted"] += 1
    random.Random(args.seed).shuffle(admitted)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("x", encoding="utf-8") as out:
        for line in admitted[:args.lines]:
            out.write(line + "\n")
    report = {"schema": "cnime-unseen-pool-v1", "sources": [{"path": str(p.resolve()), "sha256": digest(p)} for p in args.lccc],
              "excluded_files": files, "exclusion_spans": len(spans), "exclusion_sentences": len(sentences),
              "training_stream_sha256": digest(args.training_stream), "audit": audit, "written": min(args.lines, len(admitted)),
              "seed": args.seed, "out_sha256": digest(args.out)}
    args.out.with_suffix(".report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({k: report[k] for k in ("audit", "written", "exclusion_spans", "exclusion_sentences")}, ensure_ascii=False))


if __name__ == "__main__":
    main()
