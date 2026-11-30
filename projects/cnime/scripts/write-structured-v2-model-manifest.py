from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Seal the CNIME initial structured shadow model")
    parser.add_argument("--model-dir", type=Path, required=True)
    parser.add_argument("--dataset-manifest", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    return parser.parse_args()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def identity(path: Path) -> dict[str, object]:
    if not path.is_file():
        raise FileNotFoundError(path)
    return {"path": path.name, "bytes": path.stat().st_size, "sha256": sha256_file(path)}


def main() -> None:
    args = parse_args()
    training = json.loads((args.model_dir / "training-report.json").read_text(encoding="utf-8"))
    export = json.loads((args.model_dir / "ranker.int8.export.json").read_text(encoding="utf-8"))
    dataset = json.loads(args.dataset_manifest.read_text(encoding="utf-8"))
    test = export["quantized_evaluation"]["test"]
    promoted = (
        test["top1"] > test["generation_baseline_top1"]
        and test["mrr"] > test["generation_baseline_mrr"]
    )
    if promoted:
        raise ValueError("this tool seals shadow-only initial models, not product-rank models")
    files = [
        identity(args.model_dir / "ranker.int8.onnx"),
        identity(args.model_dir / "config.json"),
        identity(args.model_dir / "vocab.json"),
    ]
    value = {
        "schema": "cnime-structured-shadow-model-v1",
        "status": "shadow-only",
        "training_policy": "all-46-local-novels-only",
        "evaluation_policy": "licensed-non-novel-only",
        "declared_novel_source_files": dataset["declared_novel_source_files"],
        "splits": training["splits"],
        "seed": training["seed"],
        "best_validation_mrr": training["best_validation_mrr"],
        "quantized_validation": export["quantized_evaluation"]["validation"],
        "quantized_test": test,
        "single_case_latency": export["single_case_latency"],
        "promotion_gate_passed": False,
        "raw_training_assets_packaged": False,
        "dataset_manifest_sha256": sha256_file(args.dataset_manifest),
        "files": files,
    }
    args.out.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"sealed_structured_shadow_model sha256={sha256_file(args.out)}")


if __name__ == "__main__":
    main()
