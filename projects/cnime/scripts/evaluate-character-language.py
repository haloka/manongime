"""Select a language mixture on validation, then evaluate a separately sealed test once.

Candidate and baseline identities come from the real Host replay. Missing targets are
retained in the end-to-end denominator; they are never injected into the model pool.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import itertools
import json
from pathlib import Path
import sys

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.character_language import CharacterLanguageModel
from cnime_train.runtime_dataset import observed_case, attach_primary_baseline


def read_rows(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8-sig").splitlines() if line.strip()]


def hash_file(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def simulated_primary(primary, selected, input_bytes):
    # One qualified whole is promoted, with the existing complete fallback order retained.
    whole = [row["text"] for row in primary if row["consumed_input_bytes"] == input_bytes]
    return [selected] + [text for text in whole if text != selected][:2]


def evaluate(sources, requests, predictions, features, weight, margin, normalization, minimum_chars,
             class_features=None, class_weight=0.0, class_normalization="sum", observed_log_scores=False,
             protect_direct_baseline=False, reverse_features=None, reverse_weight=0.0,
             lexical_features=None, lexical_weight=0.0, lexical_strength=64.0):
    metrics = Counter()
    details = []
    for source in sources:
        identity, target, raw = source["case_id"], source["target"], source["raw_pinyin"]
        prediction = predictions.get(identity, {})
        primary = prediction.get("primary", [])
        baseline = primary[0]["text"] if primary else ""
        base_rank = next((i + 1 for i, row in enumerate(primary) if row["text"] == target and row["consumed_input_bytes"] == len(raw)), 0)
        top, rank, changed = baseline, base_rank, False
        request = requests.get(identity)
        if request is not None:
            metrics["rankable"] += 1
            candidates = request["candidates"]
            base = request["baseline_index"]
            language, unknown = features[identity]
            lengths = np.array([len(row["text"]) for row in candidates])
            score = language if normalization == "sum" else language / np.maximum(1, lengths)
            # The language score depends on text/context only. Edit cost is a separate input
            # likelihood penalty and cannot prefer one homophone within the same edit path.
            base_key = "base_log_score" if observed_log_scores else "base_score"
            corrected_base = np.array([row[base_key] - 3.0 * row["correction_cost"] / 100.0 for row in candidates])
            combined = corrected_base + weight * score
            if class_features is not None:
                combined += class_weight * class_features[identity][class_normalization]
            if reverse_features is not None:
                combined += reverse_weight * reverse_features[identity]
            if lexical_features is not None:
                combined += lexical_weight * lexical_features[identity][str(float(lexical_strength))]
            allowed = (~unknown) & (lengths >= minimum_chars)
            eligible = np.where(allowed, combined, -np.inf)
            selected = int(np.argmax(eligible))
            direct = base >= 0 and candidates[base].get("score_kind") == "LexiconFrequency"
            if ((weight > 0 or class_weight > 0 or reverse_weight > 0 or lexical_weight > 0) and base >= 0 and allowed[base] and allowed[selected] and selected != base
                    and not (protect_direct_baseline and direct)
                    and combined[selected] - combined[base] >= margin):
                top = candidates[selected]["text"]
                changed = top != baseline
                ordered = simulated_primary(primary, top, len(raw))
                rank = ordered.index(target) + 1 if target in ordered else 0
        metrics["cases"] += 1
        metrics["baseline_top1"] += int(base_rank == 1)
        metrics["baseline_top3"] += int(0 < base_rank <= 3)
        metrics["top1"] += int(rank == 1)
        metrics["top3"] += int(0 < rank <= 3)
        metrics["improved"] += int(base_rank != 1 and rank == 1)
        metrics["harmed"] += int(base_rank == 1 and rank != 1)
        metrics["accepted"] += int(changed)
        details.append({"case_id": identity, "target": target, "baseline": baseline, "baseline_rank": base_rank,
                        "selected": top, "rank": rank, "changed": changed, "rankable": request is not None})
    metrics["net_gain"] = metrics["improved"] - metrics["harmed"]
    metrics["net_gain_fraction"] = metrics["net_gain"] / max(1, metrics["cases"])
    metrics["harm_fraction"] = metrics["harmed"] / max(1, metrics["baseline_top1"])
    return dict(metrics), details


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--replay", type=Path, required=True)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--recipe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--selection", type=Path)
    parser.add_argument("--diagnostic-cases", type=Path)
    parser.add_argument("--class-model", type=Path)
    parser.add_argument("--reverse-model", type=Path)
    parser.add_argument("--lexical-model", type=Path)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    recipe = json.loads(args.recipe.read_text(encoding="utf-8"))
    split = "diagnostic" if args.diagnostic_cases else "test" if args.selection else "validation"
    predictions = {row["case_id"]: row for row in read_rows(args.replay / "predictions.jsonl")}
    if args.diagnostic_cases:
        if not args.selection:
            raise ValueError("diagnostics require already frozen validation parameters")
        sources = read_rows(args.diagnostic_cases)
        records = {}
        for line in (args.replay / "host.stdout.log").open(encoding="utf-8"):
            if line.startswith('{"'):
                item = json.loads(line)
                if item.get("schema") == "cnime-runtime-training-paths-v1":
                    records[(item["context_id"], item["raw_pinyin"])] = item
        requests = {}
        for index, source in enumerate(sources, 1):
            row, _ = observed_case({**source, "split": split, "source_group": "diagnostic", "source_class": "local-private"}, records.get((index, source["raw_pinyin"])))
            if row:
                attach_primary_baseline(row, predictions[source["case_id"]])
                requests[source["case_id"]] = row
    else:
        sources = [row for row in read_rows(args.replay / "cases.jsonl") if row["split"] == split]
        requests = {row["case_id"]: row for row in read_rows(args.replay / "training.jsonl") if row["split"] == split}
    if not sources or any(row["case_id"] not in predictions for row in sources):
        raise ValueError("missing or incomplete evaluation split")
    model = CharacterLanguageModel(args.model)
    reverse_model = CharacterLanguageModel(args.reverse_model) if args.reverse_model else None
    class_model = None
    if args.class_model:
        from cnime_train.class_language import ClassLanguageModel
        class_model = ClassLanguageModel(args.class_model)
    lexical_model = None
    if args.lexical_model:
        if class_model is None:
            raise ValueError("word-conditioned syntax requires the matching class model")
        from cnime_train.lexical_syntax import LexicalSyntaxModel
        lexical_model = LexicalSyntaxModel(args.lexical_model, class_model)
    features = {}
    class_features = {} if class_model is not None else None
    reverse_features = {} if reverse_model is not None else None
    lexical_features = {} if lexical_model is not None else None
    for index, (identity, row) in enumerate(requests.items(), 1):
        scored = model.score_batch([candidate["text"] for candidate in row["candidates"]], row["context"])
        features[identity] = (np.array([value for value, _ in scored]), np.array([bad for _, bad in scored]))
        if class_model is not None:
            class_features[identity] = class_model.score_batch([candidate["text"] for candidate in row["candidates"]], row["context"])
        if reverse_model is not None:
            reverse_features[identity] = np.array([value for value, _ in reverse_model.score_batch([candidate["text"][::-1] for candidate in row["candidates"]], boundary=False)])
        if lexical_model is not None:
            lexical_features[identity] = {str(float(strength)):lexical_model.score_batch(
                [candidate["text"] for candidate in row["candidates"]], row["context"], strength)
                for strength in recipe["lexical_backoff_strengths"]}
        if index % 100 == 0:
            print(f"scored {split} {index}/{len(requests)}", flush=True)
    model.close()
    if reverse_model is not None:
        reverse_model.close()
    common = dict(sources=sources, requests=requests, predictions=predictions, features=features,
                  minimum_chars=recipe["minimum_candidate_characters"], class_features=class_features,
                  observed_log_scores=class_model is not None, protect_direct_baseline=recipe.get("protect_direct_baseline", False))
    common["reverse_features"] = reverse_features
    common["lexical_features"] = lexical_features
    if args.selection:
        selection = json.loads(args.selection.read_text(encoding="utf-8"))
        if (selection["recipe_sha256"] != hash_file(args.recipe)
                or selection["model_training_report_sha256"] != hash_file(args.model / "training-report.json")
                or not selection["validation_passed"]):
            raise ValueError("test requires frozen qualified validation parameters and the same model")
        if class_model is not None and selection.get("class_training_report_sha256") != hash_file(args.class_model / "training-report.json"):
            raise ValueError("class model differs from validation selection")
        if reverse_model is not None and selection.get("reverse_training_report_sha256") != hash_file(args.reverse_model / "training-report.json"):
            raise ValueError("reverse model differs from validation selection")
        if lexical_model is not None and selection.get("lexical_training_report_sha256") != hash_file(args.lexical_model / "training-report.json"):
            raise ValueError("word-conditioned syntax differs from validation selection")
        selected = selection["selected"]
        metrics, details = evaluate(**common, **selected)
        passed = metrics["net_gain_fraction"] >= recipe["minimum_test_net_gain_fraction"] and metrics["harm_fraction"] <= recipe["maximum_test_harm_fraction_of_correct_baseline"]
        report = {"schema": "cnime-language-test-v1", "selected": selected, "metrics": metrics,
                  "test_passed": passed, "selection_sha256": hash_file(args.selection),
                  "parameters_changed_after_validation": False, "runtime_enabled": False, "cases": details}
        if args.diagnostic_cases:
            report["schema"] = "cnime-language-diagnostic-v1"
            del report["test_passed"]
            report["diagnostic_cases_passed"] = sum(0 < row["rank"] <= source.get("maximum_rank", 3) for row, source in zip(details, sources))
            report["diagnostics_used_for_parameter_selection"] = False
    else:
        trials = []
        grid = itertools.product(
            [recipe["base_character_normalization"]] if class_model else recipe["length_normalization"],
            recipe.get("character_mixture_weights", [recipe.get("base_character_weight", 0.5)]) if class_model else recipe["mixture_weights"],
            recipe["promotion_margins"], recipe["class_normalization"] if class_model else ["sum"],
            recipe["class_mixture_weights"] if class_model else [0.0], recipe["reverse_mixture_weights"] if reverse_model else [0.0],
            recipe["lexical_mixture_weights"] if lexical_model else [0.0], recipe["lexical_backoff_strengths"] if lexical_model else [64.0])
        for normalization, weight, margin, class_normalization, class_weight, reverse_weight, lexical_weight, lexical_strength in grid:
            parameters = dict(weight=weight, margin=margin, normalization=normalization, class_weight=class_weight,
                              class_normalization=class_normalization, reverse_weight=reverse_weight,
                              lexical_weight=lexical_weight, lexical_strength=lexical_strength)
            metrics, _ = evaluate(**common, **parameters)
            trials.append({**parameters, **metrics})
        eligible = [row for row in trials if row["harm_fraction"] <= recipe["maximum_validation_harm_fraction_of_correct_baseline"]]
        best = max(eligible, key=lambda row: (row["net_gain"], -row["harmed"], -row["accepted"], -row["weight"], row["margin"]))
        selected = {key: best[key] for key in ("weight", "margin", "normalization", "class_weight", "class_normalization", "reverse_weight", "lexical_weight", "lexical_strength")}
        metrics, details = evaluate(**common, **selected)
        passed = metrics["net_gain_fraction"] >= recipe["minimum_validation_net_gain_fraction"]
        report = {"schema": "cnime-language-selection-v1", "recipe_sha256": hash_file(args.recipe),
                  "model_training_report_sha256": hash_file(args.model / "training-report.json"),
                  "replay_manifest_sha256": hash_file(args.replay / "manifest.json"),
                  "selected": selected, "metrics": metrics, "validation_passed": passed,
                  "test_used_for_selection": False, "trials": trials, "cases": details, "runtime_enabled": False}
        if class_model:
            report["class_training_report_sha256"] = hash_file(args.class_model / "training-report.json")
        if reverse_model:
            report["reverse_training_report_sha256"] = hash_file(args.reverse_model / "training-report.json")
        if lexical_model:
            report["lexical_training_report_sha256"] = hash_file(args.lexical_model / "training-report.json")
    (args.out / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({key: value for key, value in report.items() if key not in ("trials", "cases")}, ensure_ascii=False), flush=True)
    if args.diagnostic_cases:
        return 0 if report["diagnostic_cases_passed"] == len(sources) else 1
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
