"""Score traced validation requests with a character language model the way the Host does (docs/106).

Like the Host's apply_neural: only the current first plus the best --top-k candidates by unit n-gram
evidence are scored; every other candidate of the request gets the weakest scored value, so it cannot
win through the neural term. Context encoding is score-neural-candidates.py's 'full' mode. Output rows
(run, raw, context, text, full, clause) feed simulate-language-decision.py --neural-scores and the
joint validation grid. Usage: score-student-traces.py --model model.pt --run TRACE_DIR... --out OUT_DIR
"""
from __future__ import annotations

import argparse
import importlib.util
import json
from pathlib import Path

import torch

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("neural_train", HERE / "train-neural-language-model.py")
neural = importlib.util.module_from_spec(spec)
spec.loader.exec_module(neural)
spec = importlib.util.spec_from_file_location("neural_score", HERE / "score-neural-candidates.py")
scoring = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scoring)


def prefixes(text):
    return {text[:end] for end in range(1, len(text) + 1)}


def chosen(candidates, top_k, base_k=None, budget=None):
    """The Host's neural selection: the current first plus the best candidates by unit n-gram
    evidence. With base_k and budget, the best base_k always go (the request keeps the n-gram decision
    when they exceed the budget, returned as None) and further ones up to top_k join while the
    scoring tree stays within the budget."""
    order = sorted(range(len(candidates)), key=lambda i: (
        -(candidates[i]["lexical"] + candidates[i]["language"] + candidates[i]["association"]), i))
    if base_k is None:
        return sorted(set(order[:top_k]) | {0})
    picked = set(order[:base_k]) | {0}
    nodes = set().union(*(prefixes(candidates[i]["text"]) for i in picked))
    if len(nodes) > budget:
        return None
    for i in order[base_k:top_k]:
        grown = nodes | prefixes(candidates[i]["text"])
        if len(grown) <= budget:
            picked.add(i)
            nodes = grown
    return sorted(picked)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--run", type=Path, action="append", required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--top-k", type=int, default=8)
    parser.add_argument("--base-k", type=int, help="always-scored candidates when --top-k extends within --edge-budget")
    parser.add_argument("--edge-budget", type=int, default=128)
    parser.add_argument("--context-characters", type=int, default=64)
    parser.add_argument("--batch", type=int, default=256)
    args = parser.parse_args()
    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    checkpoint = torch.load(args.model, map_location="cpu")
    config = checkpoint["config"]
    model = neural.CharacterLanguageModel(config["vocabulary"], config["width"], config["layers"], config["heads"],
                                          config["hidden"], config["context"], 0.0)
    model.load_state_dict(checkpoint["state"])
    model.to(device).eval()
    index = {character: position for position, character in enumerate(checkpoint["vocabulary"])}
    args.out.mkdir(parents=True, exist_ok=True)
    for run in args.run:
        jobs, requests = [], []
        for trace in scoring.read_traces(run):
            candidates = trace["candidates"]
            if not candidates:
                continue
            picked = chosen(candidates, args.top_k, args.base_k, args.edge_budget if args.base_k else None)
            if picked is None:
                # Over the tree budget: the Host keeps the n-gram decision; mark every candidate equal.
                picked = [0]
            slots = []
            for i in picked:
                text = [index.get(character, neural.UNK) for character in candidates[i]["text"]]
                limit = min(args.context_characters, config["context"] - len(text) - 1)
                prefix = scoring.context_tokens(trace["context"], index, "full", limit)
                slots.append(len(jobs))
                jobs.append((prefix + text, len(prefix)))
            requests.append((trace, picked, slots))
        values = []
        for offset in range(0, len(jobs), args.batch):
            chunk = jobs[offset:offset + args.batch]
            values += scoring.score_batch(model, [j[0] for j in chunk], [j[1] for j in chunk], device)
        with (args.out / f"{run.name}.jsonl").open("w", encoding="utf-8") as stream:
            for trace, picked, slots in requests:
                scored = {trace["candidates"][i]["text"]: values[s] for i, s in zip(picked, slots)}
                floor = min(scored.values())
                for candidate in trace["candidates"]:
                    value = scored.get(candidate["text"], floor)
                    stream.write(json.dumps({"run": run.name, "raw": trace["raw"], "context": trace["context"],
                                             "text": candidate["text"], "full": value, "clause": value},
                                            ensure_ascii=False) + "\n")
        print(json.dumps({"run": run.name, "requests": len(requests), "scored": len(jobs)}), flush=True)


if __name__ == "__main__":
    main()
