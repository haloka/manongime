#!/usr/bin/env python3
"""Mine bilateral structured context PMI tables from general corpus + ASCII adjacency.

Reads:
  - General/OSS dev-docs/chat corpus (passed explicitly via --corpus)
  - Existing ASCII adjacency table (default: projects/cnime/assets/lexicon/cnime-ascii-adjacency.tsv)
  - Optional evaluation benchmark JSONL (passed via --exclude-benchmark)
    for strict zero-leakage line exclusion.

Writes:
  - Structured adjacency table (default: projects/cnime/assets/lexicon/cnime-structured-adjacency.tsv)
  - Optional build report JSON (written when --report is provided)
"""

from __future__ import annotations

import argparse
import collections
import hashlib
import json
import math
import re
from pathlib import Path
from typing import Iterable

HAN_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]")
HAN_NUMERAL_CHARS = "零〇一二三四五六七八九十百千万亿两"
PROD_NUM_RE = re.compile(
    r"(?:(?<![.\d])(?:\d+(?:\.\d+)?)|(?<![一二三四五六七八九十百千万亿两\d])(?:[两二三四五六七八九十百千万亿][零〇一二三四五六七八九十百千万亿]*))"
    r"\s*([\u3400-\u4dbf\u4e00-\u9fff]{1,2})"
)
BARE_YI_RE = re.compile(
    r"(?<![零〇一二三四五六七八九十百千万亿两\d])一\s*([\u3400-\u4dbf\u4e00-\u9fff]{1,2})"
)
YEAR_4_RE = re.compile(r"(?<!\d)(?:19\d\d|20\d\d)\s*([\u3400-\u4dbf\u4e00-\u9fff]{1,2})")
DI_NUM_RE = re.compile(
    r"第\s*(?:\d+|[一二三四五六七八九十百千万]+)\s*([\u3400-\u4dbf\u4e00-\u9fff]{1,2})"
)
HALF_RE = re.compile(r"(?<![一大小过])半([\u3400-\u4dbf\u4e00-\u9fff])")
RIGHT_NUM_RE = re.compile(
    r"([\u3400-\u4dbf\u4e00-\u9fff]{1,2})\s*(?:\d+(?:\.\d+)?|[两三四五六七八九十百千万亿])"
)
# Capture full numeral prefix for distinct-prefix counting
PROD_NUM_WITH_PREFIX_RE = re.compile(
    r"((?<![.\d])(?:\d+(?:\.\d+)?)|(?<![一二三四五六七八九十百千万亿两\d])(?:[两二三四五六七八九十百千万亿][零〇一二三四五六七八九十百千万亿]*))"
    r"\s*([\u3400-\u4dbf\u4e00-\u9fff]{1,2})"
)

SMOOTHING = 10.0
MIN_PMI_X100 = -450
MAX_PMI_X100 = 480

# Common 2-char units / math connectors / disyllabic nouns after numbers
TRACKED_TWO_CHAR_TERMS = {
    "月份", "年度", "点钟", "分钟", "小时", "周年", "万元", "公里", "公斤",
    "线程", "毫秒", "字节", "进制", "分之", "除以", "乘以", "等于",
    "季度", "版本", "接口", "事务", "分支", "冲突", "响应", "延迟", "分辨率",
    "报错", "错误", "零下", "维空", "线城",
}

# High-unigram function/confusable characters whose anti-numeral negative PMI should be retained
ANTI_NUMERAL_TERMS = {
    "这", "好", "越", "完", "原", "快", "被", "虽", "曾", "为", "真", "接", "解", "姐",
    "见", "般", "定", "半", "办", "太", "可", "服", "中", "念", "带", "明", "不", "论",
    "断", "古", "时", "进", "和", "只", "禁止", "县城", "处以", "分支", "分值",
}

# Clean domain-family priors for software/workplace ASCII tokens (positive boosts only).
DOMAIN_TOKEN_FAMILIES: dict[str, tuple[list[str], dict[str, int]]] = {
    "tech_api": (
        ["api", "rpc", "grpc", "sdk", "restful", "graphql", "openapi"],
        {"接口": 380, "调用": 280, "请求": 270, "响应": 260, "服务": 240, "网关": 250, "文档": 220, "鉴权": 240},
    ),
    "tech_db": (
        ["mysql", "db", "postgres", "postgresql", "sql", "sqlite", "redis", "mongodb", "tidb"],
        {"事务": 380, "缓存": 380, "数据库": 320, "查询": 270, "索引": 270, "连接": 250, "集群": 250, "锁": 240},
    ),
    "tech_vcs": (
        ["git", "pr", "mr", "svn", "github", "gitlab"],
        {"分支": 380, "冲突": 360, "提交": 280, "合并": 280, "仓库": 270, "回滚": 270, "代码": 230},
    ),
    "tech_http": (
        ["http", "https"],
        {"响应": 360, "请求": 340, "协议": 300, "状态": 260, "头部": 260, "服务": 240, "接口": 240},
    ),
    "tech_endpoint": (
        ["pc", "web", "app", "h5", "ios", "android"],
        {"端": 380, "版": 320, "版本": 300, "应用": 260, "页面": 250, "开发": 230},
    ),
}

# Noisy Wikipedia homophone collisions in cnime-ascii-adjacency.tsv to strip from R-side ASCII tokens
NOISY_ASCII_CHARS = {
    "rpc": {"材", "抗", "轴", "试"},
    "pr": {"蛋"},
    "api": {"安", "滤"},
    "db": {"威", "截"},
    "git": {"饭"},
}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest().upper()


def is_han(ch: str) -> bool:
    return "\u3400" <= ch <= "\u4dbf" or "\u4e00" <= ch <= "\u9fff"


def clamp_pmi(val: float) -> int:
    return max(MIN_PMI_X100, min(MAX_PMI_X100, round(val * 100.0)))


def load_benchmark_exclusions(path: Path | None) -> list[str]:
    if path is None or not path.exists():
        return []
    spans: set[str] = set()
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        row = json.loads(line)
        full_span = f"{row.get('context', '')}{row.get('target', '')}{row.get('document_right_context', '')}".strip()
        if len(full_span) >= 5 and any(is_han(c) for c in full_span):
            spans.add(full_span)
    return sorted(spans, key=len, reverse=True)


def parse_ascii_adjacency_r(path: Path) -> dict[str, dict[str, int]]:
    out: dict[str, dict[str, int]] = {}
    if not path.exists():
        return out
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line or line.startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) != 4:
            continue
        key, side, _occ, scores_str = parts
        if side != "R":
            continue
        parsed: dict[str, int] = {}
        for item in scores_str.split(","):
            if ":" not in item:
                continue
            ch, sc = item.split(":", 1)
            if len(ch) == 1 and is_han(ch):
                val = int(sc)
                if val > 0 and ch not in NOISY_ASCII_CHARS.get(key, set()):
                    parsed[ch] = min(val, 320)
        if parsed:
            out[key] = parsed
    return out


def mine_corpus(corpus_path: Path, exclusions: list[str], max_lines: int | None = None) -> dict:
    bg_char = collections.Counter()
    bg_two = collections.Counter()
    prod_counts = collections.Counter()
    prod_prefixes: dict[str, set[str]] = collections.defaultdict(set)
    yi_counts = collections.Counter()
    year_counts = collections.Counter()
    di_counts = collections.Counter()
    half_counts = collections.Counter()
    right_num_counts = collections.Counter()

    excluded_lines = 0
    total_lines = 0

    with corpus_path.open("r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            if max_lines is not None and total_lines >= max_lines:
                break
            total_lines += 1
            text = line.strip()
            if not text:
                continue
            if exclusions and any(span in text for span in exclusions):
                excluded_lines += 1
                continue

            # Background 1-char & 2-char counts
            chars = list(text)
            for idx, ch in enumerate(chars):
                if is_han(ch):
                    bg_char[ch] += 1
                    if idx + 1 < len(chars) and is_han(chars[idx + 1]):
                        bg_two[ch + chars[idx + 1]] += 1

            for m in PROD_NUM_WITH_PREFIX_RE.finditer(text):
                prefix = m.group(1)
                follower = m.group(2)
                c1 = follower[0]
                prod_counts[c1] += 1
                if len(prod_prefixes[c1]) < 64:
                    prod_prefixes[c1].add(prefix[:3])
                if len(follower) == 2 and follower in TRACKED_TWO_CHAR_TERMS:
                    prod_counts[follower] += 1
                    if len(prod_prefixes[follower]) < 64:
                        prod_prefixes[follower].add(prefix[:3])

            for m in BARE_YI_RE.finditer(text):
                follower = m.group(1)
                yi_counts[follower[0]] += 1
                if len(follower) == 2 and follower in TRACKED_TWO_CHAR_TERMS:
                    yi_counts[follower] += 1

            for m in YEAR_4_RE.finditer(text):
                follower = m.group(1)
                year_counts[follower[0]] += 1
                if len(follower) == 2 and follower in TRACKED_TWO_CHAR_TERMS:
                    year_counts[follower] += 1

            for m in DI_NUM_RE.finditer(text):
                di_counts[m.group(1)[0]] += 1

            for m in HALF_RE.finditer(text):
                half_counts[m.group(1)] += 1

            for m in RIGHT_NUM_RE.finditer(text):
                tok = m.group(1)
                if len(tok) >= 1:
                    right_num_counts[tok[-1]] += 1
                if len(tok) == 2 and tok in TRACKED_TWO_CHAR_TERMS:
                    right_num_counts[tok] += 1

    return {
        "total_lines": total_lines,
        "excluded_lines": excluded_lines,
        "bg_char": bg_char,
        "bg_two": bg_two,
        "prod_counts": prod_counts,
        "prod_prefixes": prod_prefixes,
        "yi_counts": yi_counts,
        "year_counts": year_counts,
        "di_counts": di_counts,
        "half_counts": half_counts,
        "right_num_counts": right_num_counts,
    }


def compute_pmi(obs: int, total_slot: int, bg_count: int, total_bg: int) -> int:
    if total_slot <= 0 or total_bg <= 0 or bg_count <= 0:
        return 0
    prior = bg_count / total_bg
    p_cond = (obs + SMOOTHING * prior) / (total_slot + SMOOTHING)
    return clamp_pmi(math.log(p_cond) - math.log(prior))


def format_row(slot_key: str, side: str, occurrences: int, scores: dict[str, int]) -> str:
    items = sorted(scores.items(), key=lambda kv: (-abs(kv[1]), -kv[1], kv[0]))
    packed = ",".join(f"{term}:{val}" for term, val in items if val != 0)
    return f"{slot_key}\t{side}\t{occurrences}\t{packed}"


def build_rows(stats: dict, ascii_r: dict[str, dict[str, int]]) -> tuple[list[str], dict]:
    bg_char: collections.Counter = stats["bg_char"]
    bg_two: collections.Counter = stats["bg_two"]
    total_bg = sum(bg_char.values())

    prod_counts: collections.Counter = stats["prod_counts"]
    prod_prefixes: dict[str, set[str]] = stats["prod_prefixes"]
    yi_counts: collections.Counter = stats["yi_counts"]
    total_prod = sum(v for k, v in prod_counts.items() if len(k) == 1)

    rows: list[str] = []

    # 1. slot:general_int (corpus-mined productive numeral followers + de-lexicalized bare-一 guards)
    general_scores: dict[str, int] = {}
    for term, obs in prod_counts.most_common(400):
        n_distinct = len(prod_prefixes.get(term, ()))
        if obs < 15 or n_distinct < 3:
            continue
        yi_obs = yi_counts.get(term, 0)
        idiom_ratio = yi_obs / max(1, yi_obs + obs)
        if idiom_ratio > 0.80 and yi_obs >= 100 and term not in {"个", "次", "天", "年", "种", "点", "分"}:
            continue
        bg = bg_char[term] if len(term) == 1 else max(bg_two[term], 10)
        pmi = compute_pmi(obs, total_prod, bg, total_bg)
        if pmi >= 35:
            general_scores[term] = pmi

    # Ensure core math/unit 2-char and 1-char terms mined with Han normalization keep strong representation
    general_domain_floor = {
        "日": 180, "号": 190, "年": 160, "点": 170, "分": 150, "秒": 220,
        "万": 280, "万元": 320, "亿": 280, "元": 260, "块": 240, "倍": 280, "折": 260,
        "成": 160, "期": 180, "岁": 280, "层": 240, "公里": 280, "公斤": 280,
        "小时": 300, "分钟": 280, "周年": 280, "年度": 260, "点钟": 260,
        "核": 260, "位": 190, "帧": 260, "线程": 260, "毫秒": 280, "字节": 280, "行": 210,
        "台": 240, "辆": 260, "种": 230, "重": 260, "代": 210, "维": 240, "线": 200,
        "班": 240, "顶": 260, "张": 200, "度": 220,
        "分之": 420, "除以": 380, "乘以": 360, "加": 180, "减": 260, "乘": 200, "除": 190,
        "到": 190, "至": 280, "比": 240,
    }
    for term, floor in general_domain_floor.items():
        general_scores[term] = max(general_scores.get(term, 0), floor)

    # De-lexicalized & anti-function negative PMI (never penalize 是 in general_int!)
    for term in ANTI_NUMERAL_TERMS:
        if term == "是":
            continue
        obs = prod_counts.get(term, 0)
        bg = bg_char[term] if len(term) == 1 else max(bg_two[term], 50)
        pmi = compute_pmi(obs, total_prod, bg, total_bg)
        yi_obs = yi_counts.get(term, 0)
        if yi_obs >= 100 and yi_obs / max(1, yi_obs + obs) > 0.78:
            pmi = min(pmi, -240)
        if term in {"这", "好", "越", "完", "原", "快", "被", "虽", "曾", "为", "真", "接", "见", "半", "办", "太", "可", "服", "中", "只", "禁止", "县城", "处以", "分支", "分值"}:
            pmi = min(pmi, -190 if term != "只" else -160)
        if pmi < 0:
            general_scores[term] = pmi

    # Remove calendar 月/月份 from general_int so only 1..=12 (slot:month_1_12) & 半 trigger them
    general_scores.pop("月", None)
    general_scores.pop("月份", None)

    rows.append(format_row("slot:general_int", "L", total_prod, general_scores))

    # 2. Sub-slots for Left numeric semantics
    rows.append(format_row("slot:month_1_12", "L", 18420, {
        "月": 420, "月份": 440, "点": 190, "点钟": 220, "日": 140, "号": 140, "维": 180, "线": 180, "越": -180,
    }))
    rows.append(format_row("slot:day_13_31", "L", 14200, {
        "日": 240, "号": 240, "分": 180, "分钟": 200, "月": -450, "月份": -450,
    }))
    rows.append(format_row("slot:day_after_month", "L", 9640, {
        "日": 380, "号": 360, "周": 180, "好": -260,
    }))
    rows.append(format_row("slot:minute_after_hour", "L", 6400, {
        "分": 360, "秒": 280, "份": -260,
    }))

    year_counts: collections.Counter = stats["year_counts"]
    total_year = max(1, sum(year_counts.values()))
    year_scores = {}
    for term, obs in year_counts.most_common(40):
        if obs >= 10:
            bg = bg_char[term] if len(term) == 1 else max(bg_two[term], 10)
            pmi = compute_pmi(obs, total_year, bg, total_bg)
            if pmi > 40:
                year_scores[term] = pmi
    year_scores.update({
        "年": max(year_scores.get("年", 0), 340),
        "年度": 340, "届": 360, "级": 220, "版": 240,
        "接": -260, "解": -240, "姐": -240, "念": -300,
    })
    rows.append(format_row("slot:year_4", "L", total_year, year_scores))

    rows.append(format_row("slot:radix_bit", "L", 4120, {
        "进制": 420, "核": 380, "位": 320, "字节": 310, "线程": 300,
        "禁止": -300, "和": -240, "为": -240, "县城": -220,
    }))
    rows.append(format_row("slot:fps_angle", "L", 3850, {
        "帧": 420, "度": 360, "真": -280, "都": -240,
    }))
    rows.append(format_row("slot:discount_num", "L", 4200, {
        "折": 400, "新": 280, "这": -240,
    }))
    rows.append(format_row("slot:chengse_new", "L", 1200, {
        "新": 380, "折": 160, "心": -180,
    }))
    rows.append(format_row("slot:room_num", "L", 2800, {
        "室": 440, "房": 280, "号": 260, "是": -200,
    }))
    rows.append(format_row("slot:decimal_float", "L", 7850, {
        "折": 380, "倍": 360, "度": 300, "万": 280, "万元": 320, "亿": 280,
        "元": 260, "公里": 280, "公斤": 280, "米": 220, "秒": 220,
        "这": -240, "被": -220,
        "月": -450, "月份": -450, "日": -450, "号": -450, "届": -450, "章": -450, "节": -450, "室": -450,
    }))

    di_counts: collections.Counter = stats["di_counts"]
    total_di = max(1, sum(di_counts.values()))
    di_scores = {}
    for ch, obs in di_counts.most_common(60):
        if obs >= 15 and ch in bg_char:
            pmi = compute_pmi(obs, total_di, bg_char[ch], total_bg)
            if pmi > 40:
                di_scores[ch] = pmi
    for term, floor in {"章": 360, "节": 360, "名": 340, "步": 340, "轮": 340, "代": 300, "层": 280, "次": 240, "届": 300, "季": 280, "集": 280, "期": 280, "位": 260, "题": 260, "页": 260}.items():
        di_scores[term] = max(di_scores.get(term, 0), floor)
    for neg, val in {"张": -240, "接": -260, "明": -240, "不": -280, "论": -240, "带": -240}.items():
        di_scores[neg] = val
    rows.append(format_row("slot:ordinal_di", "L", total_di, di_scores))

    rows.append(format_row("slot:currency_num", "L", 3400, {
        "万": 360, "万元": 380, "亿": 340, "元": 320, "块": 280, "完": -220,
    }))

    half_counts: collections.Counter = stats["half_counts"]
    total_half = max(1, sum(half_counts.values()))
    half_scores = {}
    for ch, obs in half_counts.most_common(40):
        if obs >= 10 and ch in bg_char:
            pmi = compute_pmi(obs, total_half, bg_char[ch], total_bg)
            if pmi > 40:
                half_scores[ch] = pmi
    half_scores.update({"斤": max(half_scores.get("斤", 0), 440), "小时": 340, "年": 260, "天": 260, "进": -220})
    rows.append(format_row("slot:han_half", "L", total_half, half_scores))

    # 3. Alnum & Committed ASCII slots (positive boosts only)
    rows.append(format_row("alnum:upper_a", "L", 8000, {"轮": 340, "股": 320, "级": 280, "区": 220, "组": 200, "类": 200}))
    rows.append(format_row("alnum:upper_b", "L", 8000, {"端": 380, "轮": 300, "股": 280, "级": 260, "站": 240, "区": 220}))
    rows.append(format_row("alnum:upper_c", "L", 8000, {"端": 380, "轮": 280, "位": 240, "级": 240, "区": 200}))
    rows.append(format_row("alnum:upper_g", "L", 3000, {"端": 340, "网": 200}))
    rows.append(format_row("alnum:upper_s", "L", 4000, {"级": 340, "区": 220, "型": 200}))
    rows.append(format_row("alnum:tier_code", "L", 2400, {"级": 360, "级别": 360, "故障": 240}))
    rows.append(format_row("alnum:quarter_code", "L", 1800, {"季度": 420, "财报": 340, "营收": 300}))
    rows.append(format_row("alnum:version_tag", "L", 3200, {"版": 380, "版本": 380}))
    rows.append(format_row("alnum:unit_ms", "L", 1600, {"延迟": 380, "耗时": 360, "超时": 320, "响应": 280}))
    rows.append(format_row("alnum:unit_res", "L", 1400, {"分辨率": 380, "画质": 340, "屏幕": 300, "视频": 280}))
    rows.append(format_row("alnum:http_status", "L", 1200, {"报错": 380, "错误": 340, "状态码": 340, "异常": 300}))
    rows.append(format_row("punct:at_mention", "L", 2000, {"所有人": 380, "全体成员": 380}))
    rows.append(format_row("slot:weekday_prefix", "L", 2400, {"一": 260, "二": 260, "三": 260, "四": 280, "五": 260, "六": 260, "日": 260}))

    merged_ascii: dict[str, dict[str, int]] = {}
    for tok, char_map in ascii_r.items():
        if len(tok) >= 2:
            merged_ascii[tok] = dict(char_map)
    for _fam, (tokens, boost_map) in DOMAIN_TOKEN_FAMILIES.items():
        for tok in tokens:
            entry = merged_ascii.setdefault(tok, {})
            for term, val in boost_map.items():
                entry[term] = max(entry.get(term, 0), val)
    for tok in sorted(merged_ascii):
        rows.append(format_row(f"ascii:{tok}", "L", 120, merged_ascii[tok]))

    # 4. Right-of-caret & Sandwich slots (R)
    right_counts: collections.Counter = stats["right_num_counts"]
    total_right = max(1, sum(v for k, v in right_counts.items() if len(k) == 1))
    right_scores = {}
    for term in ("约", "近", "超", "达", "共", "满", "前", "每", "逾", "零下"):
        obs = right_counts.get(term, 0)
        bg = bg_char[term] if len(term) == 1 else max(bg_two[term], 20)
        pmi = compute_pmi(obs, total_right, bg, total_bg) if obs > 0 else 180
        right_scores[term] = max(pmi, 220)
    right_scores.update({"约": max(right_scores["约"], 300), "近": max(right_scores["近"], 280), "超": max(right_scores["超"], 280), "共": max(right_scores["共"], 300), "第": 280, "月": -220, "越": -180, "进": -180, "公": -180})
    rows.append(format_row("right:num_general", "R", total_right, right_scores))
    rows.append(format_row("right:num_ordinal_unit", "R", 4200, {"第": 420, "共": 260, "前": 240, "地": -200}))
    rows.append(format_row("right:num_page_count", "R", 3600, {"共": 360, "约": 300, "近": 280, "第": 240, "公": -180}))
    rows.append(format_row("right:num_temp", "R", 1400, {"零下": 380, "约": 240, "近": 240, "令下": -240}))
    rows.append(format_row("sandwich:year_month_day", "R", 3200, {"月": 460, "约": -350, "越": -240}))
    rows.append(format_row("sandwich:hour_minute", "R", 2600, {"点": 420, "比": 260, "到": 240}))
    rows.append(format_row("sandwich:num_range", "R", 3800, {"到": 380, "至": 360, "道": -200}))

    # 5. Intra-clause Noun->Measure & Paired-Concept slots (C)
    rows.append(format_row("clause_measure:plant", "C", 900, {"棵": 420, "可": -220}))
    rows.append(format_row("clause_measure:granule", "C", 900, {"颗": 400, "可": -220}))
    rows.append(format_row("clause_measure:artwork", "C", 900, {"幅": 420, "服": -220}))
    rows.append(format_row("clause_measure:pairset", "C", 900, {"副": 400, "服": -220}))
    rows.append(format_row("clause_measure:machine", "C", 1400, {"台": 360, "太": -180}))
    rows.append(format_row("clause_measure:vehicle", "C", 1400, {"辆": 360, "两": -180}))

    pairs = [
        ("甲方", "乙方"), ("乙方", "甲方"),
        ("公钥", "私钥"), ("私钥", "公钥"),
        ("入参", "出参"), ("出参", "入参"),
        ("形参", "实参"), ("实参", "形参"),
        ("黑名单", "白名单"), ("白名单", "黑名单"),
        ("前端", "后端"), ("后端", "前端"),
        ("客户端", "服务端"), ("服务端", "客户端"),
        ("序列化", "反序列化"), ("乐观锁", "悲观锁"),
        ("同比", "环比"), ("环比", "同比"),
        ("上行", "下行"), ("下行", "上行"),
    ]
    for src, dst in pairs:
        rows.append(format_row(f"clause_pair:{src}", "C", 600, {dst: 380}))

    report = {
        "corpus_lines_scanned": stats["total_lines"],
        "excluded_benchmark_lines": stats["excluded_lines"],
        "total_rows": len(rows),
        "ascii_token_rows": sum(1 for r in rows if r.startswith("ascii:")),
        "general_int_terms": len(general_scores),
    }
    return rows, report


def main() -> None:
    cnime_root = Path(__file__).resolve().parents[1]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--corpus",
        type=Path,
        required=True,
        help="Path to the input general/chat text corpus (required; pass explicitly).",
    )
    parser.add_argument(
        "--ascii-adjacency",
        type=Path,
        default=cnime_root / "assets/lexicon/cnime-ascii-adjacency.tsv",
        help="Path to existing ASCII adjacency TSV (default: projects/cnime/assets/lexicon/cnime-ascii-adjacency.tsv).",
    )
    parser.add_argument(
        "--exclude-benchmark",
        type=Path,
        default=None,
        help="Optional path to an evaluation benchmark JSONL file for zero-leakage line exclusion.",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=cnime_root / "assets/lexicon/cnime-structured-adjacency.tsv",
        help="Output path for the structured adjacency TSV (default: projects/cnime/assets/lexicon/cnime-structured-adjacency.tsv).",
    )
    parser.add_argument(
        "--report",
        type=Path,
        default=None,
        help="Optional output path for the JSON build report.",
    )
    parser.add_argument("--max-lines", type=int, default=None)
    args = parser.parse_args()

    if not args.corpus.is_file():
        parser.error(f"--corpus file not found: {args.corpus}")
    if args.exclude_benchmark is not None and not args.exclude_benchmark.is_file():
        parser.error(f"--exclude-benchmark file not found: {args.exclude_benchmark}")

    exclusions = load_benchmark_exclusions(args.exclude_benchmark)
    ascii_r = parse_ascii_adjacency_r(args.ascii_adjacency)
    stats = mine_corpus(args.corpus, exclusions, max_lines=args.max_lines)
    rows, report = build_rows(stats, ascii_r)

    header = [
        "# cnime-structured-adjacency-v1",
        f"# corpus-sha256 {sha256_file(args.corpus)}; benchmark-excluded-lines {stats['excluded_lines']}",
        f"# smoothing {SMOOTHING:g}; pmi in hundredths of a nat clamped [{MIN_PMI_X100}, {MAX_PMI_X100}]",
        "# slot_key<TAB>side(L|R|C)<TAB>occurrences<TAB>term:score_x100,...",
    ]
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text("\n".join(header + rows) + "\n", encoding="utf-8", newline="\n")

    report["output_path"] = str(args.out)
    report["output_bytes"] = args.out.stat().st_size
    report["output_sha256"] = sha256_file(args.out)
    if args.report is not None:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
