"""Add bounded single-character verb boundary evidence to a frozen syntax package.

Uses the existing sentence-disjoint training split; reported targets are excluded.
Missing pairs are negative evidence only when the first word has ample observations.
"""
import argparse
from collections import Counter
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import time

spec = importlib.util.spec_from_file_location("freeze", Path(__file__).with_name("prepare-language-ranking-experiment.py"))
freeze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(freeze)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("freeze", "confirmation", "classes", "syntax", "out"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--exclude", type=Path, action="append", default=[])
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    manifest = json.loads((args.freeze / "manifest.json").read_text(encoding="utf-8"))
    package = json.loads(args.syntax.read_text(encoding="utf-8"))
    if package["source_class_sha256"] != freeze.digest_file(args.classes / "training-report.json"):
        raise ValueError("different class training identity")
    excluded = set()
    paths = [args.freeze / "inputs.jsonl", args.confirmation / "inputs.jsonl"]
    for path in paths:
        excluded.update(row["target"] for row in map(json.loads, path.read_text(encoding="utf-8-sig").splitlines()) if row["split"] != "train")
    for path in [Path(entry["path"]) for entry in manifest["excluded_files"]] + args.exclude:
        excluded.update(row["target"] for row in map(json.loads, path.read_text(encoding="utf-8-sig").splitlines()))
    forbidden = re.compile("|".join(re.escape(text) for text in sorted(excluded) if text))
    verbs = set(package["roles"]["verbs"])
    singles = {word for word, _, tag in package["tokenizer"] if len(word) == 1 and tag in verbs and freeze.HAN.fullmatch(word)}
    totals, pairs, audit = Counter(), Counter(), Counter()
    seen = set(); digest = hashlib.sha256(); started = time.monotonic()
    with Path(manifest["corpus"]).open("rb") as source:
        for index, raw in enumerate(source, 1):
            digest.update(raw)
            tokens = raw.decode("utf-8").split(); text = "".join(tokens)
            split, identity = freeze.split_for(text)
            if split != "train": audit["heldout_sentence"] += 1; continue
            if forbidden.search(text): audit["heldout_target_span"] += 1; continue
            if identity in seen: audit["duplicate_sentence"] += 1; continue
            seen.add(identity); audit["training_sentence"] += 1
            for left, right in zip(tokens, tokens[1:] + ["<end>"]):
                if left in singles:
                    totals[left] += 1
                    if right in singles:
                        pairs[left + right] += 1
            if index % 500000 == 0: print(f"scanned={index}", flush=True)
    if digest.hexdigest() != manifest["corpus_sha256"]: raise ValueError("corpus identity changed")
    evidence = {"schema": "cnime-candidate-admission-v1", "single_verb_totals": dict(sorted(totals.items())),
                "single_verb_pairs": dict(sorted(pairs.items())), "corpus_sha256": digest.hexdigest(),
                "excluded_target_sha256": hashlib.sha256("\n".join(sorted(excluded)).encode()).hexdigest()}
    package["display_admission"] = evidence
    # Activation is controlled by the validated engine manifest, not by export-time metadata.
    package.pop("runtime_enabled", None)
    package["selection_scope"] = "same-reading quantity promotion; evidence-qualified display and real decoded prefixes"
    target = args.out / "quantity-syntax.json"
    target.write_text(json.dumps(package, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    report = {"schema": "cnime-candidate-admission-training-v1", "base_syntax_sha256": freeze.digest_file(args.syntax),
              "corpus_sha256": digest.hexdigest(), "training_audit": dict(audit), "single_verbs": len(totals),
              "verb_pairs": len(pairs), "excluded_targets": len(excluded),
              "excluded_files": [{"path": str(p), "sha256": freeze.digest_file(p)} for p in args.exclude],
              "syntax_sha256": freeze.digest_file(target), "bytes": target.stat().st_size,
              "seconds": time.monotonic() - started, "system_installation_modified": False}
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False), flush=True)


if __name__ == "__main__": main()
