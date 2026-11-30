"""Offline character-language baseline from the frozen training corpus, never a runtime switch.

Use whole-corpus counts, held-out validation for blending, and the untouched test split
for reporting. This experiment cannot enable a model or modify the system installation.
"""
from __future__ import annotations
import argparse
from collections import Counter
import hashlib
import json
import math
from pathlib import Path
import pickle
import re

HAN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")


def rows(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8-sig").splitlines() if line.strip()]


def score(text, context, counts):
    uni, bi, tri, total = counts
    # Fixed interpolated backoff; no target-specific or phrase-specific adjustments.
    history = [ord(c) for c in context[-2:]]
    result = 0.0
    for char in text:
        token = ord(char)
        probability = (uni.get(token, 0) + 0.1) / (total + 0.1 * (len(uni) + 1))
        if history:
            previous = history[-1]
            frequency = uni.get(previous, 0)
            probability = (bi.get((previous << 21) | token, 0) + 20 * probability) / (frequency + 20)
        if len(history) >= 2:
            prefix = (history[-2] << 21) | history[-1]
            frequency = bi.get(prefix, 0)
            probability = (tri.get((prefix << 21) | token, 0) + 10 * probability) / (frequency + 10)
        result += math.log(max(probability, 1e-30))
        history.append(token)
    return result / max(1, len(text))


def evaluate(cases, scores, weight, margin):
    correct = improved = harmed = accepted = top3 = baseline_correct = 0
    details = []
    for case, language in zip(cases, scores):
        candidates = case["candidates"]
        baseline = case.get("baseline_index", 0)
        target = next(i for i, c in enumerate(candidates) if c["stable_id"] == case["target_stable_id"])
        baseline_rank = case.get("baseline_target_rank", target + 1)
        base = [c["base_score"] for c in candidates]
        combined = [b + weight * lm for b, lm in zip(base, language)]
        order = sorted(range(len(candidates)), key=lambda i: (-combined[i], i))
        change = baseline >= 0 and order[0] != baseline and combined[order[0]] - combined[baseline] >= margin
        rank = order.index(target) + 1 if change else baseline_rank
        correct += rank == 1
        top3 += 0 < rank <= 3
        baseline_correct += baseline_rank == 1
        improved += change and rank == 1 and baseline_rank != 1
        harmed += change and rank != 1 and baseline_rank == 1
        accepted += change
        details.append({"case_id": case["case_id"], "target": candidates[target]["text"],
                        "top1": candidates[order[0] if change else max(0, baseline)]["text"],
                        "rank": rank, "changed": change})
    return {"cases": len(cases), "top1": correct, "top3": top3, "baseline_top1": baseline_correct,
            "improved": improved, "harmed": harmed, "accepted": accepted, "details": details}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--exclude", type=Path, action="append", default=[])
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    cases = rows(args.data)
    targets = {row["target"] for path in args.exclude for row in rows(path)}
    targets.update(c["text"] for row in cases if row["split"] != "train" for c in row["candidates"] if c["stable_id"] == row["target_stable_id"])
    # Fixed-length prefix filter avoids a large repeated alternation over the corpus.
    excluded = {}
    for target in targets:
        excluded.setdefault(target[:2], []).append(target)
    uni, bi, tri = Counter(), Counter(), Counter()
    digest = hashlib.sha256()
    lines = skipped = 0
    for raw in args.corpus.open("rb"):
        digest.update(raw)
        lines += 1
        text = "".join(raw.decode("utf-8").split())
        if any(text.startswith(t, i) for i in range(len(text)) for t in excluded.get(text[i:i + 2], ())):
            skipped += 1
            continue
        for span in HAN.findall(text):
            values = [ord(c) for c in span]
            uni.update(values)
            bi.update((a << 21) | b for a, b in zip(values, values[1:]))
            tri.update((a << 42) | (b << 21) | c for a, b, c in zip(values, values[1:], values[2:]))
        if lines % 250000 == 0:
            print(f"counted={lines} types={len(uni)}/{len(bi)}/{len(tri)} excluded={skipped}", flush=True)
    counts = (dict(uni), dict(bi), dict(tri), sum(uni.values()))
    with (args.out / "counts.pickle").open("xb") as output:
        pickle.dump(counts, output, protocol=5)
    validation = [c for c in cases if c["split"] == "validation"]
    test = [c for c in cases if c["split"] == "test"]
    val_scores = [[score(c["text"], case["context"], counts) for c in case["candidates"]] for case in validation]
    test_scores = [[score(c["text"], case["context"], counts) for c in case["candidates"]] for case in test]
    trials = []
    for weight in (0.5, 1.0, 2.0, 4.0, 8.0):
        for margin in (0.0, 0.5, 1.0, 2.0, 4.0, 8.0):
            result = evaluate(validation, val_scores, weight, margin)
            result.pop("details")
            trials.append({"weight": weight, "margin": margin, **result})
    selected = max(trials, key=lambda r: (r["harmed"] == 0, r["improved"] - r["harmed"], -r["harmed"], -r["accepted"]))
    report = {"schema": "cnime-character-language-experiment-v1", "corpus_sha256": digest.hexdigest(),
              "corpus_lines": lines, "excluded_lines": skipped, "selected_on": "validation-only",
              "types": [len(uni), len(bi), len(tri)], "trials": trials, "selected": selected,
              "test": evaluate(test, test_scores, selected["weight"], selected["margin"]),
              "scope": "conditional on runtime recall; offline experiment only", "runtime_enabled": False,
              "full_ime_acceptance_passed": False}
    (args.out / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"selected": selected, "test": {k: v for k, v in report["test"].items() if k != "details"}}), flush=True)


if __name__ == "__main__":
    main()
