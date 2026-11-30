#!/usr/bin/env python3
"""Mine conservative 2-4 character novel lexicon candidates from train sources."""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import math
import re
import sys
import unicodedata
from collections import Counter, defaultdict
from datetime import datetime, timezone
from functools import lru_cache
from pathlib import Path
from types import ModuleType
from typing import Collection


CJK_RE = re.compile(r"^[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff]+$")
CJK_RUN_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff]+")
QUOTED_POLICY_RE = re.compile(r"「([^」]+)」")
START_STOP = set(
    "的一了是在和有就不都到也说要去你我他她它这那很把被着过"
    "个些种位只每各本某几两第而且若虽因与及或将让给从对向于由"
)
END_STOP = set(
    "的一了是在和有就不都到也说要去你我他她它这那很把被着过"
    "们么地得将让给从对向于为由而且若虽因与及或"
)
MIN_TF = {2: 50, 3: 25, 4: 15}
# A one-off four-character window from a single work is overwhelmingly likely
# to be prose rather than a reusable lexicon entry. Pruning those local
# singletons before the global merge bounds memory. Two-character counts stay
# exact because they are the primary supplement class.
LOCAL_MIN_TF = {2: 1, 3: 2, 4: 2}


def load_script(name: str) -> ModuleType:
    path = Path(__file__).with_name(name)
    spec = importlib.util.spec_from_file_location(f"cnime_{path.stem}", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


@lru_cache(maxsize=65_536)
def hash_bit(char: str) -> int:
    value = hashlib.blake2b(char.encode("utf-8"), digest_size=1).digest()[0]
    return 1 << (value & 63)


def load_base_terms(source: Path) -> tuple[set[str], set[str]]:
    terms: set[str] = set()
    policy_terms: set[str] = set()
    for path in sorted(source.rglob("*.dict.yaml")):
        in_body = False
        for raw in path.read_text(encoding="utf-8").splitlines():
            line = raw.strip()
            if line.startswith("#") and "→" in line:
                denied_side = line.split("→", 1)[0]
                for quoted in QUOTED_POLICY_RE.findall(denied_side):
                    for value in CJK_RUN_RE.findall(quoted):
                        if 2 <= len(value) <= 4:
                            policy_terms.add(value)
            if line == "...":
                in_body = True
                continue
            if not in_body or not line or line.startswith("#"):
                continue
            term = line.split("\t", 1)[0].strip()
            if term:
                terms.add(term)
    misspelling_path = next(source.rglob("错别字.txt"), None)
    if misspelling_path is not None:
        for raw in misspelling_path.read_text(encoding="utf-8").splitlines():
            line = raw.strip()
            if line.startswith("# -_-"):
                break
            if CJK_RE.fullmatch(line) and 2 <= len(line) <= 4:
                policy_terms.add(line)
    return terms, policy_terms


def find_base_fragments(base_terms: set[str], candidate_terms: Collection[str]) -> set[str]:
    """Return candidates that are only a proper substring of a base entry."""
    fragments: set[str] = set()
    for base_term in base_terms:
        maximum = min(4, len(base_term) - 1)
        for length in range(2, maximum + 1):
            for start in range(0, len(base_term) - length + 1):
                fragment = base_term[start : start + length]
                if fragment in candidate_terms:
                    fragments.add(fragment)
    return fragments


def iter_sentences(
    source_path: Path,
    audit_row: dict[str, object],
    audit_module: ModuleType,
    prepare_module: ModuleType,
):
    path = source_path / str(audit_row["path"])
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != audit_row["sha256"]:
        raise ValueError(f"source changed after audit: {path}")
    encoding, text, status = audit_module.detect_and_decode(data)
    if status != "ok" or encoding != audit_row["encoding"]:
        raise ValueError(f"decode changed after audit: {path}")
    seen: set[bytes] = set()
    for raw_line in text.splitlines():
        line = unicodedata.normalize("NFC", raw_line).strip().lstrip("\ufeff")
        line = prepare_module.WHITESPACE_RE.sub(" ", line)
        if len(line) < 2:
            continue
        if prepare_module.BAD_UNICODE_RE.search(line) or any(
            marker in line for marker in prepare_module.MOJIBAKE_MARKERS
        ):
            continue
        if (
            audit_module.URL_RE.search(line)
            or audit_module.HTML_RE.search(line)
            or audit_module.BOILERPLATE_RE.search(line)
            or audit_module.CHAPTER_RE.search(line)
        ):
            continue
        if len(line) >= 20:
            digest = hashlib.blake2b(line.encode("utf-8"), digest_size=16).digest()
            if digest in seen:
                continue
            seen.add(digest)
        for segment in prepare_module.SENTENCE_BOUNDARY_RE.split(line):
            segment = segment.strip()
            if len(segment) < 2:
                continue
            yield from prepare_module.split_long_segment(segment)


def windows(tokens: list[str]):
    for start in range(len(tokens)):
        term = ""
        for end in range(start, min(len(tokens), start + 4)):
            term += tokens[end]
            length = len(term)
            if length > 4:
                break
            left = tokens[start - 1][-1] if start else "^"
            right = tokens[end + 1][0] if end + 1 < len(tokens) else "$"
            yield term, left, right


def raw_windows(run: str):
    """Yield every 1-4 character window from an uninterrupted CJK run."""
    for start in range(len(run)):
        term = ""
        for end in range(start, min(len(run), start + 4)):
            term += run[end]
            left = run[start - 1] if start else "^"
            right = run[end + 1] if end + 1 < len(run) else "$"
            yield term, left, right


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--audit", required=True, type=Path)
    parser.add_argument("--prepared-manifest", required=True, type=Path)
    parser.add_argument("--base-source", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--maximum", type=int, default=50_000)
    args = parser.parse_args()

    audit = json.loads(args.audit.read_text(encoding="utf-8"))
    prepared = json.loads(args.prepared_manifest.read_text(encoding="utf-8"))
    if audit["source_content_id"] != prepared["source_content_id"]:
        raise ValueError("audit and prepared manifest source IDs differ")
    audit_rows = {str(row["path"]): row for row in audit["files"]}
    train_rows = [row for row in prepared["sources"] if row["split"] == "train"]
    by_author: dict[str, list[dict[str, object]]] = defaultdict(list)
    for row in train_rows:
        by_author[str(row["author_group"])].append(row)

    audit_module = load_script("audit-corpus.py")
    prepare_module = load_script("prepare-corpus.py")
    counts: Counter[str] = Counter()
    component_counts: Counter[str] = Counter()
    work_frequency: Counter[str] = Counter()
    author_frequency: Counter[str] = Counter()
    maximum_work_frequency: Counter[str] = Counter()
    left_sketch: dict[str, int] = {}
    right_sketch: dict[str, int] = {}
    total_characters = 0

    for author_index, (author, works) in enumerate(sorted(by_author.items()), start=1):
        author_seen: set[str] = set()
        for work_index, work in enumerate(
            sorted(works, key=lambda item: str(item["path"])), start=1
        ):
            local_counts: Counter[str] = Counter()
            local_char_counts: Counter[str] = Counter()
            local_left: dict[str, int] = {}
            local_right: dict[str, int] = {}
            for sentence in iter_sentences(
                args.source, audit_rows[str(work["path"])], audit_module, prepare_module
            ):
                for match in CJK_RUN_RE.finditer(sentence):
                    run = match.group(0)
                    total_characters += len(run)
                    for term, left, right in raw_windows(run):
                        if len(term) == 1:
                            local_char_counts[term] += 1
                            continue
                        local_counts[term] += 1
                        local_left[term] = local_left.get(term, 0) | hash_bit(left)
                        local_right[term] = local_right.get(term, 0) | hash_bit(right)

            source_seen: set[str] = set()
            component_counts.update(local_char_counts)
            for term, frequency in local_counts.items():
                if frequency < LOCAL_MIN_TF[len(term)]:
                    continue
                component_counts[term] += frequency
                counts[term] += frequency
                maximum_work_frequency[term] = max(maximum_work_frequency[term], frequency)
                source_seen.add(term)
                author_seen.add(term)
                left_sketch[term] = left_sketch.get(term, 0) | local_left[term]
                right_sketch[term] = right_sketch.get(term, 0) | local_right[term]
            work_frequency.update(source_seen)
            print(
                f"[{author_index}/{len(by_author)} work {work_index}/{len(works)}] "
                f"{work['path']} retained={len(source_seen)}",
                file=sys.stderr,
            )
        author_frequency.update(author_seen)
        print(f"[{author_index}/{len(by_author)}] completed {author}", file=sys.stderr)

    base_terms, policy_terms = load_base_terms(args.base_source)
    base_fragments = find_base_fragments(base_terms, counts)
    import jieba

    jieba.initialize()
    candidates = []
    population = max(1, total_characters)
    rejected = Counter()
    for term, frequency in counts.items():
        length = len(term)
        if term in base_terms:
            rejected["already-in-base"] += 1
            continue
        if term in base_fragments:
            rejected["proper-fragment-of-base-entry"] += 1
            continue
        if term in policy_terms:
            rejected["base-policy-denylist"] += 1
            continue
        if frequency < MIN_TF[length]:
            rejected["low-frequency"] += 1
            continue
        works = work_frequency[term]
        authors = author_frequency[term]
        if works < 3 or authors < 2:
            rejected["insufficient-source-diversity"] += 1
            continue
        left_diversity = left_sketch.get(term, 0).bit_count()
        right_diversity = right_sketch.get(term, 0).bit_count()
        if min(left_diversity, right_diversity) < 2:
            rejected["weak-boundary-diversity"] += 1
            continue
        if term[0] in START_STOP or term[-1] in END_STOP:
            rejected["function-word-edge"] += 1
            continue
        split_scores = []
        for split in range(1, length):
            left_count = max(frequency, component_counts[term[:split]])
            right_count = max(frequency, component_counts[term[split:]])
            p_term = frequency / population
            pmi = math.log((frequency * population) / (left_count * right_count))
            split_scores.append(pmi / max(1e-9, -math.log(p_term)))
        minimum_npmi = min(split_scores)
        if minimum_npmi < 0.05:
            rejected["weak-cohesion"] += 1
            continue
        maximum_work_share = maximum_work_frequency[term] / frequency
        if maximum_work_share > 0.50:
            rejected["single-work-dominance"] += 1
            continue
        tokenizer_supported = jieba.lcut(term, HMM=False) == [term]
        if not tokenizer_supported and minimum_npmi < 0.65:
            rejected["weak-lexical-boundary"] += 1
            continue
        score = (
            2.0 * math.log1p(frequency)
            + 2.5 * math.log1p(works)
            + 3.0 * math.log1p(authors)
            + 4.0 * minimum_npmi
            + math.log1p(min(left_diversity, right_diversity))
        )
        candidates.append(
            (
                score,
                term,
                frequency,
                works,
                authors,
                minimum_npmi,
                maximum_work_share,
                tokenizer_supported,
                left_diversity,
                right_diversity,
            )
        )
    candidates.sort(key=lambda row: (-row[0], -row[2], row[1]))
    candidates = candidates[: args.maximum]

    args.out.mkdir(parents=True, exist_ok=False)
    candidate_path = args.out / "candidates.tsv"
    with candidate_path.open("w", encoding="utf-8", newline="\n") as writer:
        writer.write(
            "term\tlength\ttf\twork_df\tauthor_df\tmin_npmi\tmax_work_share\t"
            "tokenizer_supported\tleft_diversity\tright_diversity\tscore\n"
        )
        for (
            score,
            term,
            tf,
            works,
            authors,
            npmi,
            maximum_share,
            tokenizer_supported,
            left,
            right,
        ) in candidates:
            writer.write(
                f"{term}\t{len(term)}\t{tf}\t{works}\t{authors}\t{npmi:.6f}\t"
                f"{maximum_share:.6f}\t{str(tokenizer_supported).lower()}\t"
                f"{left}\t{right}\t{score:.6f}\n"
            )
    candidate_hash = hashlib.sha256(candidate_path.read_bytes()).hexdigest().upper()
    identity = hashlib.sha256(
        (
            "cnime-novel-lexicon-mining-v1\0"
            + prepared["prepared_content_id"]
            + "\0"
            + candidate_hash
            + "\0"
            + str(args.maximum)
        ).encode("utf-8")
    ).hexdigest().upper()
    report = {
        "schema": "cnime-novel-lexicon-mining-v1",
        "generated_at_utc": datetime.now(timezone.utc).isoformat(),
        "content_id": identity,
        "source_content_id": audit["source_content_id"],
        "prepared_content_id": prepared["prepared_content_id"],
        "train_works": len(train_rows),
        "train_authors": len(by_author),
        "characters_scanned": total_characters,
        "base_terms": len(base_terms),
        "base_policy_terms": len(policy_terms),
        "raw_candidates": len(counts),
        "accepted_candidates": len(candidates),
        "candidate_sha256": candidate_hash,
        "rejected": dict(sorted(rejected.items())),
        "recipe": {
            "lengths": [2, 3, 4],
            "minimum_tf": MIN_TF,
            "minimum_works": 3,
            "minimum_authors": 2,
            "minimum_npmi": 0.05,
            "raw_candidate_minimum_npmi_without_tokenizer_support": 0.65,
            "maximum_single_work_share": 0.50,
            "minimum_boundary_diversity": 2,
            "candidate_windows": "all contiguous CJK character windows",
            "local_minimum_tf_before_global_merge": LOCAL_MIN_TF,
            "maximum": args.maximum,
            "jieba_version": getattr(jieba, "__version__", "unknown"),
            "jieba_hmm": False,
        },
        "promotion_allowed": False,
    }
    (args.out / "mining-report.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
