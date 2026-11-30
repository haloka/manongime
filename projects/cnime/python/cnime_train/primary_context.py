"""Bounded preceding-context features shared by the corpus builder's two passes."""
import re

HAN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")
ASCII = re.compile(r"[A-Za-z][A-Za-z0-9_]{1,15}")
BOUNDARIES = set("。！？；!?;\n\r")


def features(tokens, word_tags, content_tags, skip_tags=()):
    found, nearest, size = set(), False, 0
    for token in reversed(tokens[-12:]):
        if any(c in BOUNDARIES for c in token):
            break
        size += len(token)
        if size > 64:
            break
        ascii_word = bool(ASCII.fullmatch(token))
        content = bool(HAN.fullmatch(token)) and word_tags.get(token) in content_tags
        if ascii_word or (content and 2 <= len(token) <= 8):
            found.add("w:" + token.lower())
        if not nearest:
            if ascii_word or (content and 1 <= len(token) <= 8):
                found.add("n:" + token.lower())
                nearest = True
            elif word_tags.get(token) not in skip_tags:
                nearest = True
    return found


def interval(k, n):
    import math
    z = 1.96
    p = k / n
    d = 1 + z * z / n
    c = (p + z * z / (2 * n)) / d
    r = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n)) / d
    return max(0., c - r), min(1., c + r)
