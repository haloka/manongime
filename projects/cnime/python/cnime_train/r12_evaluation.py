"""Confirmatory metrics and immutable error ledger for R12."""

from __future__ import annotations

import json
from collections import Counter, defaultdict
from collections.abc import Mapping, Sequence
from pathlib import Path

from .r5_frozen import sha256_file


REPORT_SCHEMA = "cnime-nextword-r12-rust-batch-evaluation-v1"
RESULT_SCHEMA = "cnime-nextword-r12-confirmation-v1"
GENERAL_DOMAINS = {
    "conversation",
    "encyclopedia",
    "office-governance",
    "public-current",
    "technical-scholarly",
}


def _read_json(path: Path) -> dict[str, object]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path}: expected JSON object")
    return value


def validate_report(
    report: Mapping[str, object],
    *,
    ranker: bool,
    calibration: bool,
) -> None:
    if (
        report.get("schema") != REPORT_SCHEMA
        or report.get("split") != "r12-frozen"
        or report.get("new_frozen_read") is not True
        or report.get("r12_frozen_read") is not True
        or report.get("int8_ranker_used") is not ranker
        or report.get("fusion_calibration_used") is not calibration
    ):
        raise ValueError("invalid R12 Rust evaluation report")


def _case_map(
    report: Mapping[str, object],
    *,
    domains: set[str] | None = None,
) -> dict[str, dict[str, object]]:
    rows = report.get("case_results")
    if not isinstance(rows, Sequence) or isinstance(rows, (str, bytes)):
        raise ValueError("R12 report has no case results")
    result = {}
    for row in rows:
        if not isinstance(row, Mapping):
            raise ValueError("R12 case result is not an object")
        domain = str(row["domain"])
        if domains is not None and domain not in domains:
            continue
        two = row.get("two")
        if not isinstance(two, Mapping):
            continue
        case_id = str(row["case_id"])
        result[case_id] = {
            "domain": domain,
            "raw": bool(two["raw"]),
            "selected": bool(two["selected"]),
            "rank": (
                int(two["selected_rank"])
                if two.get("selected_rank") is not None
                else None
            ),
        }
    return result


def domain_metrics(
    report: Mapping[str, object],
    *,
    domains: set[str] | None = None,
) -> dict[str, dict[str, object]]:
    values: dict[str, Counter[str]] = defaultdict(Counter)
    reciprocal: Counter[str] = Counter()
    for row in _case_map(report, domains=domains).values():
        domain = str(row["domain"])
        target = values[domain]
        target["eligible"] += 1
        target["raw_hits"] += int(bool(row["raw"]))
        target["selected_hits"] += int(bool(row["selected"]))
        rank = row["rank"]
        if rank is not None:
            rank = int(rank)
            target["top1_hits"] += int(rank == 1)
            target["top3_hits"] += int(rank <= 3)
            reciprocal[domain] += 1.0 / rank
    output = {}
    for domain, target in sorted(values.items()):
        eligible = max(1, int(target["eligible"]))
        output[domain] = {
            "eligible": int(target["eligible"]),
            "raw_hits": int(target["raw_hits"]),
            "selected_hits": int(target["selected_hits"]),
            "raw_recall": target["raw_hits"] / eligible,
            "selected_recall": target["selected_hits"] / eligible,
            "top1": target["top1_hits"] / eligible,
            "top3": target["top3_hits"] / eligible,
            "mean_reciprocal_rank": reciprocal[domain] / eligible,
        }
    return output


def compare_reports(
    baseline: Mapping[str, object],
    candidate: Mapping[str, object],
    *,
    domains: set[str] | None = None,
) -> dict[str, object]:
    left_cases = _case_map(baseline, domains=domains)
    right_cases = _case_map(candidate, domains=domains)
    if left_cases.keys() != right_cases.keys():
        raise ValueError("R12 paired reports contain different cases")
    membership_exact = all(
        (
            left_cases[case_id]["raw"],
            left_cases[case_id]["selected"],
        )
        == (
            right_cases[case_id]["raw"],
            right_cases[case_id]["selected"],
        )
        for case_id in left_cases
    )
    if not membership_exact:
        raise ValueError("R12 ranker changed candidate membership")
    left_metrics = domain_metrics(baseline, domains=domains)
    right_metrics = domain_metrics(candidate, domains=domains)
    comparisons = {}
    for domain in sorted(left_metrics.keys() | right_metrics.keys()):
        before = left_metrics[domain]
        after = right_metrics[domain]
        comparisons[domain] = {
            "baseline": before,
            "candidate": after,
            "top1_delta": float(after["top1"]) - float(before["top1"]),
            "top3_delta": float(after["top3"]) - float(before["top3"]),
            "mrr_delta": float(after["mean_reciprocal_rank"])
            - float(before["mean_reciprocal_rank"]),
        }
    return {
        "candidate_membership_exact": True,
        "cases": len(left_cases),
        "domains": comparisons,
    }


def _rank_order(value: object) -> int:
    return int(value) if value is not None else 1 << 30


def build_error_ledger(
    heuristic: Mapping[str, object],
    r10_bank: Mapping[str, object],
    r11: Mapping[str, object],
) -> tuple[list[dict[str, object]], dict[str, object]]:
    heuristic_cases = _case_map(heuristic)
    r10_cases = _case_map(r10_bank, domains={"bank-query"})
    r11_cases = _case_map(r11)
    rows = []
    counts: dict[str, Counter[str]] = defaultdict(Counter)
    for case_id, candidate in sorted(r11_cases.items()):
        domain = str(candidate["domain"])
        baseline = (
            r10_cases.get(case_id)
            if domain == "bank-query"
            else heuristic_cases.get(case_id)
        )
        if baseline is None:
            raise ValueError(f"R12 ledger has no baseline for {case_id}")
        if not candidate["raw"]:
            category = "retrieval-miss"
        elif not candidate["selected"]:
            category = "shortlist-miss"
        elif candidate["rank"] is None:
            category = "ranker-unscored"
        elif int(candidate["rank"]) > 1:
            category = "top1-rank-miss"
        else:
            continue
        before_rank = baseline["rank"]
        after_rank = candidate["rank"]
        before_order = _rank_order(before_rank)
        after_order = _rank_order(after_rank)
        movement = (
            "improved"
            if after_order < before_order
            else "regressed"
            if after_order > before_order
            else "unchanged"
        )
        counts[domain][category] += 1
        counts[domain][f"movement:{movement}"] += 1
        rows.append(
            {
                "schema": "cnime-nextword-r12-error-ledger-row-v1",
                "case_id": case_id,
                "domain": domain,
                "failure_class": category,
                "baseline": (
                    "r10-int8" if domain == "bank-query" else "heuristic"
                ),
                "baseline_rank": before_rank,
                "r11_rank": after_rank,
                "movement": movement,
                "training_use": "prohibited-r12-frozen-identity",
            }
        )
    summary = {
        domain: dict(sorted(counter.items()))
        for domain, counter in sorted(counts.items())
    }
    return rows, summary


def evaluate_confirmation(
    protocol: Mapping[str, object],
    heuristic: Mapping[str, object],
    r10_bank: Mapping[str, object],
    r11: Mapping[str, object],
) -> tuple[dict[str, object], list[dict[str, object]]]:
    validate_report(heuristic, ranker=False, calibration=False)
    validate_report(r10_bank, ranker=True, calibration=False)
    validate_report(r11, ranker=True, calibration=True)
    runtime = protocol.get("locked_runtime")
    gate = protocol.get("confirmation_gate")
    if not isinstance(runtime, Mapping) or not isinstance(gate, Mapping):
        raise ValueError("R12 protocol runtime or confirmation gate is missing")
    r11_ref = runtime.get("r11_ranker")
    calibration_ref = runtime.get("r11_fusion_calibration")
    if not isinstance(r11_ref, Mapping) or not isinstance(
        calibration_ref, Mapping
    ):
        raise ValueError("R12 locked R11 evidence is missing")
    if (
        r11.get("fusion_calibration_ranker_sha256")
        != r11_ref.get("sha256")
        or int(r11.get("int8_ranker_bytes", -1))
        != int(r11_ref.get("bytes", -2))
        or int(r10_bank.get("int8_ranker_bytes", -1))
        != int(runtime["r10_ranker"]["bytes"])
    ):
        raise ValueError("R12 report ranker identity differs from the lock")

    general = compare_reports(
        heuristic, r11, domains=set(GENERAL_DOMAINS)
    )
    bank = compare_reports(r10_bank, r11, domains={"bank-query"})
    if heuristic.get("membership_checksum") != r11.get(
        "membership_checksum"
    ):
        raise ValueError("R12 heuristic/R11 membership checksum differs")

    general_deltas = [
        float(value["top1_delta"])
        for value in general["domains"].values()
    ]
    if set(general["domains"]) != GENERAL_DOMAINS:
        raise ValueError("R12 general-domain coverage is incomplete")
    macro_delta = sum(general_deltas) / len(general_deltas)
    worst_delta = min(general_deltas)
    bank_values = list(bank["domains"].values())
    if len(bank_values) != 1:
        raise ValueError("R12 bank comparison is incomplete")
    bank_delta = float(bank_values[0]["top1_delta"])
    checks = {
        "general_macro_top1": macro_delta
        >= float(gate["minimum_general_macro_top1_delta_vs_heuristic"]),
        "general_worst_top1": worst_delta
        >= float(
            gate["minimum_worst_general_domain_top1_delta_vs_heuristic"]
        ),
        "bank_query_top1": bank_delta
        >= float(gate["minimum_bank_query_top1_delta_vs_r10"]),
        "candidate_membership": bool(
            general["candidate_membership_exact"]
            and bank["candidate_membership_exact"]
        ),
        "maximum_selected_pool": int(r11["maximum_selected_pool_size"])
        <= int(gate["maximum_selected_pool"]),
        "rust_throughput": float(r11["cases_per_second"])
        >= float(gate["minimum_rust_cases_per_second"]),
        "peak_working_set": int(r11["peak_working_set_bytes"])
        <= int(gate["maximum_peak_working_set_bytes"]),
    }
    ledger, ledger_summary = build_error_ledger(heuristic, r10_bank, r11)
    confirmed = all(checks.values())
    result = {
        "schema": RESULT_SCHEMA,
        "milestone": "M0.8/Q1.5-R12-05",
        "status": (
            "confirmed-r11-on-multisource-frozen"
            if confirmed
            else "diagnostic-only-no-retune"
        ),
        "r12_closed": True,
        "r12_may_be_reused_for_selection": False,
        "r12_may_be_used_for_training": False,
        "r12_may_be_used_for_calibration": False,
        "new_frozen_read": True,
        "comparisons": {
            "general_vs_heuristic": general,
            "bank_query_vs_r10": bank,
        },
        "summary": {
            "general_macro_top1_delta_vs_heuristic": macro_delta,
            "general_worst_top1_delta_vs_heuristic": worst_delta,
            "bank_query_top1_delta_vs_r10": bank_delta,
            "r11_cases_per_second": r11["cases_per_second"],
            "r11_peak_working_set_bytes": r11["peak_working_set_bytes"],
            "r11_maximum_selected_pool": r11[
                "maximum_selected_pool_size"
            ],
        },
        "checks": checks,
        "error_ledger_summary": ledger_summary,
        "failure_behavior": gate["failure_behavior"],
    }
    return result, ledger


def write_confirmation(
    protocol_path: Path,
    heuristic_path: Path,
    r10_bank_path: Path,
    r11_path: Path,
    output: Path,
) -> dict[str, object]:
    if output.exists():
        raise FileExistsError(f"R12 confirmation output exists: {output}")
    protocol = _read_json(protocol_path)
    result, ledger = evaluate_confirmation(
        protocol,
        _read_json(heuristic_path),
        _read_json(r10_bank_path),
        _read_json(r11_path),
    )
    output.mkdir(parents=True)
    ledger_path = output / "error-ledger.jsonl"
    with ledger_path.open("w", encoding="utf-8", newline="\n") as sink:
        for row in ledger:
            sink.write(
                json.dumps(row, ensure_ascii=False, separators=(",", ":"))
                + "\n"
            )
    result["error_ledger"] = {
        "path": str(ledger_path.resolve()),
        "bytes": ledger_path.stat().st_size,
        "sha256": sha256_file(ledger_path),
        "rows": len(ledger),
        "training_use": "prohibited-r12-frozen-identity",
    }
    result["inputs"] = {
        name: {
            "path": str(path.resolve()),
            "bytes": path.stat().st_size,
            "sha256": sha256_file(path),
        }
        for name, path in (
            ("protocol", protocol_path),
            ("heuristic", heuristic_path),
            ("r10_bank", r10_bank_path),
            ("r11", r11_path),
        )
    }
    result_path = output / "confirmation.json"
    result_path.write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return result
