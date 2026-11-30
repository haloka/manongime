"""Train the decision ranker of one mode from traced replays of ranking cases (docs/111).

Inputs: the cases of `build-ranking-cases.py` (general-corpus validation bucket, unseen by every base
model) and a replay of them with the generation the ranker will ship with
(`run-language-decision-lab.py replay --trace`, `--enhanced-model` for the enhanced mode). Each traced
request whose decision layer may change the first and whose target is among the scored candidates
is one training group; the features are `cnime_train.decision_ranker.request_matrix` with the
shipped first as the rules' first.

Kinds: `logit` (conditional logit over a request's candidates, L2 `--alpha`, standardized features)
or `lgbm` (LightGBM lambdarank, `--leaves`, deterministic with `--seed`, early stopping on 10% of the
requests). Writes OUT/ranker.json for `attach-decision-ranker.py` (and OUT/model.txt for LightGBM).
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.decision_ranker import MODE_WEIGHTS, eligible, feature_names, request_matrix


def active(trace: dict) -> bool:
    """The decision layer may change the first of this request (the ranker's own conditions)."""
    return (bool(trace.get("candidates")) and trace.get("base_scored", True) and not trace.get("held_by_dictionary")
            and not trace.get("homepage_locked") and not trace.get("first_locked") and not trace.get("lone_pronoun"))


def load_requests(run: Path, cases_path: Path, mode: str, p2c: bool = False, lattice: bool = False,
                  r2l: bool = False) -> list[dict]:
    traces = {}
    with (run / "host.stdout.log").open(encoding="utf-8") as stream:
        for line in stream:
            if line.startswith("trace=language_decision"):
                trace = json.loads(line[line.index("{"):])
                traces[(trace["raw"], trace["context"])] = trace
    predictions = {}
    with (run / "predictions.jsonl").open(encoding="utf-8") as stream:
        for line in stream:
            row = json.loads(line)
            predictions[row["case_id"]] = row
    requests = []
    for line in cases_path.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        case = json.loads(line)
        prediction = predictions.get(case["case_id"])
        trace = traces.get((case["raw_pinyin"], case.get("context", "")))
        if prediction is None or trace is None or not active(trace):
            continue
        first = prediction["primary"][0] if prediction["primary"] else None
        shipped = first["text"] if first and first["consumed_input_bytes"] == len(case["raw_pinyin"]) else None
        texts = [c["text"] for c in trace["candidates"]]
        if case["target"] not in texts:
            continue
        # A shipped first outside the scored candidates (a later layer chose it) marks no rules' first.
        shipped_index = texts.index(shipped) if shipped in texts else None
        requests.append({"X": request_matrix(trace, MODE_WEIGHTS[mode], shipped_index, p2c=p2c, lattice=lattice,
                                             r2l=r2l),
                         "label": texts.index(case["target"]), "eligible": eligible(trace)})
    return requests


def fit_logit(requests: list[dict], alpha: float) -> dict:
    import scipy.optimize
    X = np.concatenate([r["X"] for r in requests])
    mean, std = X.mean(axis=0), X.std(axis=0)
    std[std == 0] = 1.0
    Z = (X - mean) / std
    sizes = np.array([len(r["X"]) for r in requests])
    starts = np.concatenate([[0], np.cumsum(sizes)[:-1]])
    labels = starts + np.array([r["label"] for r in requests])
    target_rows = Z[labels].sum(axis=0)
    groups = len(requests)

    def objective(w):
        s = Z @ w
        s = s - np.repeat(np.maximum.reduceat(s, starts), sizes)
        e = np.exp(s)
        total = np.add.reduceat(e, starts)
        p = e / np.repeat(total, sizes)
        loss = -(s[labels] - np.log(total)).sum() / groups
        grad = (Z.T @ p - target_rows) / groups
        return loss + 0.5 * alpha * w @ w, grad + alpha * w

    result = scipy.optimize.minimize(objective, np.zeros(X.shape[1]), jac=True, method="L-BFGS-B",
                                     options={"maxiter": 500})
    return {"kind": "logit", "weights": [float(v) for v in result.x / std],
            "bias": float(-(mean / std) @ result.x)}


def fit_lgbm(requests: list[dict], leaves: int, seed: int, out: Path, names: list[str]) -> dict:
    import lightgbm as lgb
    order = np.arange(len(requests))
    np.random.default_rng(20261008).shuffle(order)
    cut = int(len(order) * 0.9)

    def dataset(indices):
        X = np.concatenate([requests[i]["X"] for i in indices])
        y = np.concatenate([np.eye(len(requests[i]["X"]))[requests[i]["label"]] for i in indices])
        return lgb.Dataset(X, y, group=[len(requests[i]["X"]) for i in indices], feature_name=names,
                           free_raw_data=False)

    params = {"objective": "lambdarank", "metric": "ndcg", "ndcg_eval_at": [1], "verbosity": -1,
              "lambdarank_truncation_level": 10, "num_leaves": leaves, "learning_rate": 0.05, "min_data_in_leaf": 50,
              "feature_fraction": 0.9, "bagging_fraction": 0.8, "bagging_freq": 1, "seed": seed,
              "deterministic": True, "force_row_wise": True, "num_threads": 4}
    booster = lgb.train(params, dataset(order[:cut]), num_boost_round=2000, valid_sets=[dataset(order[cut:])],
                        callbacks=[lgb.early_stopping(50, verbose=False)])
    booster.save_model(str(out / "model.txt"), num_iteration=booster.best_iteration)
    dump = booster.dump_model(num_iteration=booster.best_iteration)
    return {"kind": "lgbm", "best_iteration": booster.best_iteration, "trees": dump["tree_info"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=["base", "enh"], required=True)
    parser.add_argument("--kind", choices=["logit", "lgbm"], required=True)
    parser.add_argument("--cases", type=Path, required=True, help="ranking cases (build-ranking-cases.py)")
    parser.add_argument("--run", type=Path, required=True, help="traced replay of the cases")
    parser.add_argument("--margin", type=float, required=True)
    parser.add_argument("--word-margin", type=float, help="margin of homophone word lists (default: --margin)")
    parser.add_argument("--alpha", type=float, default=1e-2)
    parser.add_argument("--leaves", type=int, default=15)
    parser.add_argument("--seed", type=int, default=20261008)
    parser.add_argument("--p2c", action="store_true", help="add the pinyin-to-character features (traced p2c)")
    parser.add_argument("--lattice", action="store_true", help="also add the lattice features (traced lattice; needs --p2c)")
    parser.add_argument("--r2l", action="store_true",
                        help="also add the right-to-left P2C features (traced p2c_r2l; needs --p2c)")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if (args.lattice or args.r2l) and not args.p2c:
        raise SystemExit("--lattice and --r2l need --p2c")
    requests = load_requests(args.run, args.cases, args.mode, args.p2c, args.lattice, args.r2l)
    names = feature_names(args.p2c * 1 + args.lattice * 2 + args.r2l * 4)
    if not requests:
        raise SystemExit("no training requests")
    args.out.mkdir(parents=True, exist_ok=True)
    payload = (fit_logit(requests, args.alpha) if args.kind == "logit"
               else fit_lgbm(requests, args.leaves, args.seed, args.out, names))
    margins = {"margin": args.margin, "word_margin": args.margin if args.word_margin is None else args.word_margin}
    (args.out / "ranker.json").write_text(json.dumps({"features": names, **margins, **payload}),
                                          encoding="utf-8")
    print(json.dumps({"requests": len(requests), "kind": args.kind, "mode": args.mode,
                      "iterations": payload.get("best_iteration")}))


if __name__ == "__main__":
    main()
