"""Learn right-to-left character evidence from the exact already-audited training spans."""
import argparse
from array import array
import hashlib
import json
from pathlib import Path
import shutil
import sys
import time
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.character_language import BITS, BOS, EOS, build_order


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--forward", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=False)
    started = time.monotonic()
    vocabulary = json.loads((args.forward / "vocab.json").read_text(encoding="utf-8"))
    ids = {char: index for index, char in enumerate(vocabulary)}
    shutil.copyfile(args.forward / "vocab.json", args.out / "vocab.json")
    shutil.copyfile(args.forward / "unigram.npy", args.out / "unigram.npy")
    digest = hashlib.sha256()
    with (args.forward / "training-spans.txt").open("rb") as source, (args.out / "training-ids.bin").open("xb") as output:
        for index, raw in enumerate(source, 1):
            digest.update(raw)
            values = [ids.get(char, 0) for char in raw.decode("utf-8").strip()[::-1]]
            array("H", [BOS] * 4 + values + [EOS]).tofile(output)
            if index % 500000 == 0:
                print(f"reversed_spans={index}", flush=True)
    values = np.memmap(args.out / "training-ids.bin", dtype="<u2", mode="r")
    packed = np.asarray(values, dtype=np.uint64)
    orders = []
    for order in range(2, 6):
        packed = (packed[:-1] << np.uint64(BITS)) | values[order - 1:]
        keys, counts = np.unique(packed[values[order - 1:] >= EOS], return_counts=True)
        arrays = build_order(keys, counts, [1, 1, 2, 3, 3][order - 1])
        for field, result in zip(("keys", "observed", "contexts", "backoff"), arrays):
            np.save(args.out / f"order-{order}-{field}.npy", result)
        orders.append({"order":order, "observed":len(keys), "retained":len(arrays[0])})
        print(json.dumps(orders[-1]), flush=True)
        del keys, counts
    report = {"schema":"cnime-reverse-character-language-v1", "direction":"right-to-left",
              "training_spans_sha256":digest.hexdigest(), "forward_training_sha256":hashlib.sha256((args.forward / "training-report.json").read_bytes()).hexdigest(),
              "same_training_sentences_as_forward":True, "composition_end_is_not_sentence_end":True,
              "orders":orders, "seconds":time.monotonic()-started, "runtime_enabled":False}
    (args.out / "training-report.json").write_text(json.dumps(report,indent=2),encoding="utf-8")
    print(json.dumps(report),flush=True)


if __name__ == "__main__":
    main()
