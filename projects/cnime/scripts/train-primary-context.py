"""Learn auditable context evidence for trusted homophones from local training sentences.

No target answers become features. Test contexts joined with targets and old long regression
sentences are excluded; the vocabulary itself is intentionally shared with training.
"""
import argparse
from array import array
from collections import Counter, defaultdict
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import re
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.primary_context import HAN, features, interval


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


freeze = module("freeze", Path(__file__).with_name("prepare-language-ranking-experiment.py"))
audit = module("audit", Path(__file__).with_name("audit-lexicon-weight-collisions.py"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("freeze", "classes", "source-manifest", "syntax", "out"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--exclude", type=Path, action="append", required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    package = json.loads(args.syntax.read_text("utf-8-sig"))
    if "primary_context" in package: raise ValueError("refuse to overwrite a model")
    class_hash = freeze.digest_file(args.classes / "training-report.json")
    if class_hash != package["source_class_sha256"]: raise ValueError("class identity mismatch")
    tags = json.loads((args.classes / "tags.json").read_text("utf-8"))
    content_tags = {i for i, t in enumerate(tags) if t.startswith(("n", "v", "a")) or t in ("i", "l", "eng")}
    skip_tags = {i for i, t in enumerate(tags) if t.startswith("u")}
    word_tags = {w: t for w, _, t in package["tokenizer"]}
    source = json.loads(args.source_manifest.read_text("utf-8-sig"))
    layers = Path(source["source"]["baseline_layers"])
    layer_manifest = json.loads((layers / "layers-manifest.json").read_text("utf-8-sig"))
    groups, hashes = defaultdict(dict), {}
    for layer in layer_manifest["layers"]:
        if layer["runtime_role"] != "trusted": continue
        path = layers / layer["path"]
        digest = freeze.digest_file(path)
        if digest.upper() != layer["sha256"].upper(): raise ValueError("source layer changed")
        hashes[str(path)] = digest
        for (term, pinyin), weight in audit.rows(path):
            if term in word_tags and 2 <= len(term) <= 8 and HAN.fullmatch(term) and len(pinyin.split()) == len(term):
                groups[pinyin][term] = max(groups[pinyin].get(term, 0), weight)
    groups = {p: dict(sorted(words.items(), key=lambda x: (-x[1], x[0]))[:16]) for p, words in groups.items() if len(words) > 1}
    vocabulary = {w for words in groups.values() for w in words}
    manifest = json.loads((args.freeze / "manifest.json").read_text("utf-8"))
    excluded = set()
    for path in args.exclude:
        for row in map(json.loads, path.read_text("utf-8-sig").splitlines()):
            text = row.get("context", "") + row.get("target", "")
            if len(text) >= 4: excluded.add(text)
    expressions = defaultdict(list)
    for text in sorted(excluded): expressions[text[0]].append(re.escape(text))
    forbidden = {c: re.compile("|".join(v)) for c, v in expressions.items()}
    totals, stats, seen, training_lines = Counter(), Counter(), set(), array("I")
    digest = hashlib.sha256()
    with Path(manifest["corpus"]).open("rb") as stream:
        for number, raw in enumerate(stream, 1):
            digest.update(raw)
            tokens = raw.decode("utf-8").split()
            text = "".join(tokens)
            split, identity = freeze.split_for(text)
            if split != "train": stats["heldout_source_sentence"] += 1; continue
            if any(forbidden[c].search(text) for c in set(text).intersection(forbidden)):
                stats["excluded_regression_sentence"] += 1; continue
            if identity in seen: stats["duplicate_sentence"] += 1; continue
            seen.add(identity); training_lines.append(number); stats["training_sentence"] += 1
            totals.update(set(tokens).intersection(vocabulary))
            if number % 500000 == 0: print(f"count_pass={number}", flush=True)
    if digest.hexdigest() != manifest["corpus_sha256"]: raise ValueError("corpus changed")
    del seen
    groups = {p: [w for w in words if totals[w] >= 32] for p, words in groups.items()}
    groups = {p: words for p, words in groups.items() if len(words) > 1}
    vocabulary = {w for words in groups.values() for w in words}
    ids = {w: i for i, w in enumerate(sorted(vocabulary))}
    counts = [Counter() for _ in ids]
    feature_ids = {}
    valid_lines = iter(training_lines); next_line = next(valid_lines, 0)
    digest2 = hashlib.sha256()
    with Path(manifest["corpus"]).open("rb") as stream:
        for number, raw in enumerate(stream, 1):
            digest2.update(raw)
            if number != next_line: continue
            next_line = next(valid_lines, 0)
            tokens = raw.decode("utf-8").split()
            observed = defaultdict(set)
            for i, term in enumerate(tokens):
                if term in ids:
                    observed[ids[term]].update(features(tokens[max(0, i-12):i], word_tags, content_tags, skip_tags))
            for term_id, values in observed.items():
                for feature in values:
                    fid = feature_ids.setdefault(feature, len(feature_ids))
                    counts[term_id][fid] += 1
            if number % 500000 == 0: print(f"context_pass={number} features={len(feature_ids)}", flush=True)
    if digest2.hexdigest() != digest.hexdigest(): raise ValueError("corpus changed between passes")
    feature_names = {v: k for k, v in feature_ids.items()}
    learned = []
    for pinyin, words in sorted(groups.items()):
        possible = {fid for w in words for fid, n in counts[ids[w]].items() if n >= 8}
        ranked = defaultdict(list)
        for fid in possible:
            row = [counts[ids[w]][fid] for w in words]
            bounds = [interval(k, totals[w]) for k, w in zip(row, words)]
            for i, k in enumerate(row):
                if k < 8: continue
                best = 0.0
                for j, _ in enumerate(words):
                    if i == j: continue
                    contrast = math.log(max(bounds[i][0], 1e-12) / max(bounds[j][1], 1e-12))
                    if contrast >= 0.62: best = max(best, contrast * math.log1p(k))
                if best > 0: ranked[i].append((best, feature_names[fid], row))
        selected = {}
        for choices in ranked.values():
            tokens = set()
            for row in sorted(choices, key=lambda r: (-r[0], r[1])):
                token = row[1][2:]
                if token in tokens: continue
                tokens.add(token); selected[row[1]] = row
                if len(tokens) == 32: break
        chosen = sorted(selected.values(), key=lambda r: (-r[0], r[1]))
        if chosen:
            learned.append({"pinyin":pinyin,"words":words,"totals":[totals[w] for w in words],
                            "features":[r[1] for r in chosen],"counts":[r[2] for r in chosen]})
    package["primary_context"] = {"schema":"cnime-primary-context-v2","source_lexicon_sha256":source["output"]["sha256"],
                                  "source_class_sha256":class_hash,"content_tags":sorted(content_tags),"skip_tags":sorted(skip_tags),"groups":learned}
    target = args.out / "quantity-syntax.json"
    target.write_text(json.dumps(package, ensure_ascii=False, separators=(",",":")), "utf-8")
    if target.stat().st_size > 32*1024*1024: raise ValueError("combined asset exceeds 32 MiB")
    report={"schema":"cnime-primary-context-training-v1","corpus_sha256":digest.hexdigest(),"training_audit":dict(stats),
            "source_hashes":hashes,"source_manifest_sha256":freeze.digest_file(args.source_manifest),"source_class_sha256":class_hash,
            "base_syntax_sha256":freeze.digest_file(args.syntax),"syntax_sha256":freeze.digest_file(target),
            "trainer_sha256":freeze.digest_file(Path(__file__)),"rules_sha256":freeze.digest_file(Path(__file__).resolve().parents[1]/'python/cnime_train/primary_context.py'),
            "excluded_files":[{"path":str(p.resolve()),"sha256":freeze.digest_file(p)} for p in args.exclude],
            "groups":len(learned),"features":sum(len(g['features']) for g in learned),"bytes":target.stat().st_size,
            "maximum_distinct_context_tokens_per_candidate":32,
            "test_labels_used_as_features":False,"heldout_source_sentences_used":False,"diagnostic_words_may_appear_in_training":True,
            "seconds":time.monotonic()-started,"system_installation_modified":False}
    (args.out/'training-report.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),'utf-8')
    print(json.dumps(report,ensure_ascii=False),flush=True)


if __name__ == '__main__':main()
