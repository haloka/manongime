"""Learn general word-continuation evidence from the existing frozen training split."""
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
from cnime_train.boundary_admission import observed_continuations

spec = importlib.util.spec_from_file_location("freeze", Path(__file__).with_name("prepare-language-ranking-experiment.py"))
freeze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(freeze)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("freeze", "syntax", "exclusions-report", "out"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--exclude", type=Path, action="append", required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    trainer_path = Path(__file__)
    rules_path = trainer_path.resolve().parents[1] / "python/cnime_train/boundary_admission.py"
    trainer_sha256, rules_sha256 = freeze.digest_file(trainer_path), freeze.digest_file(rules_path)
    manifest = json.loads((args.freeze / "manifest.json").read_text(encoding="utf-8"))
    package = json.loads(args.syntax.read_text(encoding="utf-8-sig"))
    if "boundary_admission" in package:
        raise ValueError("do not overwrite existing boundary evidence")
    previous = json.loads(args.exclusions_report.read_text(encoding="utf-8"))
    if previous["corpus_sha256"] != manifest["corpus_sha256"]:
        raise ValueError("corpus identity mismatch")
    exclusions = {Path(r["path"]).resolve() for r in previous["excluded_files"]} | {p.resolve() for p in args.exclude}
    excluded = set()
    for path in sorted(exclusions):
        for line in path.read_text(encoding="utf-8-sig").splitlines():
            row = json.loads(line)
            if row.get("split") == "train":
                continue
            excluded.update(text for text in [row.get("target"), *row.get("forbidden_complete", [])] if text)
    groups = defaultdict(list)
    for text in sorted(excluded):
        if len(text) >= 4:
            groups[text[0]].append(re.escape(text))
    patterns = {c: re.compile("|".join(values)) for c, values in groups.items()}
    word_tags = {w: t for w, _, t in package["tokenizer"]}
    totals, de_counts, tag_counts = Counter(), Counter(), defaultdict(Counter)
    seen, audit, digest = set(), Counter(), hashlib.sha256()
    with Path(manifest["corpus"]).open("rb") as source:
        for index, raw in enumerate(source, 1):
            digest.update(raw)
            tokens = raw.decode("utf-8").split()
            text = "".join(tokens)
            split, identity = freeze.split_for(text)
            if split != "train":
                audit["heldout_sentence"] += 1
                continue
            if text in excluded or any(patterns[c].search(text) for c in set(text).intersection(patterns)):
                audit["excluded_target_span"] += 1
                continue
            if identity in seen:
                audit["duplicate_sentence"] += 1
                continue
            seen.add(identity)
            audit["training_sentence"] += 1
            for head, (tags, particles) in observed_continuations(tokens, word_tags).items():
                totals[head] += 1
                de_counts[head] += "的" in particles
                tag_counts[head].update(tags)
            if index % 500000 == 0:
                print(f"scanned={index}", flush=True)
    if digest.hexdigest() != manifest["corpus_sha256"]:
        raise ValueError("training corpus changed")
    if trainer_sha256 != freeze.digest_file(trainer_path) or rules_sha256 != freeze.digest_file(rules_path):
        raise ValueError("training implementation changed during scan")
    profiles = {head: {"total": total, "de": de_counts[head], "next": dict(sorted(tag_counts[head].items()))}
                for head, total in sorted(totals.items()) if total >= 64}
    package["boundary_admission"] = {
        "schema": "cnime-boundary-admission-v1", "profiles": profiles,
        "function_tags": package["head_syntax"]["function_tags"],
        "corpus_sha256": digest.hexdigest(),
        "excluded_targets_sha256": hashlib.sha256("\n".join(sorted(excluded)).encode()).hexdigest(),
    }
    target = args.out / "quantity-syntax.json"
    target.write_text(json.dumps(package, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    if target.stat().st_size > 32 * 1024 * 1024:
        raise ValueError("asset exceeds bound")
    report = {"schema": "cnime-boundary-admission-training-v1", "training_audit": dict(audit),
              "corpus_sha256": digest.hexdigest(), "base_syntax_sha256": freeze.digest_file(args.syntax),
              "syntax_sha256": freeze.digest_file(target), "profiles": len(profiles),
              "trainer_sha256": trainer_sha256, "rules_sha256": rules_sha256,
              "excluded_files": [{"path": str(p), "sha256": freeze.digest_file(p)} for p in sorted(exclusions)],
              "benchmark_labels_used_as_features": False, "heldout_source_sentences_used": False,
              "short_expressions_allowed_inside_other_training_sentences": True,
              "system_installation_modified": False, "seconds": time.monotonic() - started}
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({k: v for k, v in report.items() if k != "excluded_files"}, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
