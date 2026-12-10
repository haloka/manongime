"""Read-only audit of retained weights in one source-manifest-matched lexicon.

Counts source collisions, not user-visible ranking errors. External weights are
evidence for calibration; taking their raw maximum is not a proposed merge rule.
"""

import argparse
import hashlib
import json
from pathlib import Path


def rows(path):
    with path.open(encoding="utf-8-sig") as source:
        for line in source:
            if not line.strip() or line.startswith("#"):
                continue
            fields = line.rstrip("\r\n").split("\t")
            if fields == ["term", "pinyin", "weight"]:
                continue
            if len(fields) == 3:
                yield (fields[0], " ".join(fields[1].split())), float(fields[2])


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--layers", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    manifest = json.loads((args.layers / "layers-manifest.json").read_text(encoding="utf-8-sig"))
    trusted = {}
    external = {}
    hashes = {}
    for layer in manifest["layers"]:
        path = args.layers / layer["path"]
        with path.open("rb") as source:
            digest = hashlib.file_digest(source, "sha256").hexdigest()
        if digest.lower() != layer["sha256"].lower():
            raise ValueError(f"Layer hash mismatch: {path.name}")
        hashes[path.name] = digest
        target = trusted if layer["runtime_role"] == "trusted" else external
        for key, weight in rows(path):
            target[key] = max(target.get(key, 0.0), weight)
    overlaps = set(trusted).intersection(external)
    low = [key for key in overlaps if trusted[key] <= 1.0 and external[key] > 1.0]
    reported = []
    for key in [("你帮我", "ni bang wo"), ("你绑我", "ni bang wo"), ("来分享", "lai fen xiang")]:
        reported.append({"term": key[0], "pinyin": key[1],
                         "trusted_weight": trusted.get(key), "external_weight": external.get(key),
                         "compiled_retained_weight_by_current_rule": trusted.get(key, external.get(key))})
    result = {
        "schema": "cnime-lexicon-weight-collision-audit-v1",
        "layers": str(args.layers.resolve()), "layer_hashes": hashes,
        "unique_trusted_keys": len(trusted), "unique_external_keys": len(external),
        "overlapping_keys": len(overlaps),
        "trusted_at_most_one_external_above_one": len(low),
        "trusted_at_most_one_external_at_least_100": sum(external[key] >= 100 for key in low),
        "reported_terms": reported,
        "interpretation": "Source collisions only; not measured ranking-error counts. Raw frequencies from different sources are not directly comparable."
    }
    if args.out.exists():
        raise FileExistsError(args.out)
    args.out.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(result, ensure_ascii=False))


if __name__ == "__main__":
    main()
