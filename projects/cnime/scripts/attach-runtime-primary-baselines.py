"""Bind calibration to the actual actionable primary list, not generation position zero."""
import argparse
import hashlib
import json
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--replay", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    predictions = {row["case_id"]: row for row in
                   (json.loads(line) for line in (args.replay / "predictions.jsonl").open(encoding="utf-8"))}
    counts = {"cases": 0, "primary_outside_model_pool": 0, "primary_differs_from_generation_first": 0}
    with args.out.open("x", encoding="utf-8") as output:
        for line in (args.replay / "training.jsonl").open(encoding="utf-8"):
            case = json.loads(line)
            row = predictions[case["case_id"]]
            primary = row.get("primary", [])
            primary_text = primary[0]["text"] if primary else None
            case["baseline_index"] = next((index for index, candidate in enumerate(case["candidates"])
                                           if candidate["text"] == primary_text), -1)
            target = next(candidate["text"] for candidate in case["candidates"]
                          if candidate["stable_id"] == case["target_stable_id"])
            case["baseline_target_rank"] = next((index + 1 for index, candidate in enumerate(primary)
                                                 if candidate["text"] == target and candidate["consumed_input_bytes"] == len(case["raw_pinyin"])), 0)
            case["baseline_source"] = "observed-primary-ipc"
            counts["cases"] += 1
            counts["primary_outside_model_pool"] += case["baseline_index"] < 0
            counts["primary_differs_from_generation_first"] += case["baseline_index"] != 0
            output.write(json.dumps(case, ensure_ascii=False) + "\n")
    counts["training_sha256"] = hashlib.sha256(args.out.read_bytes()).hexdigest()
    args.out.with_suffix(".baseline.json").write_text(json.dumps(counts, indent=2), encoding="utf-8")
    print(json.dumps(counts), flush=True)


if __name__ == "__main__":
    main()
