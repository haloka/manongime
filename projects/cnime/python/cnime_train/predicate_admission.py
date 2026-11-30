"""Sentence-level evidence for two-character predicate heads before noun objects."""
import re

HAN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")


def observed_heads(tokens, word_tags, verbs, endings, nouns):
    """Count each head once per sentence, with intact corpus token boundaries."""
    found = {}
    for start, token in enumerate(tokens):
        head, end = token, start + 1
        if len(head) == 1 and end < len(tokens) and len(tokens[end]) == 1:
            head += tokens[end]
            end += 1
        if (len(head) != 2 or not HAN.fullmatch(head)
                or word_tags.get(head[0]) not in verbs
                or word_tags.get(head[1]) not in endings):
            continue
        noun = end < len(tokens) and word_tags.get(tokens[end]) in nouns
        found[head] = found.get(head, False) or noun
    return found
