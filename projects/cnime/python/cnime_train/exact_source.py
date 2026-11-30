"""Source-scale certificates for exact words; never alter decoder frequencies."""
from collections import defaultdict
import math
import re

HAN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")
MAX_LOG_GAP = 1.25


def source_certificates(trusted, external):
    groups = defaultdict(list)
    for key in trusted.keys() | external.keys():
        term, pinyin = key
        if 2 <= len(term) <= 8 and HAN.fullmatch(term) and len(pinyin.split()) == len(term):
            groups[pinyin].append(key)
    result = []
    for pinyin, keys in sorted(groups.items()):
        retained = {key: trusted.get(key, external.get(key, 0.0)) for key in keys}
        previous = max(keys, key=lambda k: (retained[k], k[0]))
        anchors = [k for k in keys if k in trusted]
        imports = [k for k in keys if k in external]
        if previous in trusted or not anchors or not imports:
            continue
        preferred = max(imports, key=lambda k: (external[k], k[0]))
        if preferred not in trusted or trusted[preferred] <= 1:
            continue
        # Both sources must agree on their best overlapping trusted anchor. Do not let
        # an import reorder two established trusted words or resolve source ties.
        if any(trusted[k] >= trusted[preferred] for k in anchors if k != preferred):
            continue
        if any(external[k] >= external[preferred] for k in imports if k != preferred):
            continue
        gap = math.log(retained[previous] / trusted[preferred])
        if not 0 < gap <= MAX_LOG_GAP:
            continue
        # Map the external-only winner onto the overlapping word's trusted scale.
        # The original values are retained and checked at runtime; the lexicon is unchanged.
        calibrated = external[previous] * trusted[preferred] / external[preferred]
        result.append({"pinyin": pinyin, "preferred": preferred[0], "previous": previous[0],
                       "trusted_weight": trusted[preferred],
                       "preferred_external_weight": external[preferred],
                       "previous_external_weight": external[previous],
                       "calibrated_previous_weight": calibrated})
    return result


def observed_spans(tokens, vocabulary):
    """Count a word once per sentence, including intact adjacent token combinations."""
    found = set()
    for start, first in enumerate(tokens):
        if len(first) > 8 or not HAN.fullmatch(first):
            continue
        text = ""
        for token in tokens[start:start + 8]:
            if not HAN.fullmatch(token) or len(text) + len(token) > 8:
                break
            text += token
            if text in vocabulary:
                found.add(text)
    return found
