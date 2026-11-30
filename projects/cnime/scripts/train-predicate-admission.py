"""Learn bounded predicate/object admission evidence without benchmark labels.

Held-out source sentences and explicit regression sentences are excluded.
Short control expressions remain learnable inside unrelated training sentences.
Existing runtime statistics are preserved; only predicate_admission is added.
"""
import argparse
from collections import Counter, defaultdict
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.predicate_admission import observed_heads

spec = importlib.util.spec_from_file_location("freeze", Path(__file__).with_name("prepare-language-ranking-experiment.py"))
freeze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(freeze)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("freeze", "confirmation", "classes", "syntax", "out"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--exclude", type=Path, action="append", required=True)
    args = parser.parse_args()
    started = time.monotonic()
    args.out.mkdir(parents=True, exist_ok=False)
    manifest = json.loads((args.freeze / "manifest.json").read_text(encoding="utf-8"))
    package = json.loads(args.syntax.read_text(encoding="utf-8-sig"))
    tags = json.loads((args.classes / "tags.json").read_text(encoding="utf-8"))
    if freeze.digest_file(args.classes / "training-report.json") != package["source_class_sha256"]:
        raise ValueError("class identity mismatch")
    if "predicate_admission" in package:
        raise ValueError("do not overwrite existing admission evidence")
    word_tags = {w: t for w, _, t in package["tokenizer"]}
    verbs = set(package["roles"]["verbs"])
    endings = verbs | {i for i, t in enumerate(tags) if t.startswith("a") or t in ("t", "tg")}
    nouns = {i for i, t in enumerate(tags) if t.startswith("n")}
    paths = [args.freeze / "inputs.jsonl", args.confirmation / "inputs.jsonl"]
    excluded = set()
    for path in paths:
        excluded.update(row["target"] for row in map(json.loads, path.read_text(encoding="utf-8-sig").splitlines()) if row["split"] != "train")
    explicit = [Path(row["path"]) for row in manifest["excluded_files"]] + args.exclude
    for path in explicit:
        excluded.update(row["target"] for row in map(json.loads, path.read_text(encoding="utf-8-sig").splitlines()) if row.get("target"))
    grouped = defaultdict(list)
    for text in sorted(excluded):
        if len(text) >= 4:
            grouped[text[0]].append(re.escape(text))
    forbidden = {c: re.compile("|".join(patterns)) for c, patterns in grouped.items()}
    counts = defaultdict(lambda: [0, 0])
    audit, seen, digest = Counter(), set(), hashlib.sha256()
    with Path(manifest["corpus"]).open("rb") as source:
        for index, raw in enumerate(source, 1):
            digest.update(raw)
            tokens = raw.decode("utf-8").split()
            text = "".join(tokens)
            split, identity = freeze.split_for(text)
            if split != "train": audit["heldout_sentence"] += 1; continue
            if text in excluded or any(forbidden[c].search(text) for c in set(text).intersection(forbidden)):
                audit["excluded_target_span"] += 1; continue
            if identity in seen: audit["duplicate_sentence"] += 1; continue
            seen.add(identity)
            audit["training_sentence"] += 1
            for head, noun in observed_heads(tokens, word_tags, verbs, endings, nouns).items():
                counts[head][0] += 1
                counts[head][1] += noun
            if index % 500000 == 0: print(f"scanned={index}", flush=True)
    if digest.hexdigest() != manifest["corpus_sha256"]: raise ValueError("training corpus changed")
    package["predicate_admission"] = {
        "schema": "cnime-predicate-admission-v1", "noun_tags": sorted(nouns),
        "ending_tags": sorted(endings),
        "profiles": {w: row for w, row in sorted(counts.items()) if row[0] >= 32},
        "corpus_sha256": digest.hexdigest(),
        "excluded_targets_sha256": hashlib.sha256("\n".join(sorted(excluded)).encode()).hexdigest(),
    }
    output = args.out / "quantity-syntax.json"
    output.write_text(json.dumps(package, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    if output.stat().st_size > 32 * 1024 * 1024: raise ValueError("asset exceeds bound")
    report = {"schema": "cnime-predicate-admission-training-v1", "training_audit": dict(audit),
              "corpus_sha256": digest.hexdigest(), "base_syntax_sha256": freeze.digest_file(args.syntax),
              "syntax_sha256": freeze.digest_file(output), "profiles": len(package["predicate_admission"]["profiles"]),
              "trainer_sha256": freeze.digest_file(Path(__file__)),
              "rules_sha256": freeze.digest_file(Path(__file__).resolve().parents[1] / "python/cnime_train/predicate_admission.py"),
              "excluded_files": [{"path": str(p.resolve()), "sha256": freeze.digest_file(p)} for p in paths + explicit],
              "benchmark_labels_used_as_features": False, "heldout_source_sentences_used": False,
              "short_target_expressions_allowed_inside_other_training_sentences": True,
              "short_targets": sorted(text for text in excluded if len(text) < 4),
              "system_installation_modified": False, "seconds": time.monotonic() - started}
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
