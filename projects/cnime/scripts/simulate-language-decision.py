"""Replay the primary language decision offline from Host traces for validation-only calibration.

The simulator mirrors language_decision.rs on the traced candidate features. It is checked
against the actual Host predictions at the traced parameters before it is used to compare others.
"""
from __future__ import annotations

import argparse
import functools
import itertools
import json
from pathlib import Path

MAX_COMPLETE = 3
HAN = __import__("re").compile(r"[\u3400-\u4dbf\u4e00-\u9fff]")
# Optional offline feature (run name, raw, context, text) -> score, e.g. a neural language model.
EXTRA_FEATURE: dict = {}


def head_only(base, challenger):
    return (len(base) == len(challenger) and len(base) > 2 and base[2:] == challenger[2:]
            and base[:2] != challenger[:2])


@functools.cache
def trace_index(run: Path):
    """Traces keyed by request; parsed once per run because every grid point reads them."""
    traces = {(t["raw"], t["context"]): t for t in read_traces(run)}
    if EXTRA_FEATURE:
        for trace in traces.values():
            for candidate in trace["candidates"]:
                candidate["neural"] = EXTRA_FEATURE[(run.name, trace["raw"], trace["context"], candidate["text"])]
    return traces


def read_traces(run: Path):
    traces = []
    for line in (run / "host.stdout.log").read_text(encoding="utf-8").splitlines():
        if line.startswith("trace=language_decision "):
            traces.append(json.loads(line.split(" ", 2)[2]))
    return traces


def scorer(p):
    return lambda c: (c["lexical"] + p["language_weight"] * c["language"]
                      + p.get("association_weight", 0.0) * c.get("association", 0.0)
                      + p.get("neural_weight", 0.0) * c.get("neural", 0.0))


def exact_challenger(cands, p):
    """Index of the complete dictionary word a word-list input moves to the front, or None."""
    S = scorer(p)
    base = cands[0]
    if base["unknown"]:
        return None
    words = [i for i, c in enumerate(cands) if i > 0 and not c["unknown"] and c["source"] == "primary"
             and c["covered"] == len(c["text"]) and len(c["text"]) >= 2]
    if not words:
        return None
    best = max(words, key=lambda i: (S(cands[i]), -cands[i]["primary_rank"]))
    if S(cands[best]) - S(base) < p.get("exact_promotion_margin", p["promotion_margin"]):
        return None
    return best


def promote_exact(primary, cands, p):
    S = scorer(p)
    base = cands[0]
    best = exact_challenger(cands, p)
    if best is None:
        return primary
    position = cands[best]["primary_rank"]
    yielding = max([c["primary_rank"] for c in cands if c["primary_rank"] is not None
                    and 0 < c["primary_rank"] < MAX_COMPLETE and c["primary_rank"] != position
                    and not c["unknown"] and c["covered"] == len(c["text"])
                    and S(c) - S(base) >= p.get("exact_promotion_margin", p["promotion_margin"])], default=0)
    result = list(primary)
    moved = result.pop(position)
    result.insert(0, moved)
    if yielding > 0:
        old = result.pop(1)
        result.insert(min(yielding + 1 if yielding < position else yielding, len(result)), old)
    return result


def promotion_choice(trace, cands, p):
    """Index of the first choice of a composed input (0 keeps the current first)."""
    S = scorer(p)
    base = cands[0]
    if base["unknown"]:
        return 0
    frag = p["fragmentation_margin"]

    def dominates(c):
        return c["source"] == "primary" or all(
            o["source"] != "primary" or o["covered"] <= c["covered"] or S(c) - S(o) >= frag for o in cands)

    for i in sorted(range(len(cands)), key=lambda i: (-S(cands[i]), i)):
        if i == 0:
            break
        c = cands[i]
        lead = S(c) - S(base)
        if lead < p["promotion_margin"]:
            break
        required = p["promotion_margin"] + (frag if c["covered"] < base["covered"] else 0.0)
        context = trace["context"]
        if not (context and HAN.fullmatch(context[-1])) and head_only(base["text"], c["text"]):
            required += p.get("head_margin_without_context", 0.0)
        if not c["unknown"] and lead >= required and dominates(c):
            return i
    return 0


# The n-gram-only parameters the Host falls back to without a usable neural model; with the model
# they guard the first choice (language_decision.rs `keeps_ngram_first`).
NGRAM_ONLY = {"language_weight": 1.0, "promotion_margin": 2.0, "neural_weight": 0.0}


def simulate(trace, p):
    primary = [(item["text"], item["consumed"]) for item in trace["primary"]]
    full = len(trace["raw"])
    if not trace["base_scored"] or trace.get("held_by_dictionary") or trace.get("homepage_locked"):
        return primary
    cands = trace["candidates"]
    if p.get("neural_weight", 0.0) > 0.0 and trace.get("neural_applied") is False:
        # The Host did not score this request (e.g. nothing but the first fit the tree budget).
        p = {**p, **NGRAM_ONLY}
    S = scorer(p)
    base = cands[0]
    first_locked = trace.get("first_locked", False)
    # Host default 1.0; an explicit None disables the guard (offline comparison only).
    margin = p.get("neural_override_margin", 1.0)
    guard = {**p, **NGRAM_ONLY} if p.get("neural_weight", 0.0) > 0.0 and margin is not None else None

    def keeps_ngram_first(first, guarded):
        return guarded not in (None, 0) and guarded != first and S(cands[first]) - S(cands[guarded]) < margin

    if trace["exact"]:
        if base["unknown"] or first_locked:
            return primary
        if guard and keeps_ngram_first(exact_challenger(cands, p) or 0, exact_challenger(cands, guard)):
            return promote_exact(primary, cands, guard)
        return promote_exact(primary, cands, p)

    frag = p["fragmentation_margin"]
    top = 0
    if not first_locked:
        top = promotion_choice(trace, cands, p)
        if guard:
            guarded = promotion_choice(trace, cands, guard)
            if keeps_ngram_first(top, guarded):
                top = guarded
    top_score = S(cands[top])
    best_cover = max([c["covered"] for c in cands if c["source"] == "primary"], default=0)
    ordering = lambda c: S(c) - (frag if c["source"] != "primary" and c["covered"] < best_cover else 0.0)
    kept = [i for i, c in enumerate(cands) if i != top and c["source"] == "primary"]
    scored_texts = {c["text"] for c in cands}
    first_partial = next((i for i, (t, n) in enumerate(primary) if n != full), len(primary))
    unscored = [(i, t, n) for i, (t, n) in enumerate(primary) if n == full and t not in scored_texts]
    unscored_head = [(t, n) for i, t, n in unscored if i < first_partial]
    unscored_tail = {i for i, t, n in unscored if i >= first_partial}
    shown_complete = sum(1 for t, n in primary[:first_partial] if n == full)
    capacity = max(0, max(MAX_COMPLETE, shown_complete) - 1 - len(unscored_head))
    protected = 0 if (top != 0 and top_score - S(base) < p.get("fallback_window", 1e6)) else None
    recalled = [i for i in sorted(range(len(cands)), key=lambda i: (-ordering(cands[i]), i))
                if i != top and cands[i]["source"] != "primary" and not cands[i]["unknown"]
                and S(cands[i]) >= top_score - p["admission_window"]]

    def weakest():
        options = [(ordering(cands[i]), -i, pos) for pos, i in enumerate(kept)
                   if not cands[i]["unknown"] and i != protected]
        return min(options)[2] if options else None

    while len(kept) > capacity:
        pos = weakest()
        if pos is None:
            break
        kept.pop(pos)
    for i in recalled:
        if len(kept) < capacity:
            kept.append(i)
            continue
        pos = weakest()
        if pos is None or ordering(cands[i]) - ordering(cands[kept[pos]]) < p["displacement_margin"]:
            break
        kept[pos] = i
    kept.sort(key=lambda i: (-ordering(cands[i]), i))
    complete_texts = [cands[top]["text"]] + [cands[i]["text"] for i in kept]
    tail = [(t, n) for i, (t, n) in enumerate(primary) if n != full or i in unscored_tail]
    return [(t, full) for t in complete_texts] + unscored_head + tail


def evaluate(runs, parameters, cases_by_run, predictions_by_run, check=False):
    totals = {"top1": 0, "top3": 0, "base_top1": 0, "base_top3": 0, "fix1": 0, "harm1": 0, "harm3": 0, "cases": 0}
    mismatch = 0
    for run in runs:
        cases = cases_by_run[run]
        traces = trace_index(run)
        for case in cases.values():
            trace = traces.get((case["raw_pinyin"], case.get("context", "")))
            raw = case["raw_pinyin"]
            if trace is None:
                continue
            totals["cases"] += 1
            before = [(item["text"], item["consumed"]) for item in trace["primary"]]
            after = simulate(trace, parameters)
            rank = lambda items: next((i + 1 for i, (t, n) in enumerate(items) if t == case["target"] and n == len(raw)), 999)
            rb, ra = rank(before), rank(after)
            totals["base_top1"] += rb == 1; totals["base_top3"] += rb <= 3
            totals["top1"] += ra == 1; totals["top3"] += ra <= 3
            totals["fix1"] += ra == 1 and rb != 1; totals["harm1"] += rb == 1 and ra != 1
            totals["harm3"] += rb <= 3 < ra
            if check:
                actual = predictions_by_run[run].get(case["case_id"], {}).get("primary", [])
                actual_rank = next((i + 1 for i, c in enumerate(actual) if c["text"] == case["target"] and c["consumed_input_bytes"] == len(raw)), 999)
                mismatch += (min(actual_rank, 4) != min(ra, 4))
    return totals, mismatch


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", action="append", required=True, help="RUN_DIR=CASES_FILE (validation only)")
    parser.add_argument("--grid", action="store_true")
    parser.add_argument("--association-grid", action="store_true")
    parser.add_argument("--head-grid", action="store_true")
    parser.add_argument("--fallback-grid", action="store_true")
    parser.add_argument("--neural-scores", type=Path, help="JSONL from score-neural-candidates.py (validation traces)")
    parser.add_argument("--neural-mode", choices=["full", "clause"], default="full")
    parser.add_argument("--neural-grid", action="store_true")
    parser.add_argument("--check-parameters", type=json.loads, default={},
                        help="JSON overrides of the defaults the traced Host ran with, for the parity check "
                             "(e.g. the neural parameters when the Host loaded the neural model)")
    args = parser.parse_args()
    if args.neural_scores:
        for line in args.neural_scores.read_text(encoding="utf-8").splitlines():
            row = json.loads(line)
            EXTRA_FEATURE[(row["run"], row["raw"], row["context"], row["text"])] = row[args.neural_mode]
    runs, cases_by_run, predictions = [], {}, {}
    for item in args.run:
        run, cases = item.split("=", 1)
        run = Path(run)
        runs.append(run)
        rows = [json.loads(line) for line in Path(cases).read_text(encoding="utf-8").splitlines() if line.strip()]
        if any(row.get("split") not in (None, "validation") for row in rows):
            raise ValueError("calibration may only read validation cases")
        cases_by_run[run] = {row["case_id"]: row for row in rows}
        predictions[run] = {json.loads(line)["case_id"]: json.loads(line)
                            for line in (run / "predictions.jsonl").read_text(encoding="utf-8").splitlines()}
    default = {"language_weight": 1.0, "association_weight": 1.0, "promotion_margin": 2.0,
               "head_margin_without_context": 0.0, "fallback_window": 6.0,
               "exact_promotion_margin": 2.0, "fragmentation_margin": 3.0, "admission_window": 6.0,
               "displacement_margin": 3.0}
    totals, mismatch = evaluate(runs, {**default, **args.check_parameters}, cases_by_run, predictions, check=True)
    print(json.dumps({"traced": totals, "simulator_rank_mismatch": mismatch}))
    if args.fallback_grid:
        for window in [1e6, 12.0, 8.0, 6.0, 4.0, 3.0]:
            totals, _ = evaluate(runs, {**default, "fallback_window": window}, cases_by_run, predictions)
            print(json.dumps({"fallback_window": window, "totals": totals}))
    if args.head_grid:
        for margin in [0.0, 1.0, 2.0, 3.0, 4.0, 6.0]:
            totals, _ = evaluate(runs, {**default, "head_margin_without_context": margin}, cases_by_run, predictions)
            print(json.dumps({"head_margin_without_context": margin, "totals": totals}))
    if args.association_grid:
        for mu in [0.0, 0.5, 0.75, 1.0, 1.5, 2.0]:
            totals, _ = evaluate(runs, {**default, "association_weight": mu}, cases_by_run, predictions)
            print(json.dumps({"association_weight": mu, "totals": totals}))
    objective = lambda t: t["top1"] - 3 * t["harm1"] + t["top3"] - 3 * t["harm3"]
    if args.neural_grid:
        if not EXTRA_FEATURE:
            raise ValueError("--neural-grid needs --neural-scores")
        rows = []
        for nu, lam, tau in itertools.product([0.0, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5],
                                              [0.0, 0.25, 0.5, 0.75, 1.0], [1.0, 1.5, 2.0, 2.5, 3.0]):
            params = {**default, "neural_weight": nu, "language_weight": lam, "promotion_margin": tau}
            totals, _ = evaluate(runs, params, cases_by_run, predictions)
            rows.append((params, totals))
        rows.sort(key=lambda row: objective(row[1]), reverse=True)
        for params, totals in rows[:20]:
            print(json.dumps({"neural_weight": params["neural_weight"], "language_weight": params["language_weight"],
                              "promotion_margin": params["promotion_margin"], "objective": objective(totals),
                              "totals": totals}))
        best = rows[0][0]
        for run in runs:
            base_totals, _ = evaluate([run], default, cases_by_run, predictions)
            best_totals, _ = evaluate([run], best, cases_by_run, predictions)
            print(json.dumps({"run": run.name, "default": base_totals, "best": best_totals}))
    if not args.grid:
        return
    rows = []
    for w, tau, tau_exact, frag, window, disp in itertools.product(
            [0.75, 1.0, 1.25, 1.5], [0.5, 1.0, 1.5, 2.0], [1.0, 1.5, 2.0, 3.0], [2.0, 3.0, 4.0], [3.0, 4.0, 6.0], [1.0, 2.0, 3.0]):
        params = {**default, "language_weight": w, "promotion_margin": tau, "exact_promotion_margin": tau_exact,
                  "fragmentation_margin": frag, "admission_window": window, "displacement_margin": disp}
        totals, _ = evaluate(runs, params, cases_by_run, predictions)
        rows.append((params, totals))
    rows.sort(key=lambda row: (row[1]["top1"] - 3 * row[1]["harm1"] + row[1]["top3"] - 3 * row[1]["harm3"]), reverse=True)
    for params, totals in rows[:15]:
        print(json.dumps({"params": params, "totals": totals}))


if __name__ == "__main__":
    main()
