"""Attach the decision layer's n-gram features to distillation records (docs/106).

Each record from score-distillation-teacher.py lists candidate texts of one traced request. This adds,
per candidate, the trace's lexical path score, 4-gram language score and association score, so the
student can be trained on the decision it actually feeds (dictionary + 4-gram + neural evidence).
Usage: attach-ngram-features.py --run TRACE_DIR --records IN.jsonl --out OUT.jsonl
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", type=Path, action="append", required=True)
    parser.add_argument("--records", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    features = {}
    for run in args.run:
        with (run / "host.stdout.log").open(encoding="utf-8") as stream:
            for line in stream:
                if not line.startswith("trace=language_decision "):
                    continue
                trace = json.loads(line.split(" ", 2)[2])
                features[(trace["raw"], trace["context"])] = {
                    c["text"]: (c["lexical"], c["language"], c["association"]) for c in trace["candidates"]}
    written = missing = 0
    with args.records.open(encoding="utf-8") as source, args.out.open("x", encoding="utf-8") as out:
        for line in source:
            record = json.loads(line)
            table = features.get((record["raw"], record["context"]))
            if table is None or any(text not in table for text in record["texts"]):
                missing += 1
                continue
            record["lexical"] = [table[t][0] for t in record["texts"]]
            record["language"] = [table[t][1] for t in record["texts"]]
            record["association"] = [table[t][2] for t in record["texts"]]
            out.write(json.dumps(record, ensure_ascii=False) + "\n")
            written += 1
    print(json.dumps({"written": written, "missing": missing}))


if __name__ == "__main__":
    main()
