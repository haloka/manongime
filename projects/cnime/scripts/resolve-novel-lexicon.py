#!/usr/bin/env python3
"""Resolve novel lexicon candidates with contextual boundaries and G2PW."""

from __future__ import annotations

import argparse
import csv
import hashlib
import importlib.util
import json
import math
import re
import sys
from collections import Counter, deque
from datetime import datetime, timezone
from pathlib import Path
from types import ModuleType

from cnime_train.g2pw_onnx import G2PWOnnx


TONE_RE = re.compile(r"[1-5]$")
NON_LEXICAL_START = set("一二三四五六七八九十百千万几数多半整各每两")
NON_LEXICAL_END = set("个只枚具艘架尊缕株寸斤米处余")


def load_script(path: Path, name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest().upper()


class AhoMatcher:
    """Small deterministic Aho-Corasick matcher for the candidate set."""

    def __init__(self, terms: list[str]) -> None:
        self.edges: list[dict[str, int]] = [{}]
        self.failure = [0]
        self.outputs: list[list[str]] = [[]]
        for term in sorted(set(terms)):
            state = 0
            for char in term:
                next_state = self.edges[state].get(char)
                if next_state is None:
                    next_state = len(self.edges)
                    self.edges[state][char] = next_state
                    self.edges.append({})
                    self.failure.append(0)
                    self.outputs.append([])
                state = next_state
            self.outputs[state].append(term)
        queue: deque[int] = deque(self.edges[0].values())
        while queue:
            state = queue.popleft()
            for char, target in self.edges[state].items():
                queue.append(target)
                fallback = self.failure[state]
                while fallback and char not in self.edges[fallback]:
                    fallback = self.failure[fallback]
                self.failure[target] = self.edges[fallback].get(char, 0)
                self.outputs[target].extend(self.outputs[self.failure[target]])

    def finditer(self, text: str):
        state = 0
        for end, char in enumerate(text, start=1):
            while state and char not in self.edges[state]:
                state = self.failure[state]
            state = self.edges[state].get(char, 0)
            for term in self.outputs[state]:
                yield term, end - len(term), end


def select_vote(values: list[str]) -> tuple[str | None, float, dict[str, int]]:
    votes = Counter(values)
    if not votes:
        return None, 0.0, {}
    winner, count = sorted(votes.items(), key=lambda row: (-row[1], row[0]))[0]
    return winner, count / len(values), dict(sorted(votes.items()))


def strip_tones(values: tuple[str | None, ...]) -> str | None:
    if any(value is None for value in values):
        return None
    return " ".join(TONE_RE.sub("", value or "") for value in values)


def contextual_token_match(
    text: str, start: int, end: int, jieba_module: ModuleType
) -> bool:
    return any(
        token_start == start and token_end == end
        for _, token_start, token_end in jieba_module.tokenize(text, HMM=False)
    )


def clip_context(sentence: str, start: int, end: int, radius: int = 32) -> tuple[str, int]:
    clip_start = max(0, start - radius)
    clip_end = min(len(sentence), end + radius)
    return sentence[clip_start:clip_end], start - clip_start


def load_project_denylist(path: Path) -> dict[str, str]:
    with path.open(encoding="utf-8", newline="") as source:
        return {
            row["term"]: row["reason"]
            for row in csv.DictReader(source, delimiter="\t")
            if row.get("term")
        }


def embedded_policy_term(term: str, policy_terms: set[str]) -> str | None:
    matches = [value for value in policy_terms if value in term]
    return sorted(matches, key=lambda value: (-len(value), value))[0] if matches else None


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--candidates", required=True, type=Path)
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--audit", required=True, type=Path)
    parser.add_argument("--prepared-manifest", required=True, type=Path)
    parser.add_argument("--base-source", required=True, type=Path)
    parser.add_argument("--project-denylist", required=True, type=Path)
    parser.add_argument("--model-dir", required=True, type=Path)
    parser.add_argument("--vocab", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--maximum-contexts", type=int, default=12)
    parser.add_argument("--minimum-contexts", type=int, default=3)
    parser.add_argument("--minimum-boundary-share", type=float, default=0.90)
    parser.add_argument("--minimum-pronunciation-share", type=float, default=0.90)
    args = parser.parse_args()

    if args.out.exists():
        raise FileExistsError(f"output already exists: {args.out}")
    with args.candidates.open(encoding="utf-8", newline="") as source:
        rows = list(csv.DictReader(source, delimiter="\t"))
    if not rows:
        raise ValueError("candidate file is empty")
    row_by_term = {row["term"]: row for row in rows}

    script_directory = Path(__file__).parent
    miner = load_script(script_directory / "mine-novel-lexicon.py", "cnime_novel_miner")
    audit_module = load_script(script_directory / "audit-corpus.py", "cnime_novel_audit")
    prepare_module = load_script(script_directory / "prepare-corpus.py", "cnime_novel_prepare")
    base_terms, policy_terms = miner.load_base_terms(args.base_source)
    project_denylist = load_project_denylist(args.project_denylist)
    embedded_policy = {
        term: embedded_policy_term(term, policy_terms)
        for term in row_by_term
    }
    eligible_terms = [
        term
        for term in row_by_term
        if term not in base_terms
        and embedded_policy[term] is None
        and term not in project_denylist
    ]
    matcher = AhoMatcher(eligible_terms)

    audit = json.loads(args.audit.read_text(encoding="utf-8"))
    prepared = json.loads(args.prepared_manifest.read_text(encoding="utf-8"))
    if audit["source_content_id"] != prepared["source_content_id"]:
        raise ValueError("audit and prepared manifest source IDs differ")
    audit_rows = {str(row["path"]): row for row in audit["files"]}
    train_rows = [row for row in prepared["sources"] if row["split"] == "train"]

    import jieba

    jieba.initialize()
    contexts: dict[str, list[dict[str, object]]] = {
        term: [] for term in eligible_terms
    }
    for work_index, work in enumerate(
        sorted(train_rows, key=lambda row: str(row["path"])), start=1
    ):
        work_seen: set[str] = set()
        for sentence in miner.iter_sentences(
            args.source,
            audit_rows[str(work["path"])],
            audit_module,
            prepare_module,
        ):
            for term, start, end in matcher.finditer(sentence):
                if term in work_seen or len(contexts[term]) >= args.maximum_contexts:
                    continue
                text, local_start = clip_context(sentence, start, end)
                contexts[term].append(
                    {
                        "work": str(work["path"]),
                        "author": str(work["author_group"]),
                        "text": text,
                        "start": local_start,
                        "end": local_start + len(term),
                        "token_boundary": contextual_token_match(
                            text, local_start, local_start + len(term), jieba
                        ),
                    }
                )
                work_seen.add(term)
        print(
            f"[{work_index}/{len(train_rows)}] contexts collected from {work['path']}",
            file=sys.stderr,
        )

    flat_contexts: list[tuple[str, dict[str, object]]] = []
    for term in eligible_terms:
        flat_contexts.extend((term, context) for context in contexts[term])
    converter = G2PWOnnx(args.model_dir, args.vocab)
    predictions = converter.convert(
        [str(context["text"]) for _, context in flat_contexts],
        query_positions=[
            range(int(context["start"]), int(context["end"]))
            for _, context in flat_contexts
        ],
    )
    for (term, context), prediction in zip(flat_contexts, predictions):
        start = int(context["start"])
        end = int(context["end"])
        selected = prediction.pinyin[start:end]
        selected_confidence = prediction.confidence[start:end]
        context["pinyin_toned"] = list(selected)
        context["pinyin"] = strip_tones(selected)
        context["minimum_confidence"] = (
            min(value for value in selected_confidence if value is not None)
            if all(value is not None for value in selected_confidence)
            else None
        )

    accepted: list[dict[str, object]] = []
    review: list[dict[str, object]] = []
    rejected: list[dict[str, object]] = []
    for term, row in row_by_term.items():
        if term in base_terms:
            rejected.append({**row, "reason": "already-in-base"})
            continue
        if embedded_policy[term] is not None:
            rejected.append(
                {
                    **row,
                    "reason": f"base-policy-denylist:{embedded_policy[term]}",
                }
            )
            continue
        if term in project_denylist:
            rejected.append(
                {
                    **row,
                    "reason": f"project-denylist:{project_denylist[term]}",
                }
            )
            continue
        term_contexts = contexts[term]
        valid_pinyin = [
            str(context["pinyin"])
            for context in term_contexts
            if context.get("pinyin") is not None
        ]
        winner, pronunciation_share, votes = select_vote(valid_pinyin)
        boundary_matches = sum(bool(context["token_boundary"]) for context in term_contexts)
        boundary_share = boundary_matches / len(term_contexts) if term_contexts else 0.0
        authors = len({str(context["author"]) for context in term_contexts})
        decision = {
            **row,
            "pinyin": winner or "",
            "contexts": len(term_contexts),
            "context_authors": authors,
            "boundary_share": round(boundary_share, 6),
            "pronunciation_share": round(pronunciation_share, 6),
            "pronunciation_votes": json.dumps(votes, ensure_ascii=False, sort_keys=True),
        }
        reasons = []
        if len(term) != 2:
            reasons.append("first-pass-length-review")
        if term[0] in NON_LEXICAL_START or term[-1] in NON_LEXICAL_END:
            reasons.append("compositional-number-or-classifier")
        if len(term_contexts) < args.minimum_contexts or authors < 2:
            reasons.append("insufficient-contexts")
        if boundary_share < args.minimum_boundary_share:
            reasons.append("weak-contextual-word-boundary")
        if winner is None:
            reasons.append("unresolved-pronunciation")
        elif pronunciation_share < args.minimum_pronunciation_share:
            reasons.append("ambiguous-pronunciation")
        if reasons:
            decision["reason"] = ",".join(reasons)
            review.append(decision)
        else:
            decision["weight"] = round(1000 * math.log1p(int(row["tf"])))
            accepted.append(decision)

    accepted.sort(key=lambda row: (-float(row["score"]), str(row["term"])))
    review.sort(key=lambda row: (-float(row["score"]), str(row["term"])))
    rejected.sort(key=lambda row: (-float(row["score"]), str(row["term"])))
    args.out.mkdir(parents=True)

    resolved_fields = [
        "term",
        "pinyin",
        "weight",
        "length",
        "tf",
        "work_df",
        "author_df",
        "min_npmi",
        "max_work_share",
        "contexts",
        "context_authors",
        "boundary_share",
        "pronunciation_share",
        "pronunciation_votes",
    ]
    review_fields = [
        "term",
        "reason",
        "pinyin",
        "length",
        "tf",
        "work_df",
        "author_df",
        "min_npmi",
        "max_work_share",
        "contexts",
        "context_authors",
        "boundary_share",
        "pronunciation_share",
        "pronunciation_votes",
    ]

    def write_tsv(path: Path, fields: list[str], values: list[dict[str, object]]) -> None:
        with path.open("w", encoding="utf-8", newline="") as output:
            writer = csv.DictWriter(
                output,
                fieldnames=fields,
                delimiter="\t",
                extrasaction="ignore",
                lineterminator="\n",
            )
            writer.writeheader()
            writer.writerows(values)

    write_tsv(args.out / "resolved.tsv", resolved_fields, accepted)
    write_tsv(args.out / "review.tsv", review_fields, review)
    write_tsv(
        args.out / "rejected.tsv",
        ["term", "reason", "length", "tf", "work_df", "author_df", "score"],
        rejected,
    )
    with (args.out / "supplement-source.tsv").open(
        "w", encoding="utf-8", newline=""
    ) as output:
        output.write("term\tpinyin\tweight\n")
        for row in accepted:
            output.write(f"{row['term']}\t{row['pinyin']}\t{row['weight']}\n")
    with (args.out / "contexts.jsonl").open(
        "w", encoding="utf-8", newline=""
    ) as output:
        for term in sorted(contexts):
            for context in contexts[term]:
                output.write(
                    json.dumps({"term": term, **context}, ensure_ascii=False) + "\n"
                )

    output_hashes = {
        name: sha256(args.out / name)
        for name in (
            "resolved.tsv",
            "review.tsv",
            "rejected.tsv",
            "supplement-source.tsv",
            "contexts.jsonl",
        )
    }
    report = {
        "schema": "cnime-novel-lexicon-resolution-v1",
        "generated_at_utc": datetime.now(timezone.utc).isoformat(),
        "source_content_id": audit["source_content_id"],
        "prepared_content_id": prepared["prepared_content_id"],
        "candidate_sha256": sha256(args.candidates),
        "base_terms": len(base_terms),
        "base_policy_terms": len(policy_terms),
        "project_denylist_terms": len(project_denylist),
        "candidate_count": len(rows),
        "eligible_count": len(eligible_terms),
        "accepted_count": len(accepted),
        "review_count": len(review),
        "rejected_count": len(rejected),
        "thresholds": {
            "maximum_contexts": args.maximum_contexts,
            "minimum_contexts": args.minimum_contexts,
            "minimum_context_authors": 2,
            "minimum_boundary_share": args.minimum_boundary_share,
            "minimum_pronunciation_share": args.minimum_pronunciation_share,
        },
        "g2pw": {
            "model_sha256": sha256(args.model_dir / "g2pw.onnx"),
            "vocab_sha256": sha256(args.vocab),
            "runner_sha256": sha256(
                Path(__file__).parents[1] / "python" / "cnime_train" / "g2pw_onnx.py"
            ),
        },
        "outputs": output_hashes,
        "promotion_allowed": False,
    }
    (args.out / "resolution-report.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
