"""Subset the two page faces to the characters the page shows.

LXGW WenKai Medium sets the vertical headline and the signature; Noto Serif SC Medium
sets everything else. Both subsets hold every character in the page body plus printable
ASCII and common Chinese punctuation. Rerun after changing any text on the page:

    python scripts/subset-font.py <path-to>/LXGWWenKai-Medium.ttf <path-to>/NotoSerifSC-Medium.otf

Needs fonttools and brotli (pip install fonttools brotli). Both fonts are licensed under
SIL OFL 1.1; their license texts ship next to the subsets in site/assets/fonts/.
"""
from __future__ import annotations

import html
import re
import sys
from pathlib import Path

from fontTools import subset

PROJECT = Path(__file__).resolve().parents[1]
FONTS = PROJECT / "site" / "assets" / "fonts"
OUTPUTS = ("wenkai-display.woff2", "noto-serif.woff2")
EXTRA = "".join(chr(code) for code in range(0x20, 0x7F)) + "，。、：；？！“”‘’（）《》—…·"


def page_text() -> str:
    page = (PROJECT / "site" / "index.html").read_text(encoding="utf-8")
    body = page.split("<body>", 1)[1]
    return html.unescape(re.sub(r"<[^>]+>", "", body))


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    text = "".join(sorted(set(page_text() + EXTRA) - set("\r\n\t")))
    for source, name in zip(sys.argv[1:], OUTPUTS):
        options = subset.Options()
        options.flavor = "woff2"
        options.layout_features = ["*"]
        options.name_IDs = ["*"]
        options.notdef_outline = True
        font = subset.load_font(source, options)
        subsetter = subset.Subsetter(options)
        subsetter.populate(text=text)
        subsetter.subset(font)
        out = FONTS / name
        out.parent.mkdir(parents=True, exist_ok=True)
        subset.save_font(font, str(out), options)
        print(f"{len(text)} characters, {out.stat().st_size} bytes -> {out.relative_to(PROJECT)}")


if __name__ == "__main__":
    main()
