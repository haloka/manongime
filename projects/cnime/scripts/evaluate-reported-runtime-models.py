"""Read-only comparison of frozen model weights on actual reported-case requests."""
import argparse
import importlib.util
import json
from pathlib import Path
import pickle
import sys
import torch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.runtime_dataset import observed_case
from cnime_train.structured_v2 import (StructuredCollator, StructuredModelConfig, StructuredVocab,
    build_structured_ranker, load_structured_cases, tensor_inputs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--replay", type=Path, required=True)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--language", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    source = [json.loads(line) for line in args.cases.read_text(encoding="utf-8").splitlines()]
    predictions = {r["case_id"]: r for r in [json.loads(line) for line in (args.replay / "predictions.jsonl").read_text(encoding="utf-8").splitlines()]}
    observed = {}
    for line in (args.replay / "host.stdout.log").open(encoding="utf-8"):
        if not line.startswith('{"'):
            continue
        row = json.loads(line)
        if row.get("schema") == "cnime-runtime-training-paths-v1":
            observed[(row["context_id"], row["raw_pinyin"])] = row
    retained, audit = [], []
    for index, row in enumerate(source, 1):
        case, status = observed_case({**row, "split": "test", "source_group": "user-reported", "source_class": "local-private"}, observed.get((index, row["raw_pinyin"])))
        audit.append(status)
        if case:
            primary = predictions[row["case_id"]]["primary"]
            case["baseline_index"] = next((i for i, c in enumerate(case["candidates"]) if c["text"] == primary[0]["text"]), -1)
            case["baseline_target_rank"] = next((i + 1 for i, c in enumerate(primary) if c["text"] == row["target"]), 0)
            retained.append(case)
    path = args.out / "cases.jsonl"
    path.write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in retained), encoding="utf-8")
    config = StructuredModelConfig.from_dict(json.loads((args.model / "config.json").read_text()))
    vocab = json.loads((args.model / "vocab.json").read_text(encoding="utf-8"))
    collator = StructuredCollator(StructuredVocab(chars=vocab["chars"], pinyin=vocab["pinyin"]), config)
    model = build_structured_ranker(config)
    model.load_state_dict(torch.load(args.model / "model.pt", map_location="cpu", weights_only=True))
    model.eval()
    torch.set_num_threads(2)
    spec = importlib.util.spec_from_file_location("character_probe", Path(__file__).with_name("probe-character-language-baseline.py"))
    language = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(language)
    with (args.language / "counts.pickle").open("rb") as stream:
        counts = pickle.load(stream)
    selected = json.loads((args.language / "report.json").read_text(encoding="utf-8"))["selected"]
    report = []
    for raw, case in zip(retained, load_structured_cases(path)):
        with torch.no_grad():
            scores = model(*tensor_inputs(collator([case])))[0].tolist()
        order = sorted(range(len(scores)), key=lambda i: -scores[i])
        baseline = case.baseline_index
        use = baseline >= 0 and scores[order[0]] - scores[baseline] >= config.selective_gate_threshold
        lm = [language.score(c["text"], raw["context"], counts) for c in raw["candidates"]]
        char_result = language.evaluate([raw], [lm], selected["weight"], selected["margin"])
        report.append({"case_id": case.case_id, "baseline_top1": case.candidates[max(0, baseline)].text,
                       "model_top3": [case.candidates[i].text for i in order[:3]],
                       "selective_top1": case.candidates[order[0] if use else max(0, baseline)].text,
                       "character_model": char_result["details"][0]})
    (args.out / "report.json").write_text(json.dumps({"audit": audit, "cases": report, "system_modified": False}, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    main()
