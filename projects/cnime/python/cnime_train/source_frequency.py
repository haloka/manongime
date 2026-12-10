"""Conservative reconciliation of a trusted floor and a recall-only winner.

The output is an opt-in, auditable weight overlay for existing trusted readings.
It never creates terms or changes source trust. Original tables are immutable.
"""
from __future__ import annotations

import math
from collections import defaultdict


def reconcile_source_floors(trusted, external):
    groups = defaultdict(list)
    for key in trusted.keys() | external.keys():
        groups[key[1]].append(key)
    changes = []
    for pinyin, keys in sorted(groups.items()):
        if len(pinyin.split()) < 2:
            continue
        retained = {key: trusted.get(key, external.get(key, 0.0)) for key in keys}
        baseline = max(keys, key=lambda key: (retained[key], key[0]))
        # An established trusted winner needs no source-floor rescue.
        if baseline in trusted:
            continue
        supported = [key for key in keys if key in external]
        best = max(supported, key=lambda key: (external[key], key[0]))
        if best not in trusted or not 0 < trusted[best] <= 1:
            continue
        # Compare ranks only within the same external source scale. An external
        # tie or disagreement cannot be used to overturn the retained order.
        competitors = [external[key] for key in supported if key != best]
        if not competitors or external[best] <= max(competitors):
            continue
        old_winner_weight = retained[baseline]
        if external[best] <= old_winner_weight:
            continue
        # Move only halfway across the supported log-frequency interval. This
        # is smaller than copying the external maximum, and preserves both raw
        # measurements in the receipt for subsequent held-out evaluation.
        reconciled = math.sqrt(old_winner_weight * external[best])
        changes.append({
            "term": best[0], "pinyin": pinyin,
            "trusted_weight": trusted[best], "external_weight": external[best],
            "previous_winner": baseline[0], "previous_winner_weight": old_winner_weight,
            "reconciled_weight": reconciled,
        })
    return changes
