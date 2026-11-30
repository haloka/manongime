"""Build bounded exact-word calibration from verified sources and training sentences.

No benchmark labels are read. This learns word usage, so diagnostic words may occur in
training; held-out source sentences remain excluded. It is not unseen-word evaluation.
"""
import argparse
from collections import Counter
import hashlib
import importlib.util
import json
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.exact_source import observed_spans, source_certificates


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    value = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(value)
    return value


audit = module("audit", Path(__file__).with_name("audit-lexicon-weight-collisions.py"))
freeze = module("freeze", Path(__file__).with_name("prepare-language-ranking-experiment.py"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("source-manifest", "corpus-manifest", "lexicon", "syntax", "out"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    started = time.monotonic()
    args.out.mkdir(parents=True, exist_ok=False)
    source = json.loads(args.source_manifest.read_text(encoding="utf-8-sig"))
    if freeze.digest_file(args.lexicon).upper() != source["output"]["sha256"].upper():
        raise ValueError("source manifest does not describe the selected lexicon")
    layers = Path(source["source"]["baseline_layers"])
    reconciled = Path(source["source"]["reconciliation"])
    if freeze.digest_file(reconciled).upper() != source["source"]["reconciliation_sha256"].upper():
        raise ValueError("previous source reconciliation changed")
    manifest = json.loads((layers / "layers-manifest.json").read_text(encoding="utf-8-sig"))
    trusted, external, hashes = {}, {}, {}
    for layer in manifest["layers"]:
        path = layers / layer["path"]
        digest = freeze.digest_file(path)
        if digest.upper() != layer["sha256"].upper():
            raise ValueError("source layer changed: " + str(path))
        hashes[str(path)] = digest
        target = trusted if layer["runtime_role"] == "trusted" else external
        for key, weight in audit.rows(path):
            target[key] = max(target.get(key, 0), weight)
    for row in json.loads(reconciled.read_text(encoding="utf-8"))["changes"]:
        key = row["term"], row["pinyin"]
        trusted[key] = max(trusted[key], row["reconciled_weight"])
    certificates = source_certificates(trusted, external)
    del trusted, external
    (args.out / "source-certificates.json").write_text(json.dumps(certificates, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"source_inversions={len(certificates)}", flush=True)
    vocabulary = {r[field] for r in certificates for field in ("preferred", "previous")}
    # Avoid scanning substrings of unrelated sentences; word-boundary checks still happen
    # in observed_spans, and no occurrence is counted twice in one source sentence.
    starts = {w[0] for w in vocabulary}
    corpus = json.loads(args.corpus_manifest.read_text(encoding="utf-8-sig"))
    counts, scanned, seen, digest = Counter(), Counter(), set(), hashlib.sha256()
    with Path(corpus["corpus"]).open("rb") as stream:
        for number, raw in enumerate(stream, 1):
            digest.update(raw)
            tokens = raw.decode("utf-8").split()
            text = "".join(tokens)
            split, identity = freeze.split_for(text)
            if split != "train":
                scanned["heldout_sentence"] += 1
                continue
            if identity in seen:
                scanned["duplicate_sentence"] += 1
                continue
            seen.add(identity)
            scanned["training_sentence"] += 1
            if starts.intersection(text):
                counts.update(observed_spans(tokens, vocabulary))
            if number % 250000 == 0:
                print(f"scanned={number}", flush=True)
    if digest.hexdigest() != corpus["corpus_sha256"]:
        raise ValueError("training corpus changed")
    retained = []
    for row in certificates:
        a, b = counts[row["preferred"]], counts[row["previous"]]
        if a >= 8 and a > b:
            retained.append({**row, "preferred_observations": a, "previous_observations": b})
    package = json.loads(args.syntax.read_text(encoding="utf-8-sig"))
    if "exact_source" in package:
        raise ValueError("do not overwrite an existing calibration")
    package["exact_source"] = {"schema": "cnime-exact-source-calibration-v1", "entries": retained,
                               "source_lexicon_sha256": freeze.digest_file(args.lexicon)}
    output = args.out / "quantity-syntax.json"
    output.write_text(json.dumps(package, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    if output.stat().st_size > 32 * 1024 * 1024:
        raise ValueError("combined syntax asset exceeds runtime bound")
    report = {"schema": "cnime-exact-source-training-v1", "source_hashes": hashes,
              "source_manifest_sha256": freeze.digest_file(args.source_manifest),
              "lexicon_sha256": freeze.digest_file(args.lexicon), "base_syntax_sha256": freeze.digest_file(args.syntax),
              "trainer_sha256": freeze.digest_file(Path(__file__)),
              "rules_sha256": freeze.digest_file(Path(__file__).resolve().parents[1]/"python/cnime_train/exact_source.py"),
              "corpus_sha256": digest.hexdigest(), "training_audit": dict(scanned),
              "source_inversions": len(certificates), "retained_entries": len(retained),
              "syntax_sha256": freeze.digest_file(output), "benchmark_labels_read": False,
              "diagnostic_word_occurrences_allowed": True, "heldout_source_sentences_used": False,
              "original_lexicon_modified": False, "system_installation_modified": False,
              "seconds": time.monotonic()-started}
    (args.out/"training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
