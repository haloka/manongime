"""Compare the Host's decision ranker with the Python reference (docs/111).

For every traced decision with a ranker result (`trace=language_decision ... "ranker": {...}` in a
replay's host.stdout.log), the features are rebuilt from the traced candidate values with
`cnime_train.decision_ranker`, scored with the section read from the model file, and compared with
the Host's scores and first. With --lightgbm MODE=model.txt the section's tree scores are also
compared with LightGBM's own predictions of the trained booster (the flattened trees).
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.decision_ranker import MODE_WEIGHTS, RankerSection, blocks_matrix, choose, eligible
from cnime_train.primary_language import PrimaryLanguageModel

MODES = {"base": "base", "enhanced": "enh"}


def traces(run: Path):
    with (run / "host.stdout.log").open(encoding="utf-8") as stream:
        for line in stream:
            if line.startswith("trace=language_decision") and '"ranker":{' in line:
                yield json.loads(line[line.index("{"):])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True, help="version-4 primary-language.bin")
    parser.add_argument("--runs", type=Path, nargs="+", required=True, help="replay output directories")
    parser.add_argument("--lightgbm", nargs="*", default=[], help="MODE=model.txt (mode base or enh)")
    parser.add_argument("--tolerance", type=float, default=1e-9)
    args = parser.parse_args()
    section = PrimaryLanguageModel(args.model).ranker
    if section is None:
        raise SystemExit("the model has no decision ranker section")
    boosters = {}
    for item in args.lightgbm:
        import lightgbm as lgb
        mode, path = item.split("=", 1)
        boosters[mode] = lgb.Booster(model_file=path)
    report = {"requests": 0, "score_max_abs_diff": 0.0, "first_mismatches": 0, "overrides": 0,
              "booster_max_abs_diff": {mode: 0.0 for mode in boosters}, "examples": []}
    for run in args.runs:
        for trace in traces(run):
            mode = MODES[trace["ranker"]["mode"]]
            model = section.models[mode]
            rule_first = trace["rule_first"]
            rows = blocks_matrix(trace, MODE_WEIGHTS[mode], rule_first, model["blocks"])
            scores = RankerSection.score(model, rows)
            host = np.array(trace["ranker"]["scores"], dtype=float)
            diff = float(np.max(np.abs(scores - host))) if len(host) else 0.0
            reads_p2c = bool(model["blocks"] & 1)
            first = choose(scores, eligible(trace, reads_p2c, rule_first), rule_first,
                           model["word_margin" if trace["exact"] else "margin"])
            report["requests"] += 1
            report["score_max_abs_diff"] = max(report["score_max_abs_diff"], diff)
            report["overrides"] += trace["ranker"]["first"] != rule_first
            if first != trace["ranker"]["first"] or diff > args.tolerance:
                report["first_mismatches"] += first != trace["ranker"]["first"]
                if len(report["examples"]) < 10:
                    report["examples"].append({"run": str(run), "raw": trace["raw"], "context": trace["context"][-16:],
                                               "diff": diff, "python_first": first, "host_first": trace["ranker"]["first"]})
            if mode in boosters:
                predicted = boosters[mode].predict(rows)
                report["booster_max_abs_diff"][mode] = max(report["booster_max_abs_diff"][mode],
                                                           float(np.max(np.abs(predicted - scores))))
    print(json.dumps(report, ensure_ascii=False, indent=2))
    failed = (report["requests"] == 0 or report["first_mismatches"] or report["score_max_abs_diff"] > args.tolerance
              or any(value > args.tolerance for value in report["booster_max_abs_diff"].values()))
    raise SystemExit(1 if failed else 0)


if __name__ == "__main__":
    main()
