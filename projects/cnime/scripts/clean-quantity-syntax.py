#!/usr/bin/env python3
"""Sanitize Package quantity-syntax JSON (strip GBK mojibake & Traditional-only tokens)
while preserving all Rust deserialization & cross-table invariants.
"""
from __future__ import annotations

import argparse
import json
import re
from pathlib import Path

import opencc

HAN_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff\U00020000-\U0002ebef]")


def load_known_simp_chars(vocab_path: Path | None) -> set[str]:
    if vocab_path and vocab_path.is_file():
        vocab = json.loads(vocab_path.read_text(encoding="utf-8"))
        return set(vocab[5:])
    return set()


def make_dirty_checker(known_simp: set[str]):
    t2s = opencc.OpenCC("t2s")

    def is_dirty(word: str) -> bool:
        if not word:
            return True
        for ch in word:
            o = ord(ch)
            if o < 0x20 or o == 0xFFFD or (0xE000 <= o <= 0xF8FF):
                return True
            if HAN_RE.match(ch):
                if known_simp and ch not in known_simp:
                    return True
        conv = t2s.convert(word)
        if conv != word:
            for a, b in zip(word, conv):
                if a != b and known_simp and a not in known_simp:
                    return True
            if len(word) >= 2:
                return True
        return False

    return is_dirty


def clean_package(pkg: dict, known_simp: set[str]) -> tuple[dict, dict]:
    is_dirty = make_dirty_checker(known_simp)
    stats: dict[str, dict[str, int]] = {}

    # 1. tokenizer
    orig_tok = pkg["tokenizer"]
    clean_tok = []
    tok_tags: dict[str, int] = {}
    for word, freq, tag in orig_tok:
        if is_dirty(word):
            continue
        clean_tok.append([word, freq, tag])
        tok_tags[word] = tag
    pkg["tokenizer"] = clean_tok
    stats["tokenizer"] = {"before": len(orig_tok), "after": len(clean_tok)}

    # 2. profiles
    orig_prof = pkg["profiles"]
    pkg["profiles"] = {w: v for w, v in orig_prof.items() if not is_dirty(w)}
    stats["profiles"] = {"before": len(orig_prof), "after": len(pkg["profiles"])}

    # 3. display_admission
    da = pkg.get("display_admission")
    if da is not None:
        sv_tot = da["single_verb_totals"]
        clean_sv_tot = {w: n for w, n in sv_tot.items() if not is_dirty(w)}
        sv_pairs = da["single_verb_pairs"]
        clean_sv_pairs = {
            p: k
            for p, k in sv_pairs.items()
            if not is_dirty(p) and p[0] in clean_sv_tot and k <= clean_sv_tot[p[0]]
        }
        da["single_verb_totals"] = clean_sv_tot
        da["single_verb_pairs"] = clean_sv_pairs
        stats["display_admission"] = {
            "totals_before": len(sv_tot),
            "totals_after": len(clean_sv_tot),
            "pairs_before": len(sv_pairs),
            "pairs_after": len(clean_sv_pairs),
        }

    # 4. predicate_admission
    pa = pkg.get("predicate_admission")
    if pa is not None:
        orig_pa = pa["profiles"]
        pa["profiles"] = {w: v for w, v in orig_pa.items() if not is_dirty(w)}
        stats["predicate_admission"] = {"before": len(orig_pa), "after": len(pa["profiles"])}

    # 5. boundary_admission
    ba = pkg.get("boundary_admission")
    if ba is not None:
        orig_ba = ba["profiles"]
        ba["profiles"] = {w: v for w, v in orig_ba.items() if not is_dirty(w)}
        stats["boundary_admission"] = {"before": len(orig_ba), "after": len(ba["profiles"])}

    # 6. head_syntax
    hs = pkg.get("head_syntax")
    if hs is not None:
        head_tags = set(hs["head_tags"])
        func_tags = set(hs["function_tags"])
        uncertain_tags = set(hs["uncertain_tags"])

        orig_pe = hs["predicate_evidence"]
        hs["predicate_evidence"] = {
            w: v
            for w, v in orig_pe.items()
            if not is_dirty(w) and tok_tags.get(w) in uncertain_tags
        }

        orig_counts = hs["counts"]
        new_counts = {}
        for head, prof in orig_counts.items():
            if is_dirty(head) or tok_tags.get(head) not in head_tags:
                continue
            new_prof = {}
            for key, cnt in prof.items():
                fields = key.split("/")
                if len(fields) == 3 and fields[2] != "":
                    tag = int(fields[1])
                    if tag not in func_tags or tok_tags.get(fields[2]) != tag or is_dirty(fields[2]):
                        continue
                new_prof[key] = cnt
            if new_prof:
                new_counts[head] = new_prof
        hs["counts"] = new_counts
        stats["head_syntax"] = {
            "pred_before": len(orig_pe),
            "pred_after": len(hs["predicate_evidence"]),
            "heads_before": len(orig_counts),
            "heads_after": len(new_counts),
        }

    # 7. word_associations
    wa = pkg.get("word_associations")
    if wa is not None:
        orig_words = wa["words"]
        orig_totals = wa["totals"]
        old_to_new: dict[int, int] = {}
        new_words = []
        new_totals = []
        for idx, (w, tot) in enumerate(zip(orig_words, orig_totals)):
            if is_dirty(w):
                continue
            old_to_new[idx] = len(new_words)
            new_words.append(w)
            new_totals.append(tot)
        wa["words"] = new_words
        wa["totals"] = new_totals
        wa["context_tokens"] = sum(new_totals)
        orig_edges = wa["edges"]
        wa["edges"] = [
            [old_to_new[l], old_to_new[r], c]
            for l, r, c in orig_edges
            if l in old_to_new and r in old_to_new
        ]
        if wa.get("noun_contexts") is not None:
            wa["noun_contexts"] = [old_to_new[i] for i in wa["noun_contexts"] if i in old_to_new]
        if wa.get("content_words") is not None:
            wa["content_words"] = [old_to_new[i] for i in wa["content_words"] if i in old_to_new]
        stats["word_associations"] = {
            "words_before": len(orig_words),
            "words_after": len(new_words),
            "edges_before": len(orig_edges),
            "edges_after": len(wa["edges"]),
        }

    # 8. exact_source
    es = pkg.get("exact_source")
    if es is not None:
        orig_es = es["entries"]
        es["entries"] = [
            e
            for e in orig_es
            if not is_dirty(e["preferred"]) and not is_dirty(e["previous"])
        ]
        stats["exact_source"] = {"before": len(orig_es), "after": len(es["entries"])}

    # 9. primary_context
    pc = pkg.get("primary_context")
    if pc is not None:
        orig_groups = pc["groups"]
        new_groups = []
        for g in orig_groups:
            keep_word_idx = [i for i, w in enumerate(g["words"]) if not is_dirty(w)]
            if len(keep_word_idx) < 2:
                continue
            keep_feat_idx = []
            for fi, feat in enumerate(g["features"]):
                tok = feat[2:]
                if not is_dirty(tok):
                    keep_feat_idx.append(fi)
            if not keep_feat_idx:
                continue
            new_words = [g["words"][i] for i in keep_word_idx]
            new_totals = [g["totals"][i] for i in keep_word_idx]
            new_feats = [g["features"][fi] for fi in keep_feat_idx]
            new_g_counts = [
                [g["counts"][fi][wi] for wi in keep_word_idx] for fi in keep_feat_idx
            ]
            new_groups.append(
                {
                    "pinyin": g["pinyin"],
                    "words": new_words,
                    "totals": new_totals,
                    "features": new_feats,
                    "counts": new_g_counts,
                }
            )
        pc["groups"] = new_groups
        stats["primary_context"] = {"before": len(orig_groups), "after": len(new_groups)}

    # 10. composition_evidence
    ce = pkg.get("composition_evidence")
    if ce is not None:
        orig_ce_words = ce["words"]
        orig_ce_tot = ce["totals"]
        old_to_new = {}
        new_words = []
        new_totals = []
        for idx, (w, tot) in enumerate(zip(orig_ce_words, orig_ce_tot)):
            if is_dirty(w):
                continue
            old_to_new[idx] = len(new_words)
            new_words.append(w)
            new_totals.append(tot)
        ce["words"] = new_words
        ce["totals"] = new_totals
        orig_ce_edges = ce["edges"]
        ce["edges"] = [
            [old_to_new[a], old_to_new[b], n]
            for a, b, n in orig_ce_edges
            if a in old_to_new and b in old_to_new
        ]
        orig_qf = ce["quantity_followers"]
        ce["quantity_followers"] = {w: v for w, v in orig_qf.items() if not is_dirty(w)}

        interior = ce.get("interior")
        if interior is not None:
            iw_keep = [i for i, w in enumerate(interior["words"]) if not is_dirty(w)]
            interior["words"] = [interior["words"][i] for i in iw_keep]
            interior["totals"] = [interior["totals"][i] for i in iw_keep]
            interior["rows"] = [interior["rows"][i] for i in iw_keep]

        stats["composition_evidence"] = {
            "words_before": len(orig_ce_words),
            "words_after": len(new_words),
            "edges_before": len(orig_ce_edges),
            "edges_after": len(ce["edges"]),
        }

    # 11. path_sequence
    ps = pkg.get("path_sequence")
    if ps is not None:
        orig_ps_words = ps["words"]
        keep = [i for i, w in enumerate(orig_ps_words) if not is_dirty(w)]
        for field in ("words", "totals", "rows", "left_totals", "left_rows"):
            ps[field] = [ps[field][i] for i in keep]
        if ps.get("starts"):
            ps["starts"] = [ps["starts"][i] for i in keep]
            ps["occurrences"] = [ps["occurrences"][i] for i in keep]
        stats["path_sequence"] = {"before": len(orig_ps_words), "after": len(ps["words"])}

    return pkg, stats


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--vocab", type=Path, default=None)
    args = parser.parse_args()

    known_simp = load_known_simp_chars(args.vocab)
    pkg = json.loads(args.input.read_text(encoding="utf-8"))
    cleaned, stats = clean_package(pkg, known_simp)
    args.output.write_text(json.dumps(cleaned, ensure_ascii=False), encoding="utf-8")
    print(json.dumps(stats, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
