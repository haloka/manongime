"""Learn local function-word choices from frozen, sentence-disjoint corpus windows.

Content words are represented by POS; grammatical neighbors retain their spelling.
Ambiguous dictionary tags gain a predicate reading only with independent corpus evidence.
Reported targets and the sealed 4000-case regression are excluded as spans, not labels.
"""
import argparse
from collections import Counter, defaultdict
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import time

SPEC = importlib.util.spec_from_file_location("freeze", Path(__file__).with_name("prepare-language-ranking-experiment.py"))
freeze = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(freeze)


def context_key(first_tag, second_tag=None, second_text="", function_tags=()):
    if second_tag is None:
        return str(first_tag) + "/*"
    return f"{first_tag}/{second_tag}/" + (second_text if second_tag in function_tags else "")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("freeze", "confirmation", "classes", "syntax", "out"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--exclude", type=Path, action="append", required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    manifest = json.loads((args.freeze / "manifest.json").read_text(encoding="utf-8"))
    package = json.loads(args.syntax.read_text(encoding="utf-8-sig"))
    tags = json.loads((args.classes / "tags.json").read_text(encoding="utf-8"))
    if freeze.digest_file(args.classes / "training-report.json") != package["source_class_sha256"]:
        raise ValueError("class identity mismatch")
    head_tags = {tags.index(t) for t in ("d", "m", "p", "c")}
    function_tags = {i for i,t in enumerate(tags) if t in ("d", "m", "p", "c", "r", "y") or t.startswith("u")}
    word_tags = {w:t for w,_,t in package["tokenizer"]}
    heads = {w for w,t in word_tags.items() if len(w)==1 and t in head_tags}
    uncertain_tags = {tags.index(t) for t in ("nz", "x")}
    aspect_tags = {tags.index(t) for t in ("ul", "ug", "uz")}
    predicate_evidence = defaultdict(lambda: [0, 0, 0])
    excluded = set()
    exclusion_files = [args.freeze / "inputs.jsonl", args.confirmation / "inputs.jsonl"]
    for p in exclusion_files:
        excluded.update(r["target"] for r in map(json.loads,p.read_text(encoding="utf-8-sig").splitlines()) if r["split"]!="train")
    explicit = [Path(r["path"]) for r in manifest["excluded_files"]] + args.exclude
    for p in explicit:
        excluded.update(r["target"] for r in map(json.loads,p.read_text(encoding="utf-8-sig").splitlines()) if r.get("target"))
    # Group by the first character so 4000 unrelated targets do not multiply each scan.
    groups = defaultdict(list)
    for text in sorted(excluded):
        if text: groups[text[0]].append(re.escape(text))
    forbidden = {c:re.compile("|".join(patterns)) for c,patterns in groups.items()}
    counts = defaultdict(Counter)
    audit, seen, digest = Counter(), set(), hashlib.sha256()
    with Path(manifest["corpus"]).open("rb") as source:
        for index,raw in enumerate(source,1):
            digest.update(raw)
            tokens = raw.decode("utf-8").split()
            text = "".join(tokens)
            split,identity = freeze.split_for(text)
            if split != "train": audit["heldout_sentence"]+=1; continue
            if any(forbidden[c].search(text) for c in set(text).intersection(forbidden)):
                audit["excluded_target_span"]+=1; continue
            if identity in seen: audit["duplicate_sentence"]+=1; continue
            seen.add(identity); audit["training_sentence"]+=1
            for pos,word in enumerate(tokens):
                if 2<=len(word)<=8 and word_tags.get(word) in uncertain_tags:
                    row=predicate_evidence[word]
                    row[0]+=1
                    row[1]+=int(pos>0 and word_tags.get(tokens[pos-1])==tags.index("d"))
                    row[2]+=int(pos+1<len(tokens) and word_tags.get(tokens[pos+1]) in aspect_tags)
            for pos,head in enumerate(tokens[:-1]):
                if head not in heads: continue
                nxt = word_tags.get(tokens[pos+1])
                if nxt is None or not freeze.HAN.fullmatch(tokens[pos+1]): continue
                counts[head][context_key(nxt)]+=1
                if pos+2 < len(tokens):
                    following = word_tags.get(tokens[pos+2])
                    if following is not None and freeze.HAN.fullmatch(tokens[pos+2]):
                        counts[head][context_key(nxt,following,tokens[pos+2],function_tags)]+=1
                audit["head_windows"]+=1
            if index % 250000 == 0: print(f"scanned={index} train={audit['training_sentence']}",flush=True)
    if digest.hexdigest()!=manifest["corpus_sha256"]: raise ValueError("training corpus changed")
    evidence = {"schema":"cnime-head-syntax-v1", "tag_count":len(tags),
                "head_tags":sorted(head_tags), "function_tags":sorted(function_tags),
                "counts":{w:dict(sorted(c.items())) for w,c in sorted(counts.items())},
                "uncertain_tags":sorted(uncertain_tags), "verb_tag":tags.index("v"),
                "predicate_evidence":{w:row for w,row in sorted(predicate_evidence.items()) if row[0]>=64},
                "corpus_sha256":digest.hexdigest(),
                "excluded_targets_sha256":hashlib.sha256("\n".join(sorted(excluded)).encode()).hexdigest()}
    package["head_syntax"] = evidence
    package.pop("runtime_enabled",None)
    target = args.out / "quantity-syntax.json"
    target.write_text(json.dumps(package,ensure_ascii=False,separators=(",",":")),encoding="utf-8")
    report={"schema":"cnime-head-syntax-training-v1", "corpus_sha256":digest.hexdigest(),
            "base_syntax_sha256":freeze.digest_file(args.syntax), "training_audit":dict(audit),
            "head_words":len(counts), "contexts":sum(map(len,counts.values())),
            "excluded_files":[{"path":str(p.resolve()),"sha256":freeze.digest_file(p)} for p in exclusion_files+explicit],
            "excluded_targets":len(excluded),"syntax_sha256":freeze.digest_file(target),
            "target_labels_used_as_features":False,"system_installation_modified":False,
            "seconds":time.monotonic()-started}
    (args.out/"training-report.json").write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding="utf-8")
    print(json.dumps(report,ensure_ascii=False),flush=True)


if __name__ == "__main__":
    main()
