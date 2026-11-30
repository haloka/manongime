"""Verify every Rust score and selection against the frozen Python reference."""
import argparse
import json
from pathlib import Path
import sys
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.character_language import CharacterLanguageModel
from cnime_train.class_language import ClassLanguageModel


def rows(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8-sig").splitlines() if line.strip()]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("cases", "rust", "character", "classes", "selection", "out"):
        parser.add_argument("--" + flag, type=Path, required=True)
    args = parser.parse_args()
    cases = rows(args.cases)
    rust = {row["case_id"]: row for row in rows(args.rust)}
    if len(rust) != len(cases) or set(rust) != {row["case_id"] for row in cases}:
        raise ValueError("Rust parity output is incomplete or contains duplicate cases")
    config = json.loads(args.selection.read_text(encoding="utf-8"))["selected"]
    character = CharacterLanguageModel(args.character)
    classes = ClassLanguageModel(args.classes)
    maximum_error, score_count, mismatches = 0.0, 0, []
    for case in cases:
        texts = [row["text"] for row in case["candidates"]]
        char_rows = character.score_batch(texts, case["context"])
        char_scores = np.array([value for value, _ in char_rows])
        class_scores = classes.score_batch(texts, case["context"])[config["class_normalization"]]
        combined = np.array([row["base_log_score"] - 3.0 * row["correction_cost"] / 100.0 for row in case["candidates"]]) + config["weight"] * char_scores + config["class_weight"] * class_scores
        eligible = np.array([not unknown and len(text) >= 3 for text, (_, unknown) in zip(texts, char_rows)])
        proposed = int(np.argmax(np.where(eligible, combined, -np.inf)))
        baseline = case["baseline_index"]
        selected = proposed if baseline >= 0 and eligible[baseline] and eligible[proposed] and proposed != baseline and combined[proposed] - combined[baseline] >= config["margin"] else baseline
        actual = rust[case["case_id"]]
        if actual["selected_index"] != selected or len(actual["scores"]) != len(texts):
            mismatches.append(case["case_id"])
            continue
        for index, score in enumerate(actual["scores"]):
            if score["text"] != texts[index] or score["eligible"] != bool(eligible[index]):
                mismatches.append(case["case_id"])
            maximum_error = max(maximum_error, abs(score["character"] - char_scores[index]), abs(score["class"] - class_scores[index]), abs(score["combined"] - combined[index]))
            score_count += 1
    character.close()
    report = {"schema": "cnime-language-parity-v1", "cases":len(cases), "candidate_scores":score_count,
              "maximum_absolute_error":maximum_error, "selection_mismatches":sorted(set(mismatches)),
              "passed":bool(not mismatches and maximum_error < 1e-9), "runtime_primary_enabled":False}
    args.out.write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(json.dumps(report), flush=True)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
