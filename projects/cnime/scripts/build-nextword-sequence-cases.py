#!/usr/bin/env python3
"""Freeze train-only multi-token supervision without candidate dependence."""

from __future__ import annotations

import argparse
import json
import sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "python"))

from cnime_train.phrase_retrieval import (
    case_id,
    domain_for_sentence,
    domain_ranges,
    iter_token_sentences,
    load_stage_manifest,
    sha256_file,
    stable_hash,
    valid_gold,
)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage-manifest", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--split", choices=("train",), default="train")
    parser.add_argument("--sample-modulus", type=int, default=64)
    parser.add_argument("--maximum-cases", type=int, default=300_000)
    args = parser.parse_args()
    if min(args.sample_modulus, args.maximum_cases) <= 0:
        parser.error("sampling bounds must be positive")

    manifest = load_stage_manifest(args.stage_manifest)
    split_value = manifest["splits"][args.split]
    token_path = Path(str(split_value["output"]))  # type: ignore[index]
    ranges = domain_ranges(manifest, args.split)
    args.out.mkdir(parents=True, exist_ok=False)
    output = args.out / f"{args.split}.jsonl"
    cases = 0
    eligible = Counter()
    domains = Counter()
    with output.open("w", encoding="utf-8", newline="\n") as sink:
        for sentence_index, tokens in enumerate(iter_token_sentences(token_path)):
            domain = domain_for_sentence(sentence_index, ranges)
            for position in range(len(tokens)):
                gold1 = valid_gold(tokens, position, 1)
                if gold1 is None:
                    continue
                encoded_position = position + 1
                identity = f"{args.split}\0{sentence_index}\0{encoded_position}"
                if stable_hash(identity) % args.sample_modulus:
                    continue
                if cases >= args.maximum_cases:
                    raise RuntimeError(
                        "sample exceeded maximum-cases; increase the modulus "
                        "to preserve whole-corpus sampling"
                    )
                gold = {
                    "one": gold1,
                    "two": valid_gold(tokens, position, 2),
                    "three": valid_gold(tokens, position, 3),
                }
                context = list(tokens[max(0, position - 4) : position])
                value = {
                    "schema": "cnime-nextword-case-v2",
                    "case_id": case_id(
                        args.split, sentence_index, encoded_position
                    ),
                    "split": args.split,
                    "domain": domain,
                    "source_group": f"next-word-{domain}-{args.split}",
                    "sentence_index": sentence_index,
                    "position": encoded_position,
                    "context_tokens": context,
                    "context": " ".join(context),
                    "gold": gold,
                    "references": [
                        target for target in gold.values() if target is not None
                    ],
                    "reference_context_order": 4,
                }
                sink.write(
                    json.dumps(value, ensure_ascii=False, separators=(",", ":"))
                    + "\n"
                )
                cases += 1
                domains[domain] += 1
                for name, target in gold.items():
                    eligible[name] += int(target is not None)

    report = {
        "schema": "cnime-nextword-sequence-cases-v1",
        "heldout_used_for_training": False,
        "candidate_independent": True,
        "split": args.split,
        "sample_modulus": args.sample_modulus,
        "cases": cases,
        "eligible": dict(eligible),
        "domains": dict(domains),
        "source": {
            "stage_manifest": str(args.stage_manifest.resolve()),
            "stage_manifest_sha256": sha256_file(args.stage_manifest),
            "tokens": str(token_path.resolve()),
            "tokens_sha256": sha256_file(token_path),
        },
        "output": {
            "path": str(output.resolve()),
            "bytes": output.stat().st_size,
            "sha256": sha256_file(output),
        },
    }
    (args.out / "manifest.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    print(json.dumps(report, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
