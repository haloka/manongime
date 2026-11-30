from __future__ import annotations

import argparse
import json
from pathlib import Path


def main() -> None:
    parser = argparse.ArgumentParser(description="Seal a conservative residual-v3 gate")
    parser.add_argument("--model-dir", type=Path, required=True)
    parser.add_argument("--minimum-margin", type=float, default=0.75)
    args = parser.parse_args()
    if not 0.0 <= args.minimum_margin <= 10.0:
        raise ValueError("minimum-margin must be in 0..=10")
    config_path = args.model_dir / "config.json"
    report_path = args.model_dir / "training-report.json"
    config = json.loads(config_path.read_text(encoding="utf-8"))
    report = json.loads(report_path.read_text(encoding="utf-8"))
    if config.get("architecture") != "transformer-residual-v3":
        raise ValueError("calibration requires a residual-v3 checkpoint")
    fitted = float(report.get("selective_gate_threshold") or 0.0)
    effective = max(fitted, args.minimum_margin)
    config["selective_gate_threshold"] = effective
    config_path.write_text(
        json.dumps(config, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    value = {
        "schema": "cnime-structured-v3-calibration-v1",
        "fitted_validation_threshold": fitted,
        "minimum_safety_margin": args.minimum_margin,
        "runtime_threshold": effective,
        "selection_data": "validation-only",
        "test_labels_used_for_threshold": False,
    }
    (args.model_dir / "calibration.json").write_text(
        json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(f"calibrated runtime_threshold={effective:.6f}")


if __name__ == "__main__":
    main()
