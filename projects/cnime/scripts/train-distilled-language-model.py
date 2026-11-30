"""Candidate-level distillation of the character Transformer language model (docs/106).

The student starts from a model.pt of train-neural-language-model.py and keeps its architecture,
vocabulary and context encoding, so export-neural-language-model.py and the Host read it unchanged.
Each step mixes two losses:

* the language-model loss on training-stream windows (the same stream and encoding as the original
  training), so the student stays a calibrated character model for every candidate it scores;
* a listwise loss on simulated typing requests: for each request the student's log P(candidate |
  context), summed over the candidate characters exactly like the Host's prefix-tree pass, is pushed
  towards the teacher's distribution over the same candidates, KL(softmax(t / T) || softmax(s / T)) T^2.

Only distillation requests sampled from the training stream are read (build-distillation-requests.py);
the validation stream and held-out distillation requests only choose the checkpoint.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import random
import time

import numpy as np
import torch
import torch.nn.functional as F

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("neural_train", HERE / "train-neural-language-model.py")
neural = importlib.util.module_from_spec(spec)
spec.loader.exec_module(neural)
spec = importlib.util.spec_from_file_location("neural_score", HERE / "score-neural-candidates.py")
scoring = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scoring)
UNK = neural.UNK
CONTEXT_CHARACTERS = 64


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def load_requests(path: Path, index: dict[str, int], context_window: int):
    """Encode distillation records {context, texts, teacher} like score-neural-candidates.py ('full')."""
    requests = []
    for line in path.read_text(encoding="utf-8").splitlines():
        row = json.loads(line)
        texts = [[index.get(character, UNK) for character in text] for text in row["texts"]]
        if len(texts) < 2 or max(map(len, texts)) > context_window - 2:
            continue
        limit = min(CONTEXT_CHARACTERS, context_window - max(map(len, texts)) - 1)
        prefix = scoring.context_tokens(row["context"], index, "full", limit)
        evidence = None
        if "lexical" in row:
            evidence = np.stack([np.asarray(row[name], dtype=np.float32) for name in ("lexical", "language", "association")])
        requests.append((prefix, texts, np.asarray(row["teacher"], dtype=np.float32), evidence))
    return requests


def hidden_states(model, tokens):
    """The model's final normalized hidden states (its forward pass without the output layer)."""
    positions = torch.arange(tokens.size(1), device=tokens.device)
    x = model.embed(tokens) + model.position(positions)
    for block in model.blocks:
        x = block(x)
    return model.norm(x)


def student_scores(model, batch, device):
    """Sum of log P(candidate token | path) for every candidate row of the batch, grouped per request.
    The output layer only runs at candidate positions (rows times vocabulary would not fit)."""
    rows, starts = [], []
    for prefix, texts, _, _ in batch:
        for text in texts:
            rows.append(prefix + text)
            starts.append(len(prefix))
    width = max(map(len, rows))
    tokens = torch.full((len(rows), width), neural.PAD, dtype=torch.long)
    for i, row in enumerate(rows):
        tokens[i, :len(row)] = torch.tensor(row)
    tokens = tokens.to(device)
    hidden = hidden_states(model, tokens[:, :-1])
    owner, position, target = [], [], []
    for i, (row, start) in enumerate(zip(rows, starts)):
        for p in range(start - 1, len(row) - 1):
            owner.append(i)
            position.append(p)
            target.append(row[p + 1])
    owner = torch.tensor(owner, device=device)
    position = torch.tensor(position, device=device)
    target = torch.tensor(target, device=device)
    log_probabilities = F.log_softmax(model.head(hidden[owner, position]).float(), dim=-1)
    picked = log_probabilities.gather(1, target[:, None])[:, 0]
    sums = torch.zeros(len(rows), device=device).index_add(0, owner, picked)
    groups, offset = [], 0
    for _, texts, _, _ in batch:
        groups.append(sums[offset:offset + len(texts)])
        offset += len(texts)
    return groups


def decision_scores(scores, evidence, weights, device):
    """With decision weights (dictionary, 4-gram, association, neural), the ranking the decision layer
    would compute from the trace's n-gram evidence plus the student's score; otherwise the student alone."""
    if weights is None or evidence is None:
        return scores
    fixed = torch.from_numpy(weights[0] * evidence[0] + weights[1] * evidence[1] + weights[2] * evidence[2]).to(device)
    return fixed + weights[3] * scores


def listwise_loss(groups, batch, temperature, device, weights=None):
    total = 0.0
    for scores, (_, _, teacher, evidence) in zip(groups, batch):
        target = torch.softmax(torch.from_numpy(teacher).to(device) / temperature, dim=0)
        combined = decision_scores(scores, evidence, weights, device)
        total = total + F.kl_div(F.log_softmax(combined / temperature, dim=0), target, reduction="sum")
    return total * temperature ** 2 / len(batch)


@torch.no_grad()
def agreement(model, requests, device, weights=None, batch_size=64):
    """Share of held-out requests where the student's (with weights, the decision's) best candidate is
    the teacher's best, and the mean listwise loss at T=1."""
    model.eval()
    same, loss = 0, 0.0
    for offset in range(0, len(requests), batch_size):
        batch = requests[offset:offset + batch_size]
        groups = student_scores(model, batch, device)
        for scores, (_, _, teacher, evidence) in zip(groups, batch):
            combined = decision_scores(scores, evidence, weights, device)
            same += int(combined.argmax().item() == int(np.argmax(teacher)))
        loss += listwise_loss(groups, batch, 1.0, device, weights).item() * len(batch)
    model.train()
    return same / max(1, len(requests)), loss / max(1, len(requests))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--init", type=Path, required=True, help="model.pt to start from")
    parser.add_argument("--corpus", type=Path, required=True, help="directory with train/validation.sentences.txt")
    parser.add_argument("--distill", type=Path, required=True, help="distillation records from the training stream")
    parser.add_argument("--heldout", type=Path, required=True, help="held-out distillation records (checkpoint choice)")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--steps", type=int, default=4000)
    parser.add_argument("--learning-rate", type=float, default=2e-4)
    parser.add_argument("--warmup", type=int, default=200)
    parser.add_argument("--lm-batch", type=int, default=48)
    parser.add_argument("--distill-batch", type=int, default=32)
    parser.add_argument("--distill-weight", type=float, default=1.0)
    parser.add_argument("--temperature", type=float, default=1.5)
    parser.add_argument("--evaluate-every", type=int, default=500)
    parser.add_argument("--validation-windows", type=int, default=2000)
    parser.add_argument("--seed", type=int, default=20261006)
    parser.add_argument("--device", default="cuda", help="cuda for training; cpu only for smoke tests")
    parser.add_argument("--decision-weights", help="dictionary,4-gram,association,neural weights: train the "
                        "decision's ranking (records need attach-ngram-features.py) instead of the student alone")
    args = parser.parse_args()
    torch.manual_seed(args.seed)
    rng = np.random.default_rng(args.seed)
    shuffle = random.Random(args.seed)
    device = torch.device(args.device)
    weights = [float(x) for x in args.decision_weights.split(",")] if args.decision_weights else None
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    checkpoint = torch.load(args.init, map_location="cpu")
    config, vocabulary = checkpoint["config"], checkpoint["vocabulary"]
    index = {character: position for position, character in enumerate(vocabulary)}
    model = neural.CharacterLanguageModel(config["vocabulary"], config["width"], config["layers"], config["heads"],
                                          config["hidden"], config["context"], config["dropout"])
    model.load_state_dict(checkpoint["state"])
    model.to(device).train()
    train = neural.encode(args.corpus / "train.sentences.txt", index)
    validation = neural.encode(args.corpus / "validation.sentences.txt", index)
    distill = load_requests(args.distill, index, config["context"])
    heldout = load_requests(args.heldout, index, config["context"])
    validation_starts = np.random.default_rng(args.seed + 1).integers(0, validation.size - config["context"] - 1,
                                                                      args.validation_windows)
    decay = [p for p in model.parameters() if p.dim() >= 2]
    plain = [p for p in model.parameters() if p.dim() < 2]
    optimizer = torch.optim.AdamW([{"params": decay, "weight_decay": 0.1}, {"params": plain, "weight_decay": 0.0}],
                                  lr=args.learning_rate, betas=(0.9, 0.95))
    start_bits = neural.evaluate(model, validation, validation_starts, config["context"], device, 64, False)
    start_agreement, start_kd = agreement(model, heldout, device, weights)
    history = [{"step": 0, "validation_bits_per_token": round(start_bits, 4), "heldout_teacher_top1": round(start_agreement, 4),
                "heldout_listwise": round(start_kd, 4)}]
    print(json.dumps({"train_tokens": int(train.size), "distill_requests": len(distill), "heldout_requests": len(heldout),
                      **history[0]}), flush=True)
    order, cursor = list(range(len(distill))), len(distill)
    best, last = None, time.monotonic()
    for step in range(1, args.steps + 1):
        scale = min(1.0, step / args.warmup) * (0.1 + 0.9 * 0.5 * (1 + math.cos(math.pi * step / args.steps)))
        for group in optimizer.param_groups:
            group["lr"] = args.learning_rate * scale
        inputs, targets = neural.windows(train, rng.integers(0, train.size - config["context"] - 1, args.lm_batch),
                                         config["context"], device)
        lm_loss = F.cross_entropy(model(inputs).reshape(-1, config["vocabulary"]).float(), targets.reshape(-1))
        if cursor + args.distill_batch > len(order):
            shuffle.shuffle(order)
            cursor = 0
        batch = [distill[i] for i in order[cursor:cursor + args.distill_batch]]
        cursor += args.distill_batch
        kd_loss = listwise_loss(student_scores(model, batch, device), batch, args.temperature, device, weights)
        loss = lm_loss + args.distill_weight * kd_loss
        optimizer.zero_grad(set_to_none=True)
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        optimizer.step()
        if step % args.evaluate_every == 0 or step == args.steps:
            bits = neural.evaluate(model, validation, validation_starts, config["context"], device, 64, False)
            same, kd = agreement(model, heldout, device, weights)
            now = time.monotonic()
            row = {"step": step, "lm_loss": round(lm_loss.item(), 4), "kd_loss": round(kd_loss.item(), 4),
                   "validation_bits_per_token": round(bits, 4), "heldout_teacher_top1": round(same, 4),
                   "heldout_listwise": round(kd, 4), "seconds": round(now - started), "step_seconds": round((now - last) / args.evaluate_every, 3)}
            last = now
            history.append(row)
            print(json.dumps(row), flush=True)
            torch.save({"config": config, "vocabulary": vocabulary, "state": model.state_dict(), "step": step,
                        "validation_bits_per_token": bits, "heldout_teacher_top1": same},
                       args.out / f"model-step{step}.pt")
            if best is None or kd < best[1]:
                best = (step, kd)
    final = torch.load(args.out / f"model-step{best[0]}.pt", map_location="cpu")
    torch.save(final, args.out / "model.pt")
    report = {"schema": "cnime-neural-distillation-v1", "init": str(args.init.resolve()), "init_sha256": digest(args.init),
              "distill": str(args.distill.resolve()), "distill_sha256": digest(args.distill),
              "heldout_sha256": digest(args.heldout), "corpus_report_sha256": digest(args.corpus / "corpus-report.json"),
              "training": {k: getattr(args, k) for k in ("steps", "learning_rate", "warmup", "lm_batch", "distill_batch",
                                                       "distill_weight", "temperature", "seed", "decision_weights")},
              "chosen_step": best[0], "chosen_by": "lowest held-out listwise loss", "history": history,
              "test_used": False, "device": torch.cuda.get_device_name(0) if device.type == "cuda" else "cpu", "seconds": round(time.monotonic() - started)}
    (args.out / "training-report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"chosen_step": best[0], "heldout_listwise": best[1]}), flush=True)


if __name__ == "__main__":
    main()
