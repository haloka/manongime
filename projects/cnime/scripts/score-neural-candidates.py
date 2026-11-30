"""Score every traced primary-decision candidate with a neural character language model (offline).

Two context modes: "full" keeps up to --context-characters of the editor context across clauses
(sentence-final marks become <eos><bos>, other non-Han runs become <sep>); "clause" keeps only the
trailing Han run after <bos>, matching the n-gram history. Only validation traces should be given.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
from pathlib import Path
import re

import torch
import torch.nn.functional as F

spec = importlib.util.spec_from_file_location("neural_train", Path(__file__).with_name("train-neural-language-model.py"))
neural = importlib.util.module_from_spec(spec)
spec.loader.exec_module(neural)
PAD, UNK, BOS, EOS, SEP = neural.PAD, neural.UNK, neural.BOS, neural.EOS, neural.SEP
HAN = re.compile(r"[㐀-䶿一-鿿]")
SENTENCE_END = set("。！？!?；;\n\r")


def context_tokens(context: str, index: dict[str, int], mode: str, limit: int) -> list[int]:
    if mode == "clause":
        run = []
        for character in reversed(context):
            if not HAN.fullmatch(character) or len(run) == limit:
                break
            run.append(index.get(character, UNK))
        return [BOS] + run[::-1]
    tokens = [BOS]
    for character in context:
        if HAN.fullmatch(character):
            tokens.append(index.get(character, UNK))
        elif character in SENTENCE_END:
            if tokens[-1] != BOS:
                tokens += [EOS, BOS]
        elif tokens[-1] not in (SEP, BOS):
            tokens.append(SEP)
    return tokens[-(limit + 1):]


def read_traces(run: Path):
    for line in (run / "host.stdout.log").read_text(encoding="utf-8").splitlines():
        if line.startswith("trace=language_decision "):
            yield json.loads(line.split(" ", 2)[2])


@torch.no_grad()
def score_batch(model, sequences: list[list[int]], starts: list[int], device) -> list[float]:
    length = max(len(sequence) for sequence in sequences)
    tokens = torch.full((len(sequences), length), PAD, dtype=torch.long)
    for row, sequence in enumerate(sequences):
        tokens[row, :len(sequence)] = torch.tensor(sequence)
    tokens = tokens.to(device)
    log_probabilities = F.log_softmax(model(tokens[:, :-1]).float(), dim=-1)
    scores = []
    for row, (sequence, start) in enumerate(zip(sequences, starts)):
        positions = torch.arange(start - 1, len(sequence) - 1, device=device)
        targets = tokens[row, start:len(sequence)]
        scores.append(log_probabilities[row, positions, targets].sum().item())
    return scores


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--run", type=Path, action="append", required=True, help="traced validation replay directory")
    parser.add_argument("--out", type=Path, required=True)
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
    jobs = []
    for run in args.run:
        for trace in read_traces(run):
            for candidate in trace["candidates"]:
                text = [index.get(character, UNK) for character in candidate["text"]]
                for mode in ("full", "clause"):
                    limit = min(args.context_characters, config["context"] - len(text) - 1)
                    prefix = context_tokens(trace["context"], index, mode, limit)
                    jobs.append(((run.name, trace["raw"], trace["context"], candidate["text"]), mode, prefix + text, len(prefix)))
    scores = {}
    for offset in range(0, len(jobs), args.batch):
        chunk = jobs[offset:offset + args.batch]
        values = score_batch(model, [job[2] for job in chunk], [job[3] for job in chunk], device)
        for (key, mode, _, _), value in zip(chunk, values):
            scores.setdefault(key, {})[mode] = value
    with args.out.open("x", encoding="utf-8") as output:
        for (run, raw, context, text), value in scores.items():
            output.write(json.dumps({"run": run, "raw": raw, "context": context, "text": text, **value}, ensure_ascii=False) + "\n")
    print(json.dumps({"candidates": len(scores), "device": str(device)}))


if __name__ == "__main__":
    main()
