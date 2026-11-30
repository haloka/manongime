"""Sentence-level continuation evidence; no evaluation phrases or spellings are rules."""
import re

HAN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")


def observed_continuations(tokens, word_tags):
    """One Bernoulli observation per head/tag per sentence, including sentence ends."""
    found = {}
    for index, word in enumerate(tokens):
        if not 2 <= len(word) <= 8 or not HAN.fullmatch(word) or word not in word_tags:
            continue
        tags, particles = found.setdefault(word, (set(), set()))
        if index + 1 == len(tokens):
            continue
        following = tokens[index + 1]
        if not HAN.fullmatch(following):
            continue
        tag = word_tags.get(following)
        if tag is not None:
            tags.add(tag)
        if following == "的":
            particles.add(following)
    return found
