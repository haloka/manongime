"""Builds the keyboard's emoji, symbol-name and tone-pinyin assets from public files.

Inputs (download into their own folder; this script only reads them):
  emoji-test.txt  https://unicode.org/Public/emoji/15.1/emoji-test.txt  (Unicode terms of use)
  pinyin.txt      https://github.com/mozillazg/pinyin-data (MIT)
  zh.xml          https://github.com/unicode-org/cldr  release-45 common/annotations/zh.xml
                  (Unicode License v3, saved next to it as cldr-LICENSE.txt)

Outputs (under app/src/main/assets):
  emoji/emoji.txt       "@group" lines, then one emoji per line; skin-tone variants after a tab
  emoji/keywords.txt    "关键词<TAB>😀 😃" from CLDR keywords of two or more characters
  emoji/names.txt       "→<TAB>向右的箭头": CLDR's Chinese name of each emoji and symbol
  pinyin/readings.txt   "字<TAB>zhōng,zhòng" for CJK Unified + Extension A
  licenses/pinyin-data-LICENSE.txt, licenses/cldr-LICENSE.txt

Usage: python -I gen_symbol_assets.py <download-dir> <assets-dir>
"""

import html
import os
import re
import shutil
import sys

GROUPS = {
    "Smileys & Emotion": "笑脸与表情",
    "People & Body": "人物与手势",
    "Animals & Nature": "动物与自然",
    "Food & Drink": "食物与饮料",
    "Activities": "活动",
    "Travel & Places": "旅行与地点",
    "Objects": "物品",
    "Symbols": "符号",
    "Flags": "旗帜",
}
TONES = [0x1F3FB, 0x1F3FC, 0x1F3FD, 0x1F3FE, 0x1F3FF]


def strip_fe0f(seq):
    return "".join(ch for ch in seq if ord(ch) != 0xFE0F)


def build_emoji(src, dst):
    groups = []  # (name, [base emoji in order])
    variants = {}  # base key (no FE0F) -> {tone: variant}
    current = None
    with open(src, encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\n")
            if line.startswith("# group:"):
                name = line.split(":", 1)[1].strip()
                current = GROUPS.get(name)
                if current is not None:
                    groups.append((current, []))
                continue
            if current is None or not line or line.startswith("#"):
                continue
            codes, rest = line.split(";", 1)
            if "fully-qualified" not in rest:
                continue
            seq = "".join(chr(int(c, 16)) for c in codes.split())
            tones = [ord(ch) for ch in seq if ord(ch) in TONES]
            if not tones:
                groups[-1][1].append(seq)
            elif len(tones) == 1:
                base = strip_fe0f("".join(ch for ch in seq if ord(ch) not in TONES))
                variants.setdefault(base, {})[tones[0]] = seq
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    count = 0
    with open(dst, "w", encoding="utf-8", newline="\n") as out:
        for name, items in groups:
            out.write("@" + name + "\n")
            for seq in items:
                tone_map = variants.get(strip_fe0f(seq), {})
                if len(tone_map) == 5:
                    out.write(seq + "\t" + " ".join(tone_map[t] for t in TONES) + "\n")
                else:
                    out.write(seq + "\n")
                count += 1
    return count


def build_readings(src, dst):
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    count = 0
    with open(src, encoding="utf-8") as f, open(dst, "w", encoding="utf-8", newline="\n") as out:
        for line in f:
            if not line.startswith("U+"):
                continue
            head, rest = line.split(":", 1)
            cp = int(head[2:], 16)
            if not (0x4E00 <= cp <= 0x9FFF or 0x3400 <= cp <= 0x4DBF):
                continue
            readings = rest.split("#", 1)[0].strip()
            if readings:
                out.write(chr(cp) + "\t" + readings + "\n")
                count += 1
    return count


ANNOTATION = re.compile(r'<annotation cp="([^"]+)"( type="tts")?>([^<]*)</annotation>')
# A keyword shared by more emoji than this (脸, 手, 旗帜 ...) says too little to offer any of them.
MAX_PER_KEYWORD = 24


def fully_qualified(emoji_test):
    """CLDR writes ☺ without the emoji presentation selector; emoji-test.txt has the form to type (☺️)."""
    forms = {}
    with open(emoji_test, encoding="utf-8") as f:
        for line in f:
            if line.startswith("#") or ";" not in line or "fully-qualified" not in line:
                continue
            seq = "".join(chr(int(c, 16)) for c in line.split(";", 1)[0].split())
            forms.setdefault(strip_fe0f(seq), seq)
    return forms


def build_cldr(src, emoji_test, keywords_dst, names_dst):
    with open(src, encoding="utf-8") as f:
        text = f.read()
    forms = fully_qualified(emoji_test)
    names = {}
    keywords = {}  # keyword -> [cp in file order]
    for cp, tts, body in ANNOTATION.findall(text):
        cp = html.unescape(cp)
        cp = forms.get(strip_fe0f(cp), cp)
        body = html.unescape(body).strip()
        if tts:
            names[cp] = body
            continue
        for word in (w.strip() for w in body.split("|")):
            if len(word) >= 2 and not word.isascii():
                bucket = keywords.setdefault(word, [])
                if cp not in bucket:
                    bucket.append(cp)
    with open(names_dst, "w", encoding="utf-8", newline="\n") as out:
        for cp, name in names.items():
            out.write(cp + "\t" + name + "\n")
    kept = 0
    with open(keywords_dst, "w", encoding="utf-8", newline="\n") as out:
        for word, cps in keywords.items():
            if len(cps) <= MAX_PER_KEYWORD:
                out.write(word + "\t" + " ".join(cps) + "\n")
                kept += 1
    return len(names), kept


def main():
    download, assets = sys.argv[1], sys.argv[2]
    emoji = build_emoji(os.path.join(download, "emoji-test.txt"), os.path.join(assets, "emoji", "emoji.txt"))
    chars = build_readings(os.path.join(download, "pinyin.txt"), os.path.join(assets, "pinyin", "readings.txt"))
    names, keywords = build_cldr(
        os.path.join(download, "zh.xml"),
        os.path.join(download, "emoji-test.txt"),
        os.path.join(assets, "emoji", "keywords.txt"),
        os.path.join(assets, "emoji", "names.txt"),
    )
    os.makedirs(os.path.join(assets, "licenses"), exist_ok=True)
    for name in ("pinyin-data-LICENSE.txt", "cldr-LICENSE.txt"):
        shutil.copyfile(os.path.join(download, name), os.path.join(assets, "licenses", name))
    print(f"emoji: {emoji}, readings: {chars}, names: {names}, keywords: {keywords}")


if __name__ == "__main__":
    main()
