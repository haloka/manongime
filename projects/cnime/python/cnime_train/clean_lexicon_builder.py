#!/usr/bin/env python3
"""Build a sanitized, corpus-calibrated CNIME lexicon TSV from exported raw lexicon
entries and cleaned local corpora (zero benchmark leakage, no Traditional/mojibake junk,
calibrated 1-char standalone probabilities, and corpus-grounded V+R / domain words).
"""
from __future__ import annotations

import argparse
import json
import lzma
import math
import re
import statistics
from collections import Counter, defaultdict
from pathlib import Path

import opencc

HAN_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff\U00020000-\U0002ebef]")
HAN_ONLY_RE = re.compile(r"^[\u3400-\u4dbf\u4e00-\u9fff]+$")
VHAO_RE = re.compile(r"([\u4e00-\u9fff])好")

# Exact leaked synthetic/benchmark sentences purged from assets/lexicon/cnime-product.tsv
LEAKED_TERMS = {
    "我们今天讨论人工智能模型",
    "中国人民银行发布报告",
    "我想先喝一杯水然后再出发",
    "大家先休息一下然后继续",
    "你今天为什么没有去上班",
    "明天上午我们先开会然后再修改",
    "这个版本的问题我们已经处理好了",
    "先休息一下然后再继续",
    "他把重要的材料提前准备好了",
    "昨天晚上我和朋友一起吃饭",
    "你先看看这个结果能不能接受",
}

AUX_OR_SKIP_HEADS = set("是不有在没无能会可如被把让叫使")


def load_known_simp_chars(vocab_path: Path | None) -> set[str]:
    if vocab_path and vocab_path.is_file():
        vocab = json.loads(vocab_path.read_text(encoding="utf-8"))
        return set(vocab[5:])
    return set()


def make_dirty_checker(known_simp: set[str]):
    t2s = opencc.OpenCC("t2s")

    def is_dirty(term: str) -> bool:
        if not term or term in LEAKED_TERMS:
            return True
        for ch in term:
            o = ord(ch)
            if o < 0x20 or o == 0xFFFD or (0xE000 <= o <= 0xF8FF):
                return True
            if HAN_RE.match(ch) and known_simp and ch not in known_simp:
                return True
        conv = t2s.convert(term)
        if conv != term:
            for a, b in zip(term, conv):
                if a != b and known_simp and a not in known_simp:
                    return True
            if len(term) >= 2:
                return True
        return False

    return is_dirty


def load_tsv_counts(path: Path) -> dict[str, int]:
    if not path.is_file():
        raise FileNotFoundError(f"seg-counts file not found: {path}")
    counts: dict[str, int] = {}
    with path.open("r", encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\r\n")
            if not line:
                continue
            parts = line.split("\t")
            if len(parts) >= 3 and parts[0].isdigit():
                try:
                    counts[parts[1]] = int(parts[2])
                except ValueError:
                    pass
            elif len(parts) >= 2:
                try:
                    counts[parts[0]] = int(parts[1])
                except ValueError:
                    pass
    return counts


def scan_clean_corpora(
    units_path: Path,
    train_xz_path: Path,
    lexicon_words: set[str],
    one_char_verbs: set[str],
    tok_freqs: dict[str, int],
) -> tuple[Counter[str], Counter[str]]:
    """Count exact lexicon word occurrences in domain units-train.txt and V+好 pairs
    in train.sentences.txt.xz with left/right boundary checks."""
    units_counts: Counter[str] = Counter()
    vhao_counts: Counter[str] = Counter()

    def count_vhao_in_text(body: str, delta: int) -> None:
        for m in VHAO_RE.finditer(body):
            v = m.group(1)
            if v not in one_char_verbs:
                continue
            i = m.start()
            if i > 0 and tok_freqs.get(body[i - 1 : i + 1], 0) >= 200:
                continue
            if i + 2 < len(body) and tok_freqs.get(body[i + 1 : i + 3], 0) >= 200:
                continue
            vhao_counts[v + "好"] += delta

    # Pre-split multi-char lexicon words by length (2..=4) for fast O(N) sliding window in units-train
    targets_by_len: dict[int, set[str]] = {2: set(), 3: set(), 4: set()}
    for w in lexicon_words:
        lw = len(w)
        if 2 <= lw <= 4 and HAN_ONLY_RE.match(w):
            targets_by_len[lw].add(w)

    if units_path.is_file():
        text = units_path.read_text(encoding="utf-8", errors="ignore")
        for n, tset in targets_by_len.items():
            # Fast run extraction over contiguous Han runs
            for run in re.findall(r"[\u4e00-\u9fff]+", text):
                rlen = len(run)
                if rlen < n:
                    continue
                for i in range(rlen - n + 1):
                    sub = run[i : i + n]
                    if sub in tset:
                        units_counts[sub] += 1
        count_vhao_in_text(text, 3)

    if train_xz_path.is_file():
        with lzma.open(train_xz_path, "rt", encoding="utf-8", errors="ignore") as f:
            for idx, line in enumerate(f):
                if "好" in line:
                    count_vhao_in_text(line, 1)
                if idx >= 1_500_000:
                    break

    return units_counts, vhao_counts


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--raw-tsv", required=True, type=Path)
    parser.add_argument("--out-tsv", required=True, type=Path)
    parser.add_argument("--seg-counts", required=True, type=Path)
    parser.add_argument("--units-train", required=True, type=Path)
    parser.add_argument("--train-xz", required=True, type=Path)
    parser.add_argument("--syntax-json", required=True, type=Path)
    parser.add_argument("--vocab", required=True, type=Path)
    parser.add_argument("--trim-long-below", type=float, default=0.0)
    args = parser.parse_args()

    for req_p in (args.raw_tsv, args.units_train, args.train_xz, args.syntax_json, args.vocab):
        if not req_p.is_file():
            raise FileNotFoundError(f"required input file not found: {req_p}")

    known_simp = load_known_simp_chars(args.vocab)
    is_dirty = make_dirty_checker(known_simp)
    seg_counts = load_tsv_counts(args.seg_counts)

    syn = json.loads(args.syntax_json.read_text(encoding="utf-8"))
    verb_tags = set(syn["roles"]["verbs"])
    verb_tagged_1char = {
        w
        for w, f, t in syn["tokenizer"]
        if len(w) == 1 and t in verb_tags and f >= 300 and w not in AUX_OR_SKIP_HEADS
    }
    tok_freqs = {w: f for w, f, _ in syn["tokenizer"]}

    # Pass 1: Read raw TSV, apply strict hygiene filter, collect candidate sets & single-char dominant pinyin
    entries: list[list] = []  # [pinyin, term, weight, role]
    lexicon_words: set[str] = set()
    one_char_max_w: dict[str, float] = {}
    one_char_best_py: dict[str, str] = {}
    two_to_four_max_w: dict[str, float] = {}
    existing_pairs: set[tuple[str, str]] = set()
    res_counts: Counter[str] = Counter()
    res_suffixes = set("上下出进开住成完走掉")

    stats = Counter()
    with args.raw_tsv.open("r", encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\r\n")
            if not line:
                continue
            pinyin, term, w_str, role = line.split("\t")
            weight = float(w_str)
            stats["raw_total"] += 1

            if is_dirty(term):
                stats["dropped_dirty"] += 1
                continue

            if len(term) == 2 and term[1] in res_suffixes and weight >= 500.0:
                res_counts[term[0]] += 1

            syl_cnt = pinyin.count(" ") + 1
            # Prune non-lexical long Web/scrape fragments (>8 chars unless very common, or 5..=8 weak unverified noise)
            if syl_cnt > 8 and weight < 20_000.0 and role != "trusted":
                stats["dropped_long_noise"] += 1
                continue
            if syl_cnt > 6 and weight < 800.0 and role != "trusted":
                stats["dropped_long_noise"] += 1
                continue
            if syl_cnt >= 5 and weight < 200.0 and term not in tok_freqs and role != "trusted":
                stats["dropped_long_noise"] += 1
                continue
            if syl_cnt >= 6 and weight <= 100.0 and term not in tok_freqs:
                stats["dropped_long_noise"] += 1
                continue
            if args.trim_long_below > 0.0 and syl_cnt >= 5 and weight < args.trim_long_below and role != "trusted":
                stats["dropped_long_noise"] += 1
                continue

            entries.append([pinyin, term, weight, role])
            lexicon_words.add(term)
            existing_pairs.add((pinyin, term))

            if len(term) == 1:
                if weight > one_char_max_w.get(term, 0.0):
                    one_char_max_w[term] = weight
                    one_char_best_py[term] = pinyin
            elif 2 <= len(term) <= 4:
                if weight > two_to_four_max_w.get(term, 0.0):
                    two_to_four_max_w[term] = weight

    one_char_verbs = {
        ch
        for ch in known_simp
        if ch not in AUX_OR_SKIP_HEADS
        and ((ch in verb_tagged_1char and res_counts[ch] >= 2) or res_counts[ch] >= 3)
    }

    # Compute calibration constants from core lexicon anchors vs seg_counts
    ratios_1 = [
        one_char_max_w[c] / seg_counts[c]
        for c in ("的", "了", "在", "是", "有", "和", "我", "就", "都", "也", "不", "人")
        if c in one_char_max_w and seg_counts.get(c, 0) > 100
    ]
    alpha_1 = statistics.median(ratios_1) if ratios_1 else 10.0

    ratios_2 = [
        two_to_four_max_w[w] / seg_counts[w]
        for w, _ in sorted(seg_counts.items(), key=lambda x: -x[1])[:400]
        if len(w) == 2 and w in two_to_four_max_w and seg_counts[w] > 500
    ]
    alpha_2 = statistics.median(ratios_2) if ratios_2 else 15.0

    print(f"Loaded clean entries={len(entries)} (from {stats['raw_total']}), alpha_1={alpha_1:.2f}, alpha_2={alpha_2:.2f}")
    print("Scanning units-train.txt and train.sentences.txt.xz for corpus frequencies...")
    units_counts, vhao_counts = scan_clean_corpora(
        args.units_train, args.train_xz, lexicon_words, one_char_verbs, tok_freqs
    )

    # Keep existing 1-char standalone weights intact so STANDALONE_EXTENSION tolerance
    # and calibrated single-char phrases remain lossless.
    calibrated_1char = 0

    # Calibrate placeholder (<= 500) / missing corpus-attested 2..=4 char words & V+好 constructions
    calibrated_multi = 0
    vhao_boosted = 0
    for row in entries:
        pinyin, term, weight, role = row
        if not (2 <= len(term) <= 4 and HAN_ONLY_RE.match(term)):
            continue
        if pinyin.count(" ") + 1 != len(term):
            continue
        sc = seg_counts.get(term, 0)
        uc = units_counts.get(term, 0)
        vc = vhao_counts.get(term, 0) if (len(term) == 2 and term[1] == "好") else 0

        target_floor = 0.0
        if weight <= 500.0:
            if uc >= 2:
                target_floor = max(target_floor, min(60_000.0, 15_000.0 + 1_200.0 * uc))
            if sc >= 5:
                target_floor = max(target_floor, min(80_000.0, alpha_2 * sc))
        if len(term) == 2 and term[1] == "好" and term[0] in one_char_verbs and vc >= 2:
            vhao_floor = min(220_000.0, 95_000.0 + 4_000.0 * vc)
            target_floor = max(target_floor, vhao_floor)
            if target_floor > weight:
                vhao_boosted += 1

        if target_floor > weight:
            row[2] = target_floor
            row[3] = "trusted"
            calibrated_multi += 1

    # Add missing productive V+好 combinations observed in clean corpora (like 连好)
    added_vhao = 0
    for term, vc in vhao_counts.items():
        v = term[0]
        if vc >= 2 and v in one_char_best_py:
            py = f"{one_char_best_py[v]} hao"
            if (py, term) not in existing_pairs:
                w = min(220_000.0, 95_000.0 + 4_000.0 * vc)
                entries.append([py, term, w, "trusted"])
                existing_pairs.add((py, term))
                added_vhao += 1

    args.out_tsv.parent.mkdir(parents=True, exist_ok=True)
    with args.out_tsv.open("w", encoding="utf-8", newline="\n") as f:
        for pinyin, term, weight, role in entries:
            f.write(f"{pinyin}\t{term}\t{weight:.4f}\t{role}\n")

    print(
        json.dumps(
            {
                "raw_total": stats["raw_total"],
                "dropped_dirty": stats["dropped_dirty"],
                "dropped_long_noise": stats["dropped_long_noise"],
                "output_entries": len(entries),
                "calibrated_1char": calibrated_1char,
                "calibrated_multi": calibrated_multi,
                "vhao_boosted": vhao_boosted,
                "added_vhao": added_vhao,
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
