"""Classify frozen content failures without changing labels or conflating wire recall with decoder recall."""
import argparse
from collections import Counter, defaultdict
import difflib
import hashlib
import json
from pathlib import Path


def read(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    rows = read(args.run / "final-result/results.jsonl")
    predictions = {row["case_id"]: row for row in read(args.run / "repaired-final/test/predictions.jsonl")}
    counts, edits = Counter(), Counter()
    families, failures = defaultdict(list), []
    for row in rows:
        if row["content_passed"]:
            continue
        prediction = predictions[row["case_id"]]
        ranks = {view: next((index + 1 for index, choice in enumerate(prediction[view])
                 if choice["text"] == row["target"] and choice["consumed_input_bytes"] == len(row["raw_pinyin"])), None)
                 for view in ("primary", "reranked", "context")}
        category = ("primary_below_top3" if ranks["primary"] else "comparison_pool_only"
                    if ranks["context"] or ranks["reranked"] else "not_in_observed_pools")
        counts[category] += 1
        actual = row["after_top1"] or ""
        differences = [(row["target"][a:b], actual[x:y]) for op, a, b, x, y in
                       difflib.SequenceMatcher(a=row["target"], b=actual, autojunk=False).get_opcodes() if op != "equal"]
        edits.update(differences)
        detail = {**row, "ranks": ranks, "category": category, "edits": differences}
        failures.append(detail)
        families[row["template_family"]].append(detail)
    summary = {"failed": len(failures), "categories": dict(counts),
               "top_edits": [{"target": a, "actual": b, "cases": n} for (a, b), n in edits.most_common(40)],
               "source_sha256": hashlib.sha256((args.run / "repaired-final/test/predictions.jsonl").read_bytes()).hexdigest(),
               "caveat": "Absence from these three wire lists does not prove absence from the internal decoder beam."}
    args.out.mkdir(parents=True, exist_ok=False)
    (args.out / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    (args.out / "cases.jsonl").write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in failures), encoding="utf-8")
    print(json.dumps(summary, ensure_ascii=False))
    for family, cases in sorted(families.items(), key=lambda item: -len(item[1]))[:24]:
        print(json.dumps({"family": family, "count": len(cases), "pool": dict(Counter(row["category"] for row in cases)),
              "examples": [{key: row[key] for key in ("case_id", "target", "raw_pinyin", "after_top1", "ranks")} for row in cases[:2]]}, ensure_ascii=False))


if __name__ == "__main__":
    main()
