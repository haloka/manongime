"""Audit an uncontended R12 resource repeat without changing quality."""

from __future__ import annotations

import json
from collections.abc import Mapping
from pathlib import Path

from .r5_frozen import sha256_file
from .r12_evaluation import validate_report


RECEIPT_SCHEMA = "cnime-nextword-r12-resource-repeat-v1"
RESOURCE_FIELDS = {
    "elapsed_seconds",
    "cases_per_second",
    "peak_working_set_bytes",
}


def _read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def compare_resource_repeats(
    contended: Mapping[str, object],
    uncontended: Mapping[str, object],
    *,
    minimum_cases_per_second: float,
    maximum_peak_working_set_bytes: int,
) -> dict[str, object]:
    """Require byte-equivalent quality while accepting resource-only drift."""
    validate_report(contended, ranker=True, calibration=True)
    validate_report(uncontended, ranker=True, calibration=True)
    contended_quality = {
        key: value
        for key, value in contended.items()
        if key not in RESOURCE_FIELDS
    }
    uncontended_quality = {
        key: value
        for key, value in uncontended.items()
        if key not in RESOURCE_FIELDS
    }
    quality_exact = contended_quality == uncontended_quality
    checks = {
        "quality_payload_exact": quality_exact,
        "checksum_exact": contended.get("checksum")
        == uncontended.get("checksum"),
        "membership_checksum_exact": contended.get("membership_checksum")
        == uncontended.get("membership_checksum"),
        "case_results_exact": contended.get("case_results")
        == uncontended.get("case_results"),
        "uncontended_throughput": float(
            uncontended["cases_per_second"]
        )
        >= minimum_cases_per_second,
        "uncontended_peak_working_set": int(
            uncontended["peak_working_set_bytes"]
        )
        <= maximum_peak_working_set_bytes,
    }
    if not quality_exact:
        raise ValueError("R12 resource repeat changed non-resource output")
    return {
        "schema": RECEIPT_SCHEMA,
        "milestone": "M0.8/Q1.5-R12-05A",
        "status": (
            "verified-uncontended-resource-repeat"
            if all(checks.values())
            else "resource-repeat-failed"
        ),
        "purpose": (
            "replace only the contended resource measurement; quality, "
            "candidate membership, model, calibration, and frozen input "
            "remain unchanged"
        ),
        "training_performed": False,
        "selection_performed": False,
        "calibration_performed": False,
        "frozen_reopened": False,
        "checks": checks,
        "measurements": {
            "contended": {
                field: contended[field] for field in sorted(RESOURCE_FIELDS)
            },
            "uncontended": {
                field: uncontended[field] for field in sorted(RESOURCE_FIELDS)
            },
        },
    }


def write_resource_repeat_receipt(
    contended_path: Path,
    uncontended_path: Path,
    output: Path,
    *,
    minimum_cases_per_second: float,
    maximum_peak_working_set_bytes: int,
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"R12 resource receipt output exists: {output}")
    result = compare_resource_repeats(
        _read_json(contended_path),
        _read_json(uncontended_path),
        minimum_cases_per_second=minimum_cases_per_second,
        maximum_peak_working_set_bytes=maximum_peak_working_set_bytes,
    )
    result["inputs"] = {
        name: {
            "path": str(path.resolve()),
            "bytes": path.stat().st_size,
            "sha256": sha256_file(path),
        }
        for name, path in (
            ("contended", contended_path),
            ("uncontended", uncontended_path),
        )
    }
    output.mkdir(parents=True)
    receipt_path = output / "receipt.json"
    receipt_path.write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return result
