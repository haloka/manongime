"""Sample simulated typing requests for candidate-level distillation (docs/106).

Requests come only from the neural model's training stream (prepare-neural-language-corpus.py
train.sentences.txt: general, lyrics and finance training lines in that order, evaluation spans
already excluded). A request is a jieba-word-aligned target span of 2-10 Han characters with its
pinyin (pypinyin, as the validation cases were labelled) and either the preceding text of the same
line as editor context or, for a share of requests, no context at a clause start. Multi-character
words take their highest-weight reading from the trusted lexicon layers (pypinyin alone reads 还款
as hai kuan); other words fall back to pypinyin. Targets that are or contain a benchmark target are
skipped as well. Only the Host's candidate sets and a teacher's
scores are learned from; the target text itself is never a training label.
"""
from __future__ import annotations

import argparse
import glob
import hashlib
import json
from pathlib import Path
import random
import re

import jieba
from pypinyin import Style, lazy_pinyin

ROOT = Path(__file__).resolve().parents[1]
HAN = re.compile(r"[㐀-䶿一-鿿]+")


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def lexicon_readings(paths: list[Path]) -> dict[str, str]:
    best: dict[str, tuple[str, float]] = {}
    for path in paths:
        with path.open(encoding="utf-8") as source:
            for line in source:
                if line.startswith(("#", "term\t")):
                    continue
                parts = line.rstrip("\n").split("\t")
                if len(parts) < 3 or len(parts[0]) < 2:
                    continue
                weight = float(parts[2] or 0)
                if parts[0] not in best or weight > best[parts[0]][1]:
                    best[parts[0]] = (parts[1], weight)
    return {term: reading.replace(" ", "") for term, (reading, _) in best.items()}


def raw_pinyin(words: list[str], readings: dict[str, str]) -> str | None:
    parts = []
    for word in words:
        if word in readings and len(readings[word].replace(" ", "")) > 0:
            parts.append(readings[word])
        else:
            parts.extend(lazy_pinyin(word, style=Style.NORMAL, errors=lambda value: ["?"] * len(value)))
    raw = "".join(parts).replace("ü", "v").replace("u:", "v")
    return raw if re.fullmatch("[a-z]+", raw) and len(raw) <= 64 else None


def benchmark_targets() -> tuple[set[str], list[str]]:
    exact, long = set(), []
    for path in glob.glob(str(ROOT / "benchmarks" / "*.jsonl")):
        for line in open(path, encoding="utf-8-sig"):
            if line.strip():
                target = json.loads(line).get("target")
                if isinstance(target, str) and target:
                    exact.add(target)
                    if len(target) >= 4:
                        long.append(target)
    return exact, long


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True, help="train.sentences.txt of the neural corpus")
    parser.add_argument("--domain-lines", required=True,
                        help="line counts per domain in file order, e.g. general=1941087,lyrics=1229143,finance=139820")
    parser.add_argument("--mix", default="general=0.65,lyrics=0.2,finance=0.15")
    parser.add_argument("--requests", type=int, required=True)
    parser.add_argument("--no-context-share", type=float, default=0.3)
    parser.add_argument("--max-words", type=int, default=4)
    parser.add_argument("--max-characters", type=int, default=10)
    parser.add_argument("--lexicon-tsv", type=Path, action="append", default=[],
                        help="trusted lexicon layer (term, pinyin, weight); repeat for core and general")
    parser.add_argument("--split", default="distillation-train",
                        help="label written to every request; validation-stream sets use their own label")
    parser.add_argument("--seed", type=int, default=20261006)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    rng = random.Random(args.seed)
    jieba.setLogLevel(60)
    ranges, start = {}, 0
    for item in args.domain_lines.split(","):
        name, count = item.split("=")
        ranges[name] = (start, start + int(count))
        start += int(count)
    mix = {name: float(share) for name, share in (item.split("=") for item in args.mix.split(","))}
    wanted = {name: round(args.requests * share) for name, share in mix.items()}
    picks = {name: sorted(rng.sample(range(*ranges[name]), min(ranges[name][1] - ranges[name][0], wanted[name] * 3)))
             for name in wanted}
    want_lines = {line: name for name, lines in picks.items() for line in lines}
    exact, long = benchmark_targets()
    readings = lexicon_readings(args.lexicon_tsv)
    audit, rows = {}, []
    counts = {name: 0 for name in wanted}
    with args.corpus.open(encoding="utf-8") as source:
        for number, line in enumerate(source):
            domain = want_lines.get(number)
            if domain is None or counts[domain] >= wanted[domain]:
                continue
            clauses = [c for c in line.strip().split("|") if c]
            if not clauses:
                continue
            choice = rng.randrange(len(clauses))
            words = list(jieba.cut(clauses[choice], HMM=False))
            no_context = rng.random() < args.no_context_share
            first = 0 if no_context else rng.randrange(len(words))
            span = rng.randint(1, args.max_words)
            target = "".join(words[first:first + span])
            if not (2 <= len(target) <= args.max_characters) or not HAN.fullmatch(target):
                audit["unsuitable_span"] = audit.get("unsuitable_span", 0) + 1
                continue
            if target in exact or any(t in target for t in long):
                audit["benchmark_target"] = audit.get("benchmark_target", 0) + 1
                continue
            raw = raw_pinyin(words[first:first + span], readings)
            if raw is None:
                audit["unresolved_pinyin"] = audit.get("unresolved_pinyin", 0) + 1
                continue
            context = "" if no_context else "，".join(clauses[:choice] + ["".join(words[:first])]).strip("，")[-64:]
            counts[domain] += 1
            rows.append({"case_id": f"{args.split}-{domain}-{number}", "split": args.split, "domain": domain,
                         "source_line": number, "context": context, "target": target, "raw_pinyin": raw})
    rng.shuffle(rows)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("x", encoding="utf-8") as stream:
        for row in rows:
            stream.write(json.dumps(row, ensure_ascii=False) + "\n")
    report = {"schema": "cnime-distillation-requests-v1", "corpus": str(args.corpus.resolve()), "corpus_sha256": digest(args.corpus),
              "seed": args.seed, "lexicon_layers": [{"path": str(p.resolve()), "sha256": digest(p)} for p in args.lexicon_tsv],
              "lexicon_readings": len(readings), "requests": len(rows), "by_domain": counts, "no_context": sum(not r["context"] for r in rows),
              "skipped": audit, "benchmark_targets": len(exact), "out_sha256": digest(args.out),
              "label_use": "candidate sets and teacher scores only; target text is not a training label"}
    args.out.with_suffix(".report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    main()
