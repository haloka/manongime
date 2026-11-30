"""Freeze a sentence-disjoint general-language experiment before decoding or model selection.

No novel data, user learning store, installed configuration, or external service is read.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import heapq
import json
from pathlib import Path
import re

HAN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")


def digest_file(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def split_for(text):
    value = hashlib.sha256(("cnime-language-20260915-v1|" + text).encode()).digest()
    bucket = int.from_bytes(value[:8], "big") % 100
    return ("train" if bucket < 80 else "validation" if bucket < 90 else "test"), value


def candidate_span(tokens, priority, minimum=7, maximum=14):
    start = priority[8] % len(tokens)
    chosen = []
    for token in tokens[start:]:
        if not HAN.fullmatch(token) or sum(map(len, chosen)) + len(token) > maximum:
            break
        chosen.append(token)
        if sum(map(len, chosen)) >= minimum:
            break
    target = "".join(chosen)
    return ("".join(tokens[:start])[-64:], target) if len(target) >= minimum else None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus-root", type=Path, required=True)
    parser.add_argument("--exclude", type=Path, action="append", default=[])
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--train-per-domain", type=int, default=400)
    parser.add_argument("--evaluation-per-domain", type=int, default=80)
    parser.add_argument("--confirmation-only", action="store_true")
    parser.add_argument("--evaluation-only", action="store_true")
    parser.add_argument("--validation-only", action="store_true")
    parser.add_argument("--minimum-characters", type=int, default=7)
    parser.add_argument("--maximum-characters", type=int, default=14)
    parser.add_argument("--exclude-sentences", type=Path)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    metadata = json.loads((args.corpus_root / "tokenized-corpus.json").read_text(encoding="utf-8-sig"))
    source = metadata["splits"]["train"]
    corpus = args.corpus_root / "train.tokens.txt"
    forbidden = set()
    excluded_sentences = set()
    if args.exclude_sentences:
        excluded_sentences = {json.loads(line)["sentence_sha256"] for line in args.exclude_sentences.read_text(encoding="utf-8-sig").splitlines()}
    for path in args.exclude:
        for line in path.read_text(encoding="utf-8-sig").splitlines():
            item = json.loads(line)
            target = item.get("target")
            if target:
                forbidden.add(target)
    splits = ("validation",) if args.validation_only else ("test",) if args.confirmation_only else ("validation", "test") if args.evaluation_only else ("train", "validation", "test")
    pools = {(domain["domain"], split): [] for domain in source["sources"] for split in splits}
    seen_targets = set(forbidden)
    domains = source["sources"]
    domain_index, domain_end = 0, domains[0]["lines"]
    digest = hashlib.sha256()
    diagnostics = Counter()
    probes = ("导出", "到处", "道出", "打印", "一份", "两份")
    for line_number, raw in enumerate(corpus.open("rb"), 1):
        digest.update(raw)
        while line_number > domain_end:
            domain_index += 1
            domain_end += domains[domain_index]["lines"]
        domain = domains[domain_index]["domain"]
        tokens = raw.decode("utf-8").split()
        if not tokens:
            continue
        text = "".join(tokens)
        split, priority = split_for(text)
        if split not in splits or hashlib.sha256(text.encode()).hexdigest() in excluded_sentences:
            continue
        for probe in probes:
            if probe in text:
                diagnostics[(domain, probe)] += 1
        pool = pools[(domain, split)]
        limit = args.train_per_domain if split == "train" else args.evaluation_per_domain
        rank = int.from_bytes(priority, "big")
        if len(pool) == limit and rank >= -pool[0][0]:
            continue
        span = candidate_span(tokens, priority, args.minimum_characters, args.maximum_characters)
        if span is None or span[1] in seen_targets:
            continue
        context, target = span
        target_start = sum(map(len, tokens[:priority[8] % len(tokens)]))
        label_start = max(0, target_start - 32)
        row = {"case_id": "language-" + priority.hex()[:24], "split": split,
               "source_group": "general-language-" + domain, "source_class": "local-private",
               "source_kind": "general-corpus", "domain": domain, "source_line": line_number,
               "sentence_sha256": hashlib.sha256(text.encode()).hexdigest(), "context": context,
               "target": target,
               "pronunciation_text": text[label_start:target_start + len(target) + 32],
               "pronunciation_target_offset": target_start - label_start}
        seen_targets.add(target)
        entry = (-rank, line_number, row)
        if len(pool) < limit:
            heapq.heappush(pool, entry)
        else:
            heapq.heapreplace(pool, entry)
        if line_number % 250000 == 0:
            print(f"scanned={line_number}", flush=True)
    if digest.hexdigest() != source["sha256"] or line_number != source["sentences"]:
        raise ValueError("corpus source hash or line count changed")
    from pypinyin import lazy_pinyin, Style
    rows = []
    for key in sorted(pools):
        expected = args.train_per_domain if key[1] == "train" else args.evaluation_per_domain
        if len(pools[key]) != expected:
            raise ValueError(f"insufficient pre-decoding sample: {key}")
        for _, _, row in sorted(pools[key], reverse=True):
            reading = lazy_pinyin(row["target"], style=Style.NORMAL, errors="default")
            row["pinyin"], row["raw_pinyin"] = " ".join(reading), "".join(reading)
            row["label_status"] = "automatic-pypinyin-not-candidate-corrected"
            rows.append(row)
    (args.out / "inputs.jsonl").write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows), encoding="utf-8")
    manifest = {"schema": "cnime-general-language-freeze-v1", "corpus": str(corpus.resolve()),
                "corpus_sha256": digest.hexdigest(), "corpus_lines": line_number,
                "split_rule": "normalized-sentence SHA256 modulo 100: 0..79 train, 80..89 validation, 90..99 test",
                "sampled_before_decoding": True, "novels_used": False,
                "counts": dict(Counter(row["split"] for row in rows)),
                "excluded_files": [{"path": str(path.resolve()), "sha256": digest_file(path)} for path in args.exclude],
                "inputs_sha256": digest_file(args.out / "inputs.jsonl"),
                "diagnostic_sentence_counts": {f"{domain}:{term}": value for (domain, term), value in diagnostics.items()},
                "label_caveat": "automatic pronunciation; errors remain in denominator pending blind review",
                "baseline_exposure": "installed historical models may have used this general corpus; new LM excludes held-out sentences",
                "test_may_select_parameters": False, "system_modified": False}
    if args.exclude_sentences:
        manifest["excluded_previous_sentences_sha256"] = digest_file(args.exclude_sentences)
    manifest["confirmation_only"] = args.confirmation_only
    manifest["target_character_range"] = [args.minimum_characters, args.maximum_characters]
    (args.out / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(manifest, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
