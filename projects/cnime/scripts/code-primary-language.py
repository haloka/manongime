"""Rewrite a version-4 CNIMECL2 model as version 5: per-table bucket bits and 8-bit values (docs/128).

--radix ORDER:KIND=BITS gives a table more bucket bits, so each entry stores fewer low key bytes for
a larger bucket index (keys and values unchanged). --code ORDER:KIND stores that table's values as
8-bit codes into its own 256-level codebook (``minimax_codebook``: the smallest maximum error over
the table's 16-bit values). KIND is events or contexts. Characters, unigrams and the association,
pronoun and ranker sections are copied unchanged, and the result is read back entry by entry before
it is written (``code_tables``). Code the tables last: the attach scripts take versions 1 to 3.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import struct
import sys

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.primary_language import (
    QUANT_SCALE, VERSION_WITH_RANKER, _Table, code_tables, minimax_codebook, nearest_levels,
)

KINDS = ("events", "contexts")


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def table_name(text: str) -> tuple[int, str]:
    order, kind = text.split(":")
    if kind not in KINDS:
        raise ValueError(f"unknown table kind: {text}")
    return int(order), kind


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--model", type=Path, required=True, help="version-4 primary-language.bin")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--radix", action="append", default=[], metavar="ORDER:KIND=BITS")
    parser.add_argument("--code", action="append", default=[], metavar="ORDER:KIND")
    args = parser.parse_args()
    data = args.model.read_bytes()
    version, bits, vocabulary, order, radix_bits, _ = struct.unpack_from("<IIIIII", data, 8)
    if version != VERSION_WITH_RANKER:
        raise ValueError("a version-4 model is required")
    tables, offset = {}, 32 + vocabulary * 8
    for level in range(2, order + 1):
        for kind in KINDS:
            key_bits = (level if kind == "events" else level - 1) * bits
            table = _Table(data, offset, radix_bits)
            tables[(level, kind)] = (key_bits, table)
            offset = table.end
    layout = {}
    for spec in args.radix:
        name, value = spec.split("=")
        layout[table_name(name)] = [int(value), None]
    report_tables = {}
    for spec in args.code:
        name = table_name(spec)
        key_bits, table = tables[name]
        layout.setdefault(name, [min(radix_bits, key_bits), None])
        levels = minimax_codebook(table.codes)
        layout[name][1] = levels
        error = np.abs(levels.astype(np.int64)[nearest_levels(levels, table.codes)] - table.codes) / QUANT_SCALE
        report_tables[spec] = {"entries": len(table.codes), "distinct_values": int(len(np.unique(table.codes))),
                               "max_error_nats": round(float(error.max(initial=0.0)), 5),
                               "rms_error_nats": round(float(np.sqrt(np.mean(error ** 2))) if len(error) else 0.0, 5)}
    coded = code_tables(data, {name: (radix, levels) for name, (radix, levels) in layout.items()})
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("xb") as output:
        output.write(coded)
    report = {"schema": "cnime-primary-language-coding-v1", "model": str(args.model.resolve()),
              "model_bytes": len(data), "model_sha256": digest(args.model),
              "layout": {f"{level}:{kind}": {"radix_bits": radix, "value_bits": 16 if levels is None else 8}
                         for (level, kind), (radix, levels) in sorted(layout.items())},
              "coded": report_tables, "out": str(args.out.resolve()), "out_bytes": args.out.stat().st_size,
              "out_sha256": digest(args.out)}
    args.out.with_suffix(".json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False))


if __name__ == "__main__":
    main()
