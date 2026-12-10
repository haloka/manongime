"""Export the frozen character/POS mixture to a bounded numeric Rust runtime package."""
import argparse
import hashlib
import json
import math
from pathlib import Path
import struct
import numpy as np


def sha(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def ngram(output, root, vocabulary_size, maximum_order):
    output.write(struct.pack("<II", vocabulary_size, maximum_order))
    output.write(np.load(root / "unigram.npy").astype("<f4").tobytes())
    for order in range(2, maximum_order + 1):
        arrays = [np.load(root / f"order-{order}-{field}.npy", mmap_mode="r") for field in ("keys", "observed", "contexts", "backoff")]
        output.write(struct.pack("<QQ", len(arrays[0]), len(arrays[2])))
        for values, dtype in zip(arrays, ("<u8", "<f4", "<u8", "<f4")):
            output.write(values.astype(dtype).tobytes())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--character", type=Path, required=True)
    parser.add_argument("--classes", type=Path, required=True)
    parser.add_argument("--selection", type=Path, required=True)
    parser.add_argument("--recipe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    selection = json.loads(args.selection.read_text(encoding="utf-8"))
    recipe = json.loads(args.recipe.read_text(encoding="utf-8"))
    if selection["recipe_sha256"] != sha(args.recipe):
        raise ValueError("export recipe differs from validation selection")
    if recipe.get("protect_direct_baseline", False):
        raise ValueError("runtime package v1 cannot silently discard a direct-baseline protection policy")
    if (not selection["validation_passed"] or selection["model_training_report_sha256"] != sha(args.character / "training-report.json")
            or selection["class_training_report_sha256"] != sha(args.classes / "training-report.json")):
        raise ValueError("export requires qualified frozen validation with matching model identities")
    config = selection["selected"]
    if config.get("lexical_weight", 0.0) != 0.0:
        raise ValueError("runtime package v1 cannot discard word-conditioned syntax evidence")
    if config.get("reverse_weight", 0.0) != 0.0:
        raise ValueError("runtime package v1 cannot silently discard a reverse-language component")
    if config["normalization"] != "sum":
        raise ValueError("runtime v1 supports additive character scores only")
    args.out.mkdir(parents=True, exist_ok=False)
    path = args.out / "language-model.bin"
    vocabulary = json.loads((args.character / "vocab.json").read_text(encoding="utf-8"))
    tags = json.loads((args.classes / "tags.json").read_text(encoding="utf-8"))
    class_report = json.loads((args.classes / "training-report.json").read_text(encoding="utf-8"))
    tokenizer = (args.classes / "tokenizer.tsv").read_text(encoding="utf-8").splitlines()
    log_total = math.log(class_report["tokenizer_total_frequency"])
    with path.open("xb") as output:
        output.write(b"CNIMELM1")
        output.write(struct.pack("<II3dII", 1, recipe["minimum_candidate_characters"], config["weight"], config["class_weight"], config["margin"],
                                 ("sum", "mean", "association").index(config["class_normalization"]), len(vocabulary)))
        output.write(struct.pack("<" + "I" * len(vocabulary), *(index if index < 3 else ord(char) for index, char in enumerate(vocabulary))))
        ngram(output, args.character, len(vocabulary), 5)
        ngram(output, args.classes, len(tags), 4)
        output.write(struct.pack("<dII", -log_total, tags.index("x"), len(tokenizer)))
        for line in tokenizer:
            word, frequency, tag = line.split("\t")
            encoded = word.encode("utf-8")
            output.write(struct.pack("<HHd", len(encoded), int(tag), math.log(int(frequency)) - log_total))
            output.write(encoded)
    manifest = {"schema": "cnime-language-runtime-package-v1", "model_sha256": sha(path), "model_bytes": path.stat().st_size,
                "selection_sha256": sha(args.selection), "selected": config,
                "character_training_sha256": sha(args.character / "training-report.json"),
                "class_training_sha256": sha(args.classes / "training-report.json"),
                "runtime_primary_enabled": False, "requires_parity_latency_and_reported_case_gates": True}
    (args.out / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    print(json.dumps(manifest), flush=True)


if __name__ == "__main__":
    main()
