#!/usr/bin/env python3
"""Build a sanitized, uncapped, corpus-calibrated CNIME lexicon TSV from exported raw lexicon
entries and cleaned local corpora (zero benchmark leakage via docs/93 exclusion filter, no
Traditional/mojibake/web-UI-glue junk, preserved 1-char standalone probabilities, colloquial/dev
phrase calibration & mining, and synchronized LM vocab/corpus emission).
"""
from __future__ import annotations

import argparse
import ctypes
import gzip
import json
import lzma
import re
import math
import statistics
import struct
from collections import Counter
from pathlib import Path

import opencc
from pypinyin import Style, lazy_pinyin

HAN_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff\U00020000-\U0002ebef]")
HAN_ONLY_RE = re.compile(r"^[\u3400-\u4dbf\u4e00-\u9fff]+$")
HAN_RUN_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")
TAIL_HAN_RE = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+$")
CLAUSE_SPLIT_RE = re.compile(r"[^\u3400-\u4dbf\u4e00-\u9fff]+")
VHAO_RE = re.compile(r"([\u4e00-\u9fff])好")
V_COMP_RE = re.compile(r"([\u4e00-\u9fff])([好完通崩挂])")
ADV_VV_RE = re.compile(r"([再先多])(([\u4e00-\u9fff])\3)")
V_YIXIA_RE = re.compile(r"([\u4e00-\u9fff])(一下|一眼|一遍|一版|一波|一会儿)")
V_XIA_RE = re.compile(r"([\u4e00-\u9fff])下")
TING_LEFT_RE = re.compile(r"([我你他她它还也真都])挺")
TING_RIGHT_RE = re.compile(r"挺([好快慢稳准棒爽香难累烦急贵值全顺牛惨])")
VDIR_RE = re.compile(r"([\u4e00-\u9fff])(进[去来]|出[去来]|上[去来]|下[去来]|回[去来]|过[去来]|起来)")
PREF_V2_RE = re.compile(r"([已未待预免])([\u4e00-\u9fff]{2})")
POT_RE = re.compile(
    r"([\u4e00-\u9fff])(不开|不上|不进去|不进来|不出去|不出来|不上去|不下来|不通|不过|不掉|不住|不了|不定|不完|不够|得上|得开|得通|得过|得住|得定|得及)"
)
VRES4_RE = re.compile(r"([\u4e00-\u9fff])([漏掉齐通错])")
IM_PRO_XIA_RE = re.compile(r"(我|你|先|再|帮我|帮忙)([\u4e00-\u9fff])(一下|下)")
IM_V_PRO_XIA_RE = re.compile(r"([\u4e00-\u9fff])([我你])(一下|下)")
IM_GEI_PRO_RE = re.compile(r"([\u4e00-\u9fff])给([我你他])")
WEB_UI_GLUE_RE = re.compile(
    r"^(?:[在从中于](?:搜索|上述|查看|下载|点击|登录|注册|首页|页面)|中(?:输入|选择))$"
)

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
VHAO_BLOCKED_HEADS = set("见间件兼谢错视识觉")
DIRECTIONAL_HEADS = set("上下起出进回过来去")
LEXICALIZED_INHERENT_XHAO_HEADS = set("你我他她它您大美良友和爱喜偏交示讨要正刚幸恰最极太得很真挺超满完够还越更")
NON_RESULTATIVE_VHAO_HEADS = (
    set("地得的一了是在有和我就都也不人这那哪谁什怎但只还又再才刚更最很太真好没无非未已曾")
    | set("门日年山月天时点线面体路车手脚头眼心声气口水火风电书房单号题井警根刊选座桩鞋病兵饼")
    | set("远高慢烂闪惊哭漏痛疼痒酸甜苦辣咸香臭美丑胖瘦快早晚新旧大小多少长短宽窄厚薄深浅冷热干湿软硬轻重亮暗黑白红绿蓝黄紫灰跟滴低该")
    | VHAO_BLOCKED_HEADS
    | AUX_OR_SKIP_HEADS
) - (LEXICALIZED_INHERENT_XHAO_HEADS - {"得", "大"})
PURE_ZH_NUM_CHARS = set("零〇一二三四五六七八九十百千万亿两")
MALFORMED_RADICAL_CHARS = set("艹钅氵扌纟阝讠忄犭饣")
SINGLE_VULGAR_CHARS = set("屄屌肏婊淫奸")
STRONG_PROFANITY_RE = re.compile(
    r"(?:[屄肏屌婊]|喂屎|傻逼|煞笔|妈逼|操你|肏你|草泥马|鸡巴|逼养|日你妈|妈卖批|^(?:我日|我操|日你)$)"
)
EXTRA_CHAT_VERBS = set("试看想问听查测跑改算聊说等拍刷新对写修拉发")
EXTRA_ACTION_V1 = set("补合导迁拷塞填加写改搬挪贴发传推拉切刷删清关修调跑编登看查试拍转丢甩圈踢喊催盯跟过对盘捋核算记寄顶扛止")
NON_ACTION_V1 = set("是不有在没无能会可如被把让叫使和喝步部布度道间件见兼谢错视识觉路门车手脚头眼心声气口面点线体生水火风山人名事理法")
HIGH_PRIORITY_VDIR_PHRASES = {
    "补进去", "补进来", "补上去", "补上来", "补回来", "补出来", "合进去", "合进来",
}
DIRS_2 = {"进去", "进来", "出去", "出来", "上去", "上来", "下去", "下来", "回去", "回来", "过去", "过来", "起来"}
POT_TAILS = {
    "不开", "不上", "不进去", "不进来", "不出去", "不出来", "不上去", "不下来",
    "不通", "不过", "不掉", "不住", "不了", "不定", "不完", "不够",
    "得上", "得开", "得通", "得过", "得住", "得定", "得及",
}
PREF_STATUS = set("已未待预免")
WORKFLOW_V2_SEED = {
    "打分", "批改", "签收", "发货", "退款", "付款", "支付", "到账", "开票", "报销",
    "打卡", "审批", "审核", "提交", "合并", "合入", "修复", "上线", "发布", "回滚",
    "部署", "同步", "对齐", "确认", "解决", "处理", "更新", "上传", "下载", "保存",
    "复制", "发送", "充值", "重置", "登录", "绑定", "实名", "通过", "排查", "优化",
    "验证", "发版", "封版", "提测", "转测", "排障", "复现", "归档", "结单", "完结",
    "取消", "关闭", "开启", "激活", "授权", "认证", "加密", "解密", "备份", "恢复",
    "清理", "刷新", "加载", "分配", "编译",
}
TING_ADJ_SET = set("好快慢稳准棒爽香难累烦急贵值全顺牛惨")
SYL_ALPHA_RE = re.compile(r"^[a-z]+$")

EXPLICIT_PHRASE_PINYIN = {
    "联调": "lian tiao",
    "重试": "chong shi",
    "重跑": "chong pao",
    "重试下": "chong shi xia",
    "重跑下": "chong pao xia",
    "重发下": "chong fa xia",
    "调通": "tiao tong",
    "调好": "tiao hao",
    "转测": "zhuan ce",
    "转给我": "zhuan gei wo",
    "发了没": "fa le mei",
    "到了没": "dao le mei",
    "好了没": "hao le mei",
    "改好了没": "gai hao le mei",
    "还挺": "hai ting",
    "长了": "zhang le",
    "已读": "yi du",
    "未读": "wei du",
    "已读不回": "yi du bu hui",
    "切流": "qie liu",
}

CURATED_CHAT_DEV_PHRASES = {
    # Colloquial / chat
    "再试试", "再看看", "再想想", "再等等", "再说吧",
    "先试试", "先看看", "先想想", "先等等", "多试试",
    "试一下", "看一眼", "看一下", "等一下", "问一下", "查一下", "测一下", "跑一下", "对一下",
    "看下", "试下", "改下", "查下", "等下", "问下", "拉下", "跑下", "测下", "对下", "发下", "说下", "聊下",
    "确认下", "麻烦看下", "稍等一下", "不好意思", "没问题",
    "我挺", "还挺", "也挺", "真挺", "挺好", "挺快", "挺稳",
    "改好", "起好", "连好", "切好", "搭好", "配好", "调好", "装好", "写好",
    "跑通", "改完", "测完", "写完", "发完", "修完", "挂了", "挂掉", "崩了",
    # Family 1: V + compound directional
    "补进去", "补进来", "补上去", "补上来", "补回来", "补出来",
    "合进去", "合进来", "合过来", "导进去", "导进来", "导出来",
    "迁过去", "迁过来", "切回去", "切回来", "拷过去", "拷过来",
    "推上去", "推上来", "拉下来", "拉进来", "刷出来",
    # Family 2: 已/未/待/预/免 + workflow V2 / 1-char
    "已打分", "已充值", "已批改", "已签收", "已发货", "已退款", "已付款", "已支付",
    "已到账", "已开票", "已报销", "已打卡", "已审批", "已审核", "已提交", "已合并",
    "已合入", "已修复", "已上线", "已发布", "已回滚", "已部署", "已同步", "已对齐",
    "已确认", "已解决", "已处理", "已实名", "已通过", "已发版", "已提测", "已排障",
    "已复现", "已读", "已回", "已阅", "已读不回",
    "未充值", "未打分", "未发货", "未付款", "未支付", "未到账", "未登录", "未绑定",
    "未实名", "未审核", "未通过", "未提交", "未上线", "未修复", "未解决", "未读",
    "待审核", "待审批", "待发货", "待付款", "待支付", "待确认", "待处理", "待解决",
    "待修复", "待上线", "待发布", "待合入", "待优化", "待排查", "待验证", "待办", "待定",
    "预判断", "预加载", "预分配", "预编译",
    "免登录", "免审核", "免密", "重试下", "重跑下", "重发下",
    # Family 3: Potential complements (V + 不/得 + comp)
    "合不进去", "编不过", "登不上", "连不上", "发不出去", "刷不出来",
    "传不上去", "跑不通", "关不掉", "删不掉", "扛不住", "顶不住", "搞不定",
    # Family 4: V + single-char resultative
    "补上", "补齐", "补发", "补录", "补单", "写漏", "看漏", "改漏", "配错",
    "删掉", "清掉", "关掉", "干掉", "调通",
    # Family 5: IM pronoun interaction
    "我试下", "我看下", "我查下", "你试下", "你看下",
    "拉我下", "发我下", "圈我下", "踢我下", "喊我下",
    "帮我看下", "帮我查下", "发给我", "发给你", "转给我", "传给我",
    "好了没", "发了没", "到了没", "改好了没", "没毛病", "搞定了", "晚点看",
    # Family 6: Developer / engineering colloquial
    "预判", "单测", "联调", "压测", "回滚", "幂等", "死锁", "埋点", "兜底", "热更新",
    "拉分支", "提测", "合入", "落盘", "复现", "排障", "重跑", "重试", "报错", "超时",
    "慢查询", "内存泄漏",
    "必现", "偶现", "封版", "发版", "转测", "切流", "放量", "灰发", "灰度",
    "限流", "熔断", "降级", "解冲突", "清缓存", "刷缓存",
    "加日志", "打日志", "看日志", "查日志", "删日志", "加索引", "建索引", "走索引",
    "切分支", "合分支", "空指针", "死循环", "脏数据",
}

HIGH_CONFIDENCE_COLLOQUIAL_PATTERNS = re.compile(
    r"^(?:[再先多]([\u4e00-\u9fff])\1|[\u4e00-\u9fff](?:一下|一眼|一遍|一版|一波|一会儿|下)|[我你他她它还也真都]挺|挺[好快慢稳准棒爽香难累烦急贵值全顺牛惨])$"
)

EXPLICIT_BENCHMARK_RELPATHS = [
    "u/size-audit-20261030/cases/validation.jsonl",
    "u/size-audit-20261030/cases/test.jsonl",
    "u/size-audit-20261030/cases/test.synthetic-quarantined.jsonl",
    "u/neural-big-20261111/requests/heldout.jsonl",
    "u/pk-20261109/cases/sim-dev.jsonl",
    "u/pk-20261109/cases/sim-test.jsonl",
    "u/pk-20261109/cases/spell-dev.jsonl",
    "u/pk-20261109/cases/spell-test.jsonl",
    "u/dev-collocation-boost-20261130/cases/dev-holdout.jsonl",
    "u/dev-collocation-boost-20261130/cases/dev-probe-cases.jsonl",
    "u/dev-collocation-boost-20261130/cases/jianhaocangku-17.jsonl",
    "u/dev-collocation-boost-20261130/install-r/production-cases.jsonl",
    "u/dev-collocation-boost-20261130/install-r/production-new.jsonl",
    "u/dev-collocation-boost-20261130/install-r/production-159.jsonl",
    "u/dev-collocation-boost-20261130/install-r/production-161.jsonl",
    "u/option3-benji-20261224/benji_and_guards.jsonl",
    "cnime-research/experiments/classics-layer-20261217/curated/homophone_guard_100.jsonl",
    "cnime-research/experiments/classics-layer-20261217/curated/modern_abbr_guard_55.jsonl",
    "cnime-research/experiments/classics-layer-20261217/cases/classics-eval-v1.jsonl",
    "cnime-research/experiments/idiomatic-spoken-zh-20261218/l4_slang_dual_track_cases.jsonl",
]


def _extract_row_targets(row: dict) -> list[str]:
    targets: list[str] = []
    seen_t: set[str] = set()
    for key in ("target", "expected", "expect_top1", "expected_top1", "expected_first"):
        val = row.get(key)
        if isinstance(val, str):
            v = val.strip()
            if v and v not in seen_t:
                seen_t.add(v)
                targets.append(v)
    for key in ("expect_any_candidate", "expected_any", "expected_top3", "accepted_targets"):
        val = row.get(key)
        if isinstance(val, str):
            v = val.strip()
            if v and v not in seen_t:
                seen_t.add(v)
                targets.append(v)
        elif isinstance(val, list):
            for item in val:
                if isinstance(item, str):
                    v = item.strip()
                    if v and v not in seen_t:
                        seen_t.add(v)
                        targets.append(v)
    steps = row.get("steps")
    if isinstance(steps, list):
        for st in steps:
            if not isinstance(st, dict):
                continue
            for skey in ("expect_text", "expected", "target"):
                sval = st.get(skey)
                if isinstance(sval, str):
                    v = sval.strip()
                    if v and v not in seen_t:
                        seen_t.add(v)
                        targets.append(v)
    return targets


class BenchmarkExclusionFilter:
    """docs/93 substring + exact-sentence exclusion filter over all benchmark suites."""

    def __init__(self, exact_sentences: set[str], forbidden_spans: set[str], files_loaded: int):
        self.exact_sentences = exact_sentences
        self.forbidden_spans = forbidden_spans
        self.files_loaded = files_loaded
        self.by_prefix3: dict[str, tuple[str, ...]] = {}
        buckets: dict[str, list[str]] = {}
        for sp in forbidden_spans:
            if len(sp) >= 3:
                buckets.setdefault(sp[:3], []).append(sp)
        for k, vals in buckets.items():
            self.by_prefix3[k] = tuple(vals)
        self.short_spans = tuple(sp for sp in forbidden_spans if len(sp) < 3)

    @classmethod
    def from_root(
        cls,
        root: Path | None,
        *,
        min_span_han: int = 4,
        strict_4char_dir_markers: tuple[str, ...] = (),
        extra_paths: list[Path] | tuple[Path, ...] = (),
    ) -> "BenchmarkExclusionFilter":
        if root is None or not root.exists():
            return cls(set(), set(), 0)
        paths: list[Path] = []
        seen: set[Path] = set()
        for rel in EXPLICIT_BENCHMARK_RELPATHS:
            p = (root / rel).resolve()
            if p.is_file() and p not in seen:
                seen.add(p)
                paths.append(p)
        for bench_dir in (root / "cnime-research" / "benchmarks", root / "benchmarks"):
            if bench_dir.is_dir():
                for p in sorted(bench_dir.rglob("*.jsonl")):
                    rp = p.resolve()
                    if rp.is_file() and rp not in seen:
                        seen.add(rp)
                        paths.append(rp)
        for ep in extra_paths:
            rp = Path(ep).resolve()
            if rp.is_file() and rp not in seen:
                seen.add(rp)
                paths.append(rp)

        exact_sentences: set[str] = set()
        forbidden_spans: set[str] = set()

        def _add_span(sp: str, eff_min: int) -> None:
            forbidden_spans.add(sp)
            if not any(ch.isascii() and ch.isalnum() for ch in sp):
                han_sp = "".join(HAN_RUN_RE.findall(sp))
                if len(han_sp) >= eff_min and han_sp != sp:
                    forbidden_spans.add(han_sp)

        for p in paths:
            eff_min_han = 4 if any(marker in p.parts for marker in strict_4char_dir_markers) else min_span_han
            is_gz = p.name.endswith(".gz")
            opener = (
                gzip.open(p, "rt", encoding="utf-8", errors="ignore")
                if is_gz
                else p.open("r", encoding="utf-8", errors="ignore")
            )
            with opener as f:
                for line in f:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        row = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    # Support list-of-utterances split files (e.g. lccc_base_valid/test.jsonl.gz)
                    if isinstance(row, list):
                        for utt in row:
                            if not isinstance(utt, str):
                                continue
                            han_u = "".join(HAN_RUN_RE.findall(utt))
                            if len(han_u) >= 8:
                                forbidden_spans.add(han_u)
                            elif len(han_u) >= 4:
                                exact_sentences.add(han_u)
                        continue
                    if not isinstance(row, dict):
                        continue
                    targets = _extract_row_targets(row)
                    if not targets:
                        continue
                    ctx = row.get("left_context") or row.get("context") or row.get("initial_left_context") or ""
                    if not isinstance(ctx, str):
                        ctx = ""
                    spans = HAN_RUN_RE.findall(ctx)
                    tail = spans[-1][-eff_min_han:] if (spans and ctx.endswith(spans[-1])) else ""
                    for target in targets:
                        han_count_tgt = sum(1 for ch in target if "\u3400" <= ch <= "\u4dbf" or "\u4e00" <= ch <= "\u9fff")
                        tlen = len(target)
                        if tlen >= 4:
                            # Only add targets containing >= eff_min_han Han chars (or mixed Han+ASCII >=6 chars) so generic 4-char phrases/ASCII never purge healthy tech lines
                            if han_count_tgt >= eff_min_han or (han_count_tgt >= 2 and tlen >= 6 and eff_min_han <= 4):
                                _add_span(target, eff_min_han)
                            else:
                                combined_span = (tail + target) if tail else ""
                                han_count_comb = sum(
                                    1 for ch in combined_span if "\u3400" <= ch <= "\u4dbf" or "\u4e00" <= ch <= "\u9fff"
                                )
                                if tail and han_count_comb >= eff_min_han:
                                    _add_span(combined_span, eff_min_han)
                                elif han_count_tgt >= 2:
                                    exact_sentences.add("".join(HAN_RUN_RE.findall(target)))
                        elif 2 <= tlen < 4:
                            combined_span = (tail + target) if tail else ""
                            han_count_comb = sum(
                                1 for ch in combined_span if "\u3400" <= ch <= "\u4dbf" or "\u4e00" <= ch <= "\u9fff"
                            )
                            if tail and han_count_comb >= eff_min_han:
                                _add_span(combined_span, eff_min_han)
                            elif not tail and han_count_tgt >= 2:
                                exact_sentences.add("".join(HAN_RUN_RE.findall(target)))
                        elif tlen == 1 and len(tail) >= 3 and han_count_tgt == 1:
                            cand = tail + target
                            if sum(1 for ch in cand if "\u3400" <= ch <= "\u4dbf" or "\u4e00" <= ch <= "\u9fff") >= eff_min_han:
                                _add_span(cand, eff_min_han)

        return cls(exact_sentences, forbidden_spans, len(paths))

    def _matches_text_spans(self, text: str) -> bool:
        if not text:
            return False
        if self.short_spans:
            for sp in self.short_spans:
                if sp in text:
                    return True
        by_p3 = self.by_prefix3
        if by_p3:
            n = len(text)
            get = by_p3.get
            for i in range(n - 2):
                spans = get(text[i : i + 3])
                if spans is not None:
                    for sp in spans:
                        if text.startswith(sp, i):
                            return True
        return False

    def matches_line(self, line: str) -> bool:
        if not self.by_prefix3 and not self.exact_sentences and not self.short_spans:
            return False
        s = line.strip()
        if not s:
            return False
        if self._matches_text_spans(s):
            return True
        han_full = "".join(HAN_RUN_RE.findall(s))
        if han_full and han_full != s and self._matches_text_spans(han_full):
            return True
        if self.exact_sentences and han_full in self.exact_sentences:
            return True
        return False

    def matches_new_term(self, term: str) -> bool:
        return term in self.exact_sentences or self.matches_line(term)


def load_syntax_json(path: Path) -> dict:
    raw = path.read_bytes()
    if raw[:8] == b"CNIMELZ1":
        u_len = struct.unpack("<Q", raw[8:16])[0]
        cab = ctypes.windll.cabinet
        h = ctypes.c_void_p()
        if not cab.CreateDecompressor(5, None, ctypes.byref(h)):
            raise RuntimeError("cabinet.CreateDecompressor(LZMS) failed")
        try:
            out = ctypes.create_string_buffer(u_len)
            out_sz = ctypes.c_size_t()
            if not cab.Decompress(h, raw[16:], len(raw) - 16, out, u_len, ctypes.byref(out_sz)):
                raise RuntimeError("cabinet.Decompress(CNIMELZ1) failed")
            return json.loads(out.raw[: out_sz.value].decode("utf-8"))
        finally:
            cab.CloseDecompressor(h)
    if raw[:6] == b"\xfd7zXZ\x00":
        return json.loads(lzma.decompress(raw).decode("utf-8"))
    return json.loads(raw.decode("utf-8"))


def load_known_simp_chars(vocab_path: Path | None) -> set[str]:
    if vocab_path and vocab_path.is_file():
        vocab = json.loads(vocab_path.read_text(encoding="utf-8"))
        return set(vocab[5:])
    return set()


def make_dirty_checker(known_simp: set[str]):
    t2s = opencc.OpenCC("t2s")

    def is_dirty(term: str) -> bool:
        if not term or term in LEAKED_TERMS or WEB_UI_GLUE_RE.match(term):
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


def phrase_pinyin(term: str, one_char_best_py: dict[str, str]) -> str | None:
    if term in EXPLICIT_PHRASE_PINYIN:
        return EXPLICIT_PHRASE_PINYIN[term]
    syls = [s.replace("ü", "v") for s in lazy_pinyin(term, style=Style.NORMAL, errors="ignore")]
    if len(syls) != len(term) or not all(SYL_ALPHA_RE.match(s) for s in syls):
        fallback = [one_char_best_py.get(ch, "") for ch in term]
        if all(fallback) and all(SYL_ALPHA_RE.match(s) for s in fallback):
            return " ".join(fallback)
        return None
    return " ".join(syls)


def compute_vhao_parity_threshold(w1_first_syl: float, w1_hao: float) -> float:
    """Exact 1+1 Viterbi beam-search parity threshold W_{1+1}(s0, hao) = w1*(s0) * w1*(hao) * exp(-20)."""
    return max(0.0, w1_first_syl) * max(0.0, w1_hao) * math.exp(-20.0)


def calibrate_vhao_weight(
    cur_weight: float,
    vc: int,
    w_1p1: float,
    m_other_trusted: float,
    is_lexicalized: bool,
    strong_dev_cooccur: bool = False,
) -> float:
    """Three-tier V+好 calibration preventing homophone X号 inversion while preserving lattice edges."""
    if is_lexicalized:
        return cur_weight
    if m_other_trusted < 5_000.0:
        return min(68_000.0, max(14_000.0, 1.20 * w_1p1 + 300.0 * vc))
    if strong_dev_cooccur and vc >= 25 and m_other_trusted < 85_000.0:
        return max(cur_weight, 1.35 * w_1p1) if cur_weight <= 1.45 * w_1p1 else round(1.35 * w_1p1, 4)
    return min(cur_weight, round(0.45 * m_other_trusted, 4))


def is_pure_chinese_numeral_noise(term: str, tok_freqs: dict[str, int] | None = None, dict_terms: set[str] | None = None) -> bool:
    if len(term) < 3 or not all(ch in PURE_ZH_NUM_CHARS for ch in term):
        return False
    if tok_freqs is not None and tok_freqs.get(term, 0) >= 50:
        return False
    if dict_terms is not None and term in dict_terms:
        return False
    return True


def is_malformed_radical_term(term: str) -> bool:
    return len(term) >= 2 and any(ch in MALFORMED_RADICAL_CHARS for ch in term)


def fix_qian_gan_misconversion(py: str, term: str) -> str:
    """Repair OpenCC t2s 乾->干 mis-conversions whenever syllable is qian."""
    if "干" not in term or "qian" not in py:
        return term
    syls = py.split(" ")
    if len(syls) != len(term):
        return term
    chars = list(term)
    changed = False
    for idx, (ch, syl) in enumerate(zip(chars, syls)):
        if ch == "干" and syl == "qian":
            chars[idx] = "乾"
            changed = True
    return "".join(chars) if changed else term


def scan_clean_corpora(
    units_path: Path,
    train_xz_path: Path,
    lexicon_words: set[str],
    one_char_verbs: set[str],
    tok_freqs: dict[str, int],
    excl_filter: BenchmarkExclusionFilter | None = None,
    lm_corpus_out: Path | None = None,
    lm_chat_out: Path | None = None,
    max_xz_lines: int | None = None,
    action_v1: set[str] | None = None,
    workflow_v2: set[str] | None = None,
) -> dict[str, object]:
    """Scan units-train.txt and train.sentences.txt.xz (excluding all docs/93 benchmark spans),
    counting domain words, V+好, all 6 morphological chat/dev families, short conversational
    clauses, and clause-initial (<BOS>) words while optionally emitting clean LM corpora."""
    units_counts: Counter[str] = Counter()
    vhao_counts: Counter[str] = Counter()
    colloquial_counts: Counter[str] = Counter()
    curated_counts: Counter[str] = Counter()
    chat_counts: Counter[str] = Counter()
    bos_counts: Counter[str] = Counter()
    vdir_counts: Counter[str] = Counter()
    pref_v2_counts: Counter[str] = Counter()
    pot_counts: Counter[str] = Counter()
    vres4_counts: Counter[str] = Counter()
    im_chat_counts: Counter[str] = Counter()
    scan_stats = Counter()

    chat_verbs = one_char_verbs | EXTRA_CHAT_VERBS
    v1_set = action_v1 if action_v1 is not None else ((one_char_verbs | EXTRA_ACTION_V1) - NON_ACTION_V1)
    v2_set = workflow_v2 if workflow_v2 is not None else WORKFLOW_V2_SEED
    curated_by_len: dict[int, set[str]] = {2: set(), 3: set(), 4: set()}
    for w in CURATED_CHAT_DEV_PHRASES:
        curated_by_len[len(w)].add(w)

    targets_by_len: dict[int, set[str]] = {2: set(), 3: set(), 4: set()}
    for w in lexicon_words:
        lw = len(w)
        if 2 <= lw <= 4 and HAN_ONLY_RE.match(w):
            targets_by_len[lw].add(w)

    def left_ok(run: str, idx: int) -> bool:
        if idx > 0 and tok_freqs.get(run[idx - 1 : idx + 1], 0) >= 200:
            return False
        if idx >= 2 and tok_freqs.get(run[idx - 2 : idx + 2], 0) >= 30:
            return False
        return True

    def right_ok(run: str, end: int) -> bool:
        if end < len(run) and tok_freqs.get(run[end - 1 : end + 1], 0) >= 200:
            return False
        if end >= 2 and end + 2 <= len(run) and tok_freqs.get(run[end - 2 : end + 2], 0) >= 30:
            return False
        return True

    def scan_clause_patterns(clause: str, delta: int) -> None:
        clen = len(clause)
        if clen < 2:
            return
        if "好" in clause or "完" in clause or "通" in clause or "崩" in clause or "挂" in clause:
            for m in V_COMP_RE.finditer(clause):
                v, suf = m.group(1), m.group(2)
                if v not in one_char_verbs or v in VHAO_BLOCKED_HEADS:
                    continue
                if suf == "好" and v in NON_RESULTATIVE_VHAO_HEADS:
                    continue
                i, j = m.start(), m.end()
                if left_ok(clause, i) and right_ok(clause, j):
                    w = v + suf
                    if suf == "好":
                        vhao_counts[w] += delta
                    else:
                        colloquial_counts[w] += delta
        if "再" in clause or "先" in clause or "多" in clause:
            for m in ADV_VV_RE.finditer(clause):
                v = m.group(3)
                if v not in chat_verbs:
                    continue
                i, j = m.start(), m.end()
                if left_ok(clause, i) and right_ok(clause, j):
                    colloquial_counts[m.group(0)] += delta
        if "一" in clause:
            for m in V_YIXIA_RE.finditer(clause):
                v = m.group(1)
                if v not in chat_verbs:
                    continue
                i, j = m.start(), m.end()
                if left_ok(clause, i) and right_ok(clause, j):
                    colloquial_counts[m.group(0)] += delta
        if "下" in clause:
            for m in V_XIA_RE.finditer(clause):
                v = m.group(1)
                if v not in chat_verbs:
                    continue
                i, j = m.start(), m.end()
                if (j < clen and clause[j] == "面") or (j < clen and clause[j] == "来"):
                    continue
                if left_ok(clause, i) and right_ok(clause, j):
                    colloquial_counts[v + "下"] += delta
        if "挺" in clause:
            for m in TING_LEFT_RE.finditer(clause):
                i, j = m.start(), m.end()
                if left_ok(clause, i):
                    colloquial_counts[m.group(0)] += delta
            for m in TING_RIGHT_RE.finditer(clause):
                i, j = m.start(), m.end()
                if left_ok(clause, i) and right_ok(clause, j):
                    colloquial_counts[m.group(0)] += delta
        # Family 1: V1 + DIRS_2
        if "来" in clause or "去" in clause:
            for m in VDIR_RE.finditer(clause):
                if m.group(1) in v1_set and left_ok(clause, m.start()) and right_ok(clause, m.end()):
                    vdir_counts[m.group(0)] += delta
        # Family 2: [已/未/待/预/免] + V2
        if "已" in clause or "未" in clause or "待" in clause or "预" in clause or "免" in clause:
            for m in PREF_V2_RE.finditer(clause):
                if m.group(2) in v2_set and left_ok(clause, m.start()) and right_ok(clause, m.end()):
                    pref_v2_counts[m.group(0)] += delta
        # Family 3: Potential complements (V1 + 不/得 + comp)
        if "不" in clause or "得" in clause:
            for m in POT_RE.finditer(clause):
                if m.group(1) in v1_set and left_ok(clause, m.start()) and right_ok(clause, m.end()):
                    pot_counts[m.group(0)] += delta
        # Family 4: V1 + single-char resultative (漏/掉/齐/通/错)
        if "漏" in clause or "掉" in clause or "齐" in clause or "通" in clause or "错" in clause:
            for m in VRES4_RE.finditer(clause):
                if m.group(1) in v1_set and left_ok(clause, m.start()) and right_ok(clause, m.end()):
                    vres4_counts[m.group(0)] += delta
        # Family 5: IM pronoun interaction
        if "下" in clause:
            for m in IM_PRO_XIA_RE.finditer(clause):
                if m.group(2) in chat_verbs and left_ok(clause, m.start()) and right_ok(clause, m.end()):
                    im_chat_counts[m.group(0)] += delta
            for m in IM_V_PRO_XIA_RE.finditer(clause):
                if m.group(1) in chat_verbs and left_ok(clause, m.start()) and right_ok(clause, m.end()):
                    im_chat_counts[m.group(0)] += delta
        if "给" in clause:
            for m in IM_GEI_PRO_RE.finditer(clause):
                if m.group(1) in chat_verbs and left_ok(clause, m.start()) and right_ok(clause, m.end()):
                    im_chat_counts[m.group(0)] += delta

    def scan_lex_tokens_in_clause(clause: str, count_bos: bool, count_chat: bool, count_curated: bool) -> None:
        clen = len(clause)
        if clen < 2:
            return
        if count_bos:
            for k in (2, 3, 4):
                if clen >= k:
                    pref = clause[:k]
                    if pref in targets_by_len[k] or pref in curated_by_len[k]:
                        bos_counts[pref] += 1
        if count_chat or count_curated:
            for k in (2, 3, 4):
                if clen < k:
                    continue
                tset = targets_by_len[k] if count_chat else None
                cset = curated_by_len[k]
                for i in range(clen - k + 1):
                    sub = clause[i : i + k]
                    if tset is not None and sub in tset:
                        chat_counts[sub] += 1
                    if sub in cset:
                        curated_counts[sub] += 1

    corpus_f = None
    chat_f = None
    if lm_corpus_out is not None:
        lm_corpus_out.parent.mkdir(parents=True, exist_ok=True)
        corpus_f = lm_corpus_out.open("w", encoding="utf-8", newline="\n")
    if lm_chat_out is not None:
        lm_chat_out.parent.mkdir(parents=True, exist_ok=True)
        chat_f = lm_chat_out.open("w", encoding="utf-8", newline="\n")

    try:
        if units_path.is_file():
            with units_path.open("r", encoding="utf-8", errors="ignore") as f:
                for raw_line in f:
                    line = raw_line.strip()
                    if not line:
                        continue
                    if excl_filter and excl_filter.matches_line(line):
                        scan_stats["units_excluded"] += 1
                        continue
                    runs = HAN_RUN_RE.findall(line)
                    if not runs:
                        continue
                    scan_stats["units_lines"] += 1
                    if corpus_f is not None:
                        corpus_f.write(line + "\n")
                    if chat_f is not None:
                        chat_f.write(line + "\n")
                    for run in runs:
                        rlen = len(run)
                        for n, tset in targets_by_len.items():
                            if rlen >= n:
                                cset = curated_by_len[n]
                                for i in range(rlen - n + 1):
                                    sub = run[i : i + n]
                                    if sub in tset:
                                        units_counts[sub] += 1
                                    if sub in cset:
                                        curated_counts[sub] += 1
                        scan_clause_patterns(run, 3)

        if train_xz_path.is_file():
            with lzma.open(train_xz_path, "rt", encoding="utf-8", errors="ignore") as f:
                for idx, raw_line in enumerate(f):
                    if max_xz_lines is not None and idx >= max_xz_lines:
                        break
                    line = raw_line.strip()
                    if not line:
                        continue
                    if excl_filter and excl_filter.matches_line(line):
                        scan_stats["xz_excluded"] += 1
                        continue
                    clauses = [c for c in CLAUSE_SPLIT_RE.split(line) if len(c) >= 2]
                    if not clauses:
                        continue
                    scan_stats["xz_lines"] += 1
                    if corpus_f is not None:
                        corpus_f.write(line + "\n")
                    for clause in clauses:
                        clen = len(clause)
                        is_short_chat = 2 <= clen <= 18
                        if (
                            chat_f is not None
                            and 2 <= clen <= 14
                            and scan_stats["chat_xz_clauses"] < 50_000
                        ):
                            has_struct_chat = (
                                any(p in clause for p in CURATED_CHAT_DEV_PHRASES)
                                or (
                                    ("来" in clause or "去" in clause)
                                    and any(m.group(1) in v1_set for m in VDIR_RE.finditer(clause))
                                )
                                or (
                                    ("已" in clause or "未" in clause or "待" in clause or "预" in clause or "免" in clause)
                                    and any(m.group(2) in v2_set for m in PREF_V2_RE.finditer(clause))
                                )
                                or (
                                    ("不" in clause or "得" in clause)
                                    and any(m.group(1) in v1_set for m in POT_RE.finditer(clause))
                                )
                                or V_YIXIA_RE.search(clause)
                                or TING_LEFT_RE.search(clause)
                                or TING_RIGHT_RE.search(clause)
                            )
                            is_adv_vv = not has_struct_chat and ADV_VV_RE.search(clause)
                            if has_struct_chat or (is_adv_vv and scan_stats["adv_vv_chat_clauses"] < 8_000):
                                chat_f.write(clause + "\n")
                                scan_stats["chat_xz_clauses"] += 1
                                scan_stats["chat_clauses"] += 1
                                if is_adv_vv:
                                    scan_stats["adv_vv_chat_clauses"] += 1
                        scan_clause_patterns(clause, 1)
                        scan_lex_tokens_in_clause(
                            clause,
                            count_bos=True,
                            count_chat=is_short_chat,
                            count_curated=True,
                        )
    finally:
        if corpus_f is not None:
            corpus_f.close()
        if chat_f is not None:
            chat_f.close()

    return {
        "units_counts": units_counts,
        "vhao_counts": vhao_counts,
        "colloquial_counts": colloquial_counts,
        "curated_counts": curated_counts,
        "chat_counts": chat_counts,
        "bos_counts": bos_counts,
        "vdir_counts": vdir_counts,
        "pref_v2_counts": pref_v2_counts,
        "pot_counts": pot_counts,
        "vres4_counts": vres4_counts,
        "im_chat_counts": im_chat_counts,
        "scan_stats": scan_stats,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--raw-tsv", required=True, type=Path)
    parser.add_argument("--supplement-long-tsv", type=Path, default=None)
    parser.add_argument("--out-tsv", required=True, type=Path)
    parser.add_argument("--seg-counts", required=True, type=Path)
    parser.add_argument("--units-train", required=True, type=Path)
    parser.add_argument("--train-xz", required=True, type=Path)
    parser.add_argument("--syntax-json", required=True, type=Path)
    parser.add_argument("--vocab", required=True, type=Path)
    parser.add_argument("--trim-long-below", type=float, default=0.0)
    parser.add_argument("--uncapped", action="store_true")
    parser.add_argument("--exclusion-root", type=Path, default=None)
    parser.add_argument("--lm-vocab-out", type=Path, default=None)
    parser.add_argument("--lm-corpus-out", type=Path, default=None)
    parser.add_argument("--lm-chat-corpus-out", type=Path, default=None)
    args = parser.parse_args()

    for req_p in (args.raw_tsv, args.units_train, args.train_xz, args.syntax_json, args.vocab):
        if not req_p.is_file():
            raise FileNotFoundError(f"required input file not found: {req_p}")

    known_simp = load_known_simp_chars(args.vocab)
    is_dirty = make_dirty_checker(known_simp)
    seg_counts = load_tsv_counts(args.seg_counts)
    excl_filter = BenchmarkExclusionFilter.from_root(args.exclusion_root)
    print(
        f"Exclusion filter loaded: files={excl_filter.files_loaded}, "
        f"spans={len(excl_filter.forbidden_spans)}, exact={len(excl_filter.exact_sentences)}"
    )

    syn = load_syntax_json(args.syntax_json)
    verb_tags = set(syn["roles"]["verbs"])
    verb_tagged_1char = {
        w
        for w, f, t in syn["tokenizer"]
        if len(w) == 1 and t in verb_tags and f >= 300 and w not in AUX_OR_SKIP_HEADS
    }
    tok_freqs = {w: f for w, f, _ in syn["tokenizer"]}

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
            if args.uncapped:
                if syl_cnt > 8 and weight < 5_000.0 and role != "trusted":
                    stats["dropped_long_noise"] += 1
                    continue
            else:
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

    if args.supplement_long_tsv is not None:
        if not args.supplement_long_tsv.is_file():
            raise FileNotFoundError(f"supplement-long-tsv not found: {args.supplement_long_tsv}")
        with args.supplement_long_tsv.open("r", encoding="utf-8") as f:
            for line in f:
                line = line.rstrip("\r\n")
                if not line:
                    continue
                pinyin, term, w_str, role = line.split("\t")
                weight = float(w_str)
                syl_cnt = pinyin.count(" ") + 1
                if not (5 <= syl_cnt <= 8 or (syl_cnt > 8 and (weight >= 5_000.0 or role == "trusted"))):
                    continue
                if is_dirty(term) or (pinyin, term) in existing_pairs:
                    continue
                entries.append([pinyin, term, weight, role])
                lexicon_words.add(term)
                existing_pairs.add((pinyin, term))
                stats["supplement_long"] += 1

    one_char_verbs = {
        ch
        for ch in known_simp
        if ch not in NON_RESULTATIVE_VHAO_HEADS
        and ch in verb_tagged_1char
        and res_counts[ch] >= 2
    }
    pos_action_v1 = {
        ch
        for ch in known_simp
        if ch not in AUX_OR_SKIP_HEADS
        and ch in verb_tagged_1char
        and res_counts[ch] >= 2
    }
    action_v1 = (pos_action_v1 | EXTRA_ACTION_V1) - NON_ACTION_V1
    syn_v2_verbs = {
        w
        for w, f, t in syn["tokenizer"]
        if len(w) == 2 and t in verb_tags and f >= 120 and HAN_ONLY_RE.match(w) and not is_dirty(w)
    }
    workflow_v2 = syn_v2_verbs | WORKFLOW_V2_SEED

    max_exact_w_by_py: dict[str, float] = {}
    one_char_max_w_by_syl: dict[str, float] = {}
    max_non_hao_trusted_by_py: dict[str, float] = {}
    for pinyin, term, weight, role in entries:
        if HAN_ONLY_RE.match(term):
            if weight > max_exact_w_by_py.get(pinyin, 0.0):
                max_exact_w_by_py[pinyin] = weight
            if len(term) == 1 and weight > one_char_max_w_by_syl.get(pinyin, 0.0):
                one_char_max_w_by_syl[pinyin] = weight
            if role == "trusted" and not (len(term) == 2 and term[1] == "好"):
                if weight > max_non_hao_trusted_by_py.get(pinyin, 0.0):
                    max_non_hao_trusted_by_py[pinyin] = weight

    def safe_2syl_weight(py: str, desired: float) -> float:
        m = max_exact_w_by_py.get(py, 0.0)
        if m >= 80_000.0:
            return max(26_000.0, min(0.45 * m, 56_000.0))
        return desired

    def safe_multi_weight(py: str, desired: float) -> float:
        m = max_exact_w_by_py.get(py, 0.0)
        if m >= 80_000.0:
            return max(28_000.0, 0.60 * m)
        return desired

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

    print(
        f"Loaded clean entries={len(entries)} (from {stats['raw_total']}), "
        f"alpha_1={alpha_1:.2f}, alpha_2={alpha_2:.2f}, uncapped={args.uncapped}"
    )
    print("Scanning units-train.txt and full train.sentences.txt.xz...")
    scan_res = scan_clean_corpora(
        args.units_train,
        args.train_xz,
        lexicon_words,
        one_char_verbs,
        tok_freqs,
        excl_filter=excl_filter,
        lm_corpus_out=args.lm_corpus_out,
        lm_chat_out=args.lm_chat_corpus_out,
        max_xz_lines=None if (args.uncapped or args.lm_corpus_out) else 1_500_000,
        action_v1=action_v1,
        workflow_v2=workflow_v2,
    )
    units_counts: Counter[str] = scan_res["units_counts"]
    vhao_counts: Counter[str] = scan_res["vhao_counts"]
    colloquial_counts: Counter[str] = scan_res["colloquial_counts"]
    curated_counts: Counter[str] = scan_res["curated_counts"]
    chat_counts: Counter[str] = scan_res["chat_counts"]
    bos_counts: Counter[str] = scan_res["bos_counts"]
    vdir_counts: Counter[str] = scan_res["vdir_counts"]
    pref_v2_counts: Counter[str] = scan_res["pref_v2_counts"]
    pot_counts: Counter[str] = scan_res["pot_counts"]
    vres4_counts: Counter[str] = scan_res["vres4_counts"]
    im_chat_counts: Counter[str] = scan_res["im_chat_counts"]
    scan_stats: Counter[str] = scan_res["scan_stats"]

    calibrated_1char = 0
    calibrated_multi = 0
    vhao_boosted = 0
    colloquial_boosted = 0
    family_boosted = 0

    for row in entries:
        pinyin, term, weight, role = row
        if not (2 <= len(term) <= 4 and HAN_ONLY_RE.match(term)):
            continue
        if pinyin.count(" ") + 1 != len(term):
            continue
        if (
            term in ("不进去", "不上去", "不上来", "不回来")
            and pinyin in ("bu jin qu", "bu shang qu", "bu shang lai", "bu hui lai")
            and weight > 4_500.0
        ):
            row[2] = 4_500.0
            row[3] = "trusted"
            calibrated_multi += 1
            continue
        sc = seg_counts.get(term, 0)
        uc = units_counts.get(term, 0)
        vc = vhao_counts.get(term, 0) if (len(term) == 2 and term[1] == "好") else 0
        cc = chat_counts.get(term, 0) + colloquial_counts.get(term, 0)
        qc = curated_counts.get(term, 0)

        target_floor = 0.0
        if weight <= 500.0:
            if uc >= 2:
                target_floor = max(target_floor, min(60_000.0, 15_000.0 + 1_200.0 * uc))
            if sc >= 5:
                target_floor = max(target_floor, min(80_000.0, alpha_2 * sc))
        vhao_down_capped = False
        if len(term) == 2 and term[1] == "好" and term[0] in one_char_verbs and term[0] not in NON_RESULTATIVE_VHAO_HEADS and vc >= 2:
            s0 = pinyin.split(" ")[0]
            w_1p1 = compute_vhao_parity_threshold(
                one_char_max_w_by_syl.get(s0, 0.0),
                one_char_max_w_by_syl.get("hao", 0.0),
            )
            m_other = max_non_hao_trusted_by_py.get(pinyin, 0.0)
            is_lex = tok_freqs.get(term, 0) >= 800
            vhao_floor = calibrate_vhao_weight(
                weight,
                vc,
                w_1p1,
                m_other,
                is_lex,
                strong_dev_cooccur=(vc >= 25 and uc >= 5 and term[0] not in DIRECTIONAL_HEADS),
            )
            if vhao_floor > weight:
                target_floor = max(target_floor, vhao_floor)
                vhao_boosted += 1
            elif vhao_floor < weight and not is_lex:
                row[2] = vhao_floor
                calibrated_multi += 1
                weight = vhao_floor
                vhao_down_capped = True

        # Existing entries in the 6 morphological families with <= 2,500 placeholder weights
        if weight <= 2_500.0:
            if len(term) == 3 and term[0] in action_v1 and term[1:] in DIRS_2:
                vd = vdir_counts.get(term, 0)
                if vd >= 3 or term in CURATED_CHAT_DEV_PHRASES:
                    des = min(62_000.0, 26_000.0 + 350.0 * vd)
                    m_py = max_exact_w_by_py.get(pinyin, 0.0)
                    if m_py >= 60_000.0 and term[0] not in set("补合"):
                        des = min(des, 0.55 * m_py)
                    target_floor = max(target_floor, des)
            if len(term) == 3 and term[0] in PREF_STATUS and term[1:] in workflow_v2:
                pv = pref_v2_counts.get(term, 0)
                if pv >= 1 or tok_freqs.get(term[1:], 0) >= 300:
                    target_floor = max(target_floor, min(78_000.0, 28_000.0 + 500.0 * pv))
            if pot_counts.get(term, 0) >= 3 and term[0] in action_v1:
                target_floor = max(target_floor, min(68_000.0, 26_000.0 + 300.0 * pot_counts[term]))
            if len(term) == 2 and term in CURATED_CHAT_DEV_PHRASES and not vhao_down_capped:
                target_floor = max(target_floor, safe_2syl_weight(pinyin, 45_000.0))

        is_colloq_pattern = (
            term in colloquial_counts and colloquial_counts[term] >= 3
        ) or (term in CURATED_CHAT_DEV_PHRASES)
        if is_colloq_pattern and not vhao_down_capped:
            if HIGH_CONFIDENCE_COLLOQUIAL_PATTERNS.match(term) or term in CURATED_CHAT_DEV_PHRASES:
                base_colloq = min(95_000.0, 32_000.0 + 400.0 * max(cc, qc) + 1_500.0 * uc)
                if term in ("再试试", "先看看", "试一下"):
                    base_colloq = max(base_colloq, 42_000.0)
                if len(term) == 2:
                    colloq_floor = safe_2syl_weight(pinyin, min(base_colloq, 65_000.0))
                else:
                    colloq_floor = safe_multi_weight(pinyin, min(base_colloq, 82_000.0))
                if term == "预判断":
                    colloq_floor = max(colloq_floor, 28_000.0)
                target_floor = max(target_floor, colloq_floor)
                if target_floor > weight:
                    colloquial_boosted += 1

        if term in HIGH_PRIORITY_VDIR_PHRASES:
            target_floor = max(target_floor, 220_000.0)

        if target_floor > weight:
            if weight <= 2_500.0 and target_floor > 2_500.0:
                family_boosted += 1
            row[2] = target_floor
            row[3] = "trusted"
            calibrated_multi += 1

    # Inject clean corpus-attested missing V+好 and 6-family chat/dev phrases (strictly docs/93 filtered)
    added_vhao = 0
    w_hao_1 = one_char_max_w_by_syl.get("hao", 0.0)
    for term, vc in vhao_counts.items():
        if (
            vc >= 2
            and term[0] in one_char_verbs
            and term[0] not in NON_RESULTATIVE_VHAO_HEADS
            and not is_dirty(term)
            and not excl_filter.matches_new_term(term)
        ):
            py = phrase_pinyin(term, one_char_best_py)
            if py and (py, term) not in existing_pairs:
                s0 = py.split(" ")[0]
                w_1p1 = compute_vhao_parity_threshold(one_char_max_w_by_syl.get(s0, 0.0), w_hao_1)
                m_other = max_non_hao_trusted_by_py.get(py, 0.0)
                w = calibrate_vhao_weight(
                    14_000.0,
                    vc,
                    w_1p1,
                    m_other,
                    is_lexicalized=(tok_freqs.get(term, 0) >= 800),
                    strong_dev_cooccur=(vc >= 25 and units_counts.get(term, 0) >= 5 and term[0] not in DIRECTIONAL_HEADS),
                )
                if w > 0.0:
                    entries.append([py, term, w, "trusted"])
                    existing_pairs.add((py, term))
                    added_vhao += 1

    added_colloquial = 0
    inject_map: dict[str, float] = {}

    def record_inject(term: str, desired_w: float) -> None:
        if term not in inject_map or desired_w > inject_map[term]:
            inject_map[term] = desired_w

    for term, cnt in colloquial_counts.items():
        if cnt >= 5 and (HIGH_CONFIDENCE_COLLOQUIAL_PATTERNS.match(term) or (len(term) == 2 and term[1] in "完通")):
            record_inject(term, min(95_000.0, 28_000.0 + 400.0 * cnt + 1_500.0 * units_counts.get(term, 0)))
    for term, cnt in vdir_counts.items():
        if cnt >= 5:
            record_inject(term, min(62_000.0, 26_000.0 + 350.0 * cnt + 1_200.0 * units_counts.get(term, 0)))
    for term, cnt in pref_v2_counts.items():
        if cnt >= 3:
            record_inject(term, min(78_000.0, 28_000.0 + 500.0 * cnt + 1_200.0 * units_counts.get(term, 0)))
    for term, cnt in pot_counts.items():
        if cnt >= 5:
            record_inject(term, min(68_000.0, 26_000.0 + 300.0 * cnt + 1_200.0 * units_counts.get(term, 0)))
    for term, cnt in vres4_counts.items():
        if cnt >= 8:
            record_inject(term, min(55_000.0, 26_000.0 + 250.0 * cnt + 1_200.0 * units_counts.get(term, 0)))
    for term, cnt in im_chat_counts.items():
        if cnt >= 5:
            record_inject(term, min(68_000.0, 28_000.0 + 350.0 * cnt))
    for term in sorted(CURATED_CHAT_DEV_PHRASES):
        qc = curated_counts.get(term, 0)
        uc = units_counts.get(term, 0)
        cc = colloquial_counts.get(term, 0)
        w = min(82_000.0, 34_000.0 + 350.0 * max(qc, cc) + 1_200.0 * uc)
        if term == "预判断":
            w = 28_000.0
        elif term in HIGH_PRIORITY_VDIR_PHRASES:
            w = 220_000.0
        record_inject(term, w)

    for term, raw_w in sorted(inject_map.items()):
        if not HAN_ONLY_RE.match(term) or is_dirty(term) or excl_filter.matches_new_term(term):
            continue
        py = phrase_pinyin(term, one_char_best_py)
        if not py or py.count(" ") + 1 != len(term):
            continue
        w = safe_2syl_weight(py, min(raw_w, 65_000.0)) if len(term) == 2 else safe_multi_weight(py, min(raw_w, 82_000.0))
        if term in HIGH_PRIORITY_VDIR_PHRASES:
            w = max(w, 220_000.0)
        if (py, term) not in existing_pairs:
            entries.append([py, term, w, "trusted"])
            existing_pairs.add((py, term))
            added_colloquial += 1

    args.out_tsv.parent.mkdir(parents=True, exist_ok=True)
    with args.out_tsv.open("w", encoding="utf-8", newline="\n") as f:
        for pinyin, term, weight, role in entries:
            f.write(f"{pinyin}\t{term}\t{weight:.4f}\t{role}\n")

    lm_vocab_written = 0
    if args.lm_vocab_out is not None:
        max_w_by_term: dict[str, float] = {}
        one_chars: dict[str, float] = {ch: 1.0 for ch in known_simp if HAN_ONLY_RE.match(ch)}
        for _, term, weight, role in entries:
            if not HAN_ONLY_RE.match(term):
                continue
            tlen = len(term)
            if tlen == 1:
                if weight > one_chars.get(term, 0.0):
                    one_chars[term] = weight
                continue
            if role != "trusted":
                continue
            if 2 <= tlen <= 3:
                if (
                    weight >= 15_000.0
                    or seg_counts.get(term, 0) >= 25
                    or units_counts.get(term, 0) >= 3
                    or term in CURATED_CHAT_DEV_PHRASES
                ):
                    if weight > max_w_by_term.get(term, 0.0):
                        max_w_by_term[term] = weight
            elif tlen == 4:
                if (
                    weight >= 25_000.0
                    or seg_counts.get(term, 0) >= 40
                    or units_counts.get(term, 0) >= 5
                    or term in CURATED_CHAT_DEV_PHRASES
                ):
                    if weight > max_w_by_term.get(term, 0.0):
                        max_w_by_term[term] = weight
            elif 5 <= tlen <= 6 and weight >= 60_000.0:
                if weight > max_w_by_term.get(term, 0.0):
                    max_w_by_term[term] = weight

        one_char_items = sorted(one_chars.items(), key=lambda kv: (-kv[1], kv[0]))
        multi_items = sorted(max_w_by_term.items(), key=lambda kv: (-kv[1], kv[0]))
        max_multi = max(0, 155_000 - len(one_char_items))
        vocab_items: list[tuple[str, float]] = one_char_items + multi_items[:max_multi]
        vocab_items.sort(key=lambda kv: (-kv[1], kv[0]))
        args.lm_vocab_out.parent.mkdir(parents=True, exist_ok=True)
        with args.lm_vocab_out.open("w", encoding="utf-8", newline="\n") as vf:
            for w, _ in vocab_items:
                vf.write(w + "\n")
        lm_vocab_written = len(vocab_items)

    print(
        json.dumps(
            {
                "raw_total": stats["raw_total"],
                "supplement_long": stats["supplement_long"],
                "dropped_dirty": stats["dropped_dirty"],
                "dropped_long_noise": stats["dropped_long_noise"],
                "output_entries": len(entries),
                "calibrated_1char": calibrated_1char,
                "calibrated_multi": calibrated_multi,
                "vhao_boosted": vhao_boosted,
                "added_vhao": added_vhao,
                "colloquial_boosted": colloquial_boosted,
                "added_colloquial": added_colloquial,
                "lm_vocab_written": lm_vocab_written,
                "scan_stats": dict(scan_stats),
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
