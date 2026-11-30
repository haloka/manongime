"""Shared vocabulary loading for the adopted causal candidate pipeline."""

from __future__ import annotations

from pathlib import Path

import numpy as np


def parse_vocabulary(path: Path) -> tuple[list[str], np.ndarray]:
    tokens = []
    counts = []
    with path.open(encoding="utf-8") as source:
        for line_number, raw in enumerate(source):
            if line_number == 0 and raw.startswith("id\ttoken\t"):
                continue
            fields = raw.rstrip("\n").split("\t")
            if len(fields) != 3 or int(fields[0]) != len(tokens):
                raise ValueError(
                    f"{path}:{line_number + 1}: invalid vocabulary row"
                )
            tokens.append(fields[1])
            counts.append(max(0, int(fields[2])))
    if len(tokens) < 4:
        raise ValueError("vocabulary is unexpectedly small")
    frequencies = np.asarray(counts, dtype=np.float64)
    frequencies[:3] = 0.0
    frequencies = np.power(frequencies, 0.75)
    total = frequencies.sum()
    if not np.isfinite(total) or total <= 0.0:
        raise ValueError("vocabulary contains no sampleable token frequency")
    frequencies /= total
    return tokens, frequencies
