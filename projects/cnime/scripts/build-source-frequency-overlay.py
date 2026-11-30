"""Create an immutable experimental overlay from hash-verified source layers."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from cnime_train.source_frequency import reconcile_source_floors

spec = importlib.util.spec_from_file_location("weight_audit", Path(__file__).with_name("audit-lexicon-weight-collisions.py"))
audit = importlib.util.module_from_spec(spec)
spec.loader.exec_module(audit)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--layers", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    manifest = json.loads((args.layers / "layers-manifest.json").read_text(encoding="utf-8-sig"))
    trusted, external, hashes = {}, {}, {}
    for layer in manifest["layers"]:
        path = args.layers / layer["path"]
        with path.open("rb") as source:
            digest = hashlib.file_digest(source, "sha256").hexdigest()
        if digest.lower() != layer["sha256"].lower():
            raise ValueError(f"Layer hash mismatch: {path.name}")
        hashes[path.name] = digest
        target = trusted if layer["runtime_role"] == "trusted" else external
        for key, weight in audit.rows(path):
            if not (weight >= 0 and weight < float("inf")):
                raise ValueError("Invalid source weight")
            target[key] = max(target.get(key, 0.0), weight)
    changes = reconcile_source_floors(trusted, external)
    args.out.mkdir(parents=True, exist_ok=False)
    overlay = args.out / "source-frequency-overlay.tsv"
    with overlay.open("w", encoding="utf-8", newline="\n") as out:
        out.write("term\tpinyin\tweight\n# runtime_role=trusted; existing-trusted-readings-only\n")
        for row in changes:
            out.write(f'{row["term"]}\t{row["pinyin"]}\t{row["reconciled_weight"]:.9g}\n')
    result = {"schema": "cnime-source-frequency-reconciliation-v1",
              "status": "candidate-only-pending-quality-gates",
              "source_layers": str(args.layers.resolve()), "source_hashes": hashes,
              "new_terms": 0, "changed_readings": len(changes), "changes": changes,
              "overlay_sha256": hashlib.sha256(overlay.read_bytes()).hexdigest()}
    (args.out / "reconciliation.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({"changed_readings": len(changes), "overlay": str(overlay.resolve())}, ensure_ascii=False))


if __name__ == "__main__":
    main()
