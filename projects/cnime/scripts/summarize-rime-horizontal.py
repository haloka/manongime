#!/usr/bin/env python3
from __future__ import annotations

import argparse
import csv
import json
import statistics
import sys
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parents[1]
PYTHON_ROOT = PROJECT_ROOT / "python"
if str(PYTHON_ROOT) not in sys.path:
    sys.path.insert(0, str(PYTHON_ROOT))

from cnime_train.rime_horizontal import (  # noqa: E402
    character_accuracy,
    read_keystroke_cases,
    write_json,
)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--cases", type=Path, required=True)
    parser.add_argument("--asset-audit", type=Path, required=True)
    parser.add_argument("--cnime-score", type=Path)
    parser.add_argument("--cnime-case-score", type=Path)
    parser.add_argument("--cnime-snapshots", type=Path)
    parser.add_argument("--protocol", default="cnime-rime-horizontal-v2")
    parser.add_argument("--out", type=Path, required=True)
    return parser.parse_args()


def read_json(path: Path) -> dict[str, object]:
    return json.loads(path.read_text(encoding="utf-8-sig"))


def read_tsv(path: Path) -> list[dict[str, str]]:
    with path.open("r", encoding="utf-8-sig", newline="") as source:
        return list(csv.DictReader(source, delimiter="\t"))


def rank_is_top1(value: str) -> bool:
    return value.strip() == "1"


def case_rank(rows: list[dict[str, str]], case_id: str) -> int | None:
    for row in rows:
        if row["case_id"] == case_id:
            value = row["final_rank"].strip()
            return int(value) if value else None
    raise ValueError(f"case score is missing {case_id}")


def cnime_character_accuracy(cases_path: Path, snapshots_path: Path) -> float:
    cases = read_keystroke_cases(cases_path)
    rows = read_tsv(snapshots_path)
    top_by_step: dict[tuple[str, int], str] = {}
    for row in rows:
        if row["rank"] == "1":
            top_by_step[(row["case_id"], int(row["step"]))] = row["candidate"]
    pairs = [
        (
            case.target_text,
            top_by_step.get((case.case_id, len(case.actions)), ""),
        )
        for case in cases
    ]
    return character_accuracy(pairs)


def collect_vendor(root: Path) -> dict[str, object]:
    rounds = sorted(path for path in root.glob("round-*") if path.is_dir())
    if not rounds:
        raise ValueError(f"{root}: no round directories")
    manifests = [read_json(path / "adapter-manifest.json") for path in rounds]
    scores = [read_json(path / "score" / "keystroke-score.json") for path in rounds]
    case_scores = [
        read_tsv(path / "score" / "keystroke-score-cases.tsv") for path in rounds
    ]
    fingerprints = {
        str(manifest["candidate_fingerprint_sha256"]) for manifest in manifests
    }
    if len(fingerprints) != 1:
        raise ValueError(f"{root}: candidate output changed across rounds")
    first_cases = [
        (row["case_id"], row["final_rank"]) for row in case_scores[0]
    ]
    for round_cases in case_scores[1:]:
        if [(row["case_id"], row["final_rank"]) for row in round_cases] != first_cases:
            raise ValueError(f"{root}: final ranks changed across rounds")
    overall = scores[0]["overall"]
    assert isinstance(overall, dict)
    adapter_quality = manifests[0]["quality"]
    assert isinstance(adapter_quality, dict)
    initialize_seconds = [
        float(manifest["initialize_seconds"]) for manifest in manifests
    ]
    return {
        "vendor": manifests[0]["vendor"],
        "schema_id": manifests[0]["schema_id"],
        "rounds": len(rounds),
        "deterministic": True,
        "candidate_fingerprint_sha256": next(iter(fingerprints)),
        "candidate_width": manifests[0]["candidate_width"],
        "measurement_boundary": manifests[0]["measurement_boundary"],
        "source": manifests[0]["source"],
        "metrics": overall,
        "by_domain": scores[0]["by_domain"],
        "by_input_mode": scores[0]["by_input_mode"],
        "sentence_exact": adapter_quality["sentence_exact"],
        "character_accuracy": adapter_quality["character_accuracy"],
        "round_latency_us": {
            name: int(statistics.median(int(row["latency_us"][name]) for row in manifests))
            for name in ("p50", "p95", "p99")
        },
        "initialization_seconds": {
            "cold_compile_and_load": initialize_seconds[0],
            "warm_load_median": statistics.median(initialize_seconds[1:])
            if len(initialize_seconds) > 1
            else initialize_seconds[0],
        },
        "case_scores": case_scores[0],
    }


def paired_comparison(
    baseline: list[dict[str, str]], candidate: list[dict[str, str]]
) -> dict[str, object]:
    baseline_by_id = {row["case_id"]: rank_is_top1(row["final_rank"]) for row in baseline}
    candidate_by_id = {
        row["case_id"]: rank_is_top1(row["final_rank"]) for row in candidate
    }
    if baseline_by_id.keys() != candidate_by_id.keys():
        raise ValueError("paired comparison case IDs differ")
    wins = losses = ties = 0
    for case_id, baseline_hit in baseline_by_id.items():
        candidate_hit = candidate_by_id[case_id]
        if candidate_hit and not baseline_hit:
            wins += 1
        elif baseline_hit and not candidate_hit:
            losses += 1
        else:
            ties += 1
    cases = len(baseline_by_id)
    return {
        "cases": cases,
        "candidate_wins": wins,
        "candidate_losses": losses,
        "ties": ties,
        "paired_top1_delta": (wins - losses) / cases,
    }


def percent(value: object) -> str:
    return f"{float(value) * 100.0:.2f}%"


def main() -> None:
    args = parse_args()
    root = args.root.resolve()
    cases_path = args.cases.resolve()
    vendors = [
        collect_vendor(path)
        for path in sorted((root / "vendors").iterdir())
        if path.is_dir()
    ]
    if not vendors:
        raise SystemExit("no vendor results")
    asset_audit = read_json(args.asset_audit.resolve())
    cases = read_keystroke_cases(cases_path)
    case_count = len(cases)

    cnime = None
    cnime_cases = None
    if args.cnime_score or args.cnime_case_score or args.cnime_snapshots:
        if not (args.cnime_score and args.cnime_case_score and args.cnime_snapshots):
            raise SystemExit(
                "CNIME comparison requires --cnime-score, --cnime-case-score and --cnime-snapshots"
            )
        cnime_score = read_json(args.cnime_score.resolve())
        cnime_cases = read_tsv(args.cnime_case_score.resolve())
        cnime = {
            "metrics": cnime_score["overall"],
            "by_domain": cnime_score["by_domain"],
            "by_input_mode": cnime_score["by_input_mode"],
            "sentence_exact": cnime_score["overall"]["final_top1"],
            "character_accuracy": cnime_character_accuracy(
                cases_path, args.cnime_snapshots.resolve()
            ),
            "measurement_boundary": "scoped_named_pipe_roundtrip",
            "source": {
                "score": str(args.cnime_score.resolve()),
                "case_score": str(args.cnime_case_score.resolve()),
                "snapshots": str(args.cnime_snapshots.resolve()),
            },
        }

    comparisons = {}
    if cnime_cases is not None:
        comparisons = {
            str(vendor["vendor"]): paired_comparison(
                cnime_cases, vendor["case_scores"]
            )
            for vendor in vendors
        }

    focus_cases = []
    for case in cases:
        if not case.source_ref.startswith("user-reported-"):
            continue
        systems: dict[str, object] = {}
        if cnime_cases is not None:
            rank = case_rank(cnime_cases, case.case_id)
            systems["cnime"] = {"final_rank": rank, "top1_passed": rank == 1}
        for vendor in vendors:
            rank = case_rank(vendor["case_scores"], case.case_id)
            systems[str(vendor["vendor"])] = {
                "final_rank": rank,
                "top1_passed": rank == 1,
            }
        focus_cases.append(
            {
                "case_id": case.case_id,
                "input": "".join(case.actions),
                "target": case.target_text,
                "source_ref": case.source_ref,
                "required_final_rank": 1,
                "systems": systems,
            }
        )

    result = {
        "schema": "cnime-rime-horizontal-result-v2",
        "protocol": args.protocol,
        "claim_status": "engineering-frozen-set-only",
        "winner_claim_allowed": False,
        "cases": str(cases_path),
        "candidate_width": 5,
        "rounds_required": 5,
        "cnime": cnime,
        "rime": [
            {key: value for key, value in vendor.items() if key != "case_scores"}
            for vendor in vendors
        ],
        "paired_against_cnime": comparisons,
        "focus_cases": focus_cases,
        "asset_audit": asset_audit,
        "limitations": [
            f"The {case_count}-case set is a synthetic engineering regression set, not a representative population estimate.",
            "Rime latency is in-process Python/ctypes while CNIME latency is a named-pipe roundtrip; latency values are not ranked against each other.",
            "RIME-LMDG is a data/model build project; only rime-wanxiang is scored as an end-to-end Rime schema.",
            "Association/next-word capability is reported separately and unsupported capabilities are not scored as zero.",
            "CC-BY-4.0 assets remain evaluation-only until product attribution and source-rights review closes.",
        ],
    }
    args.out.mkdir(parents=True, exist_ok=True)
    write_json(args.out / "result.json", result)

    rows = []
    if cnime:
        rows.append(
            (
                "CNIME current",
                cnime["metrics"],
                cnime["by_input_mode"],
                cnime["sentence_exact"],
                cnime["character_accuracy"],
                cnime["measurement_boundary"],
            )
        )
    for vendor in vendors:
        label = (
            "Wanxiang + 400 MB Gram"
            if vendor["vendor"] == "rime_wanxiang_with_gram"
            else "Wanxiang base"
        )
        rows.append(
            (
                label,
                vendor["metrics"],
                vendor["by_input_mode"],
                vendor["sentence_exact"],
                vendor["character_accuracy"],
                vendor["measurement_boundary"],
            )
        )

    report = [
        "# CNIME × RIME-LMDG / 万象同协议横向评测",
        "",
        f"> 结论边界：这是 {case_count} 条冻结工程集，不是总体用户分布；本报告禁止据此宣称“超过某输入法”。",
        "",
        "## 同候选宽度质量结果",
        "",
        "| 方案 | Top-1 | Recall@5 | MRR@5 | exact Top-1 | typo Top-1 | correction Top-1 | 字符准确率 |",
        "|---|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for label, metrics, by_mode, _sentence_exact, char_acc, _boundary in rows:
        report.append(
            "| {} | {} | {} | {} | {} | {} | {} | {} |".format(
                label,
                percent(metrics["final_top1"]),
                percent(metrics["final_recall_at_5"]),
                f"{float(metrics['final_mrr_at_5']):.4f}",
                percent(by_mode["exact"]["final_top1"]),
                percent(by_mode["typo"]["final_top1"]),
                percent(by_mode["correction"]["final_top1"]),
                percent(char_acc),
            )
        )

    report.extend(
        [
            "",
            "## 配对差异",
            "",
            "| 对照 | 相对 CNIME 赢/输/平 | Top-1 配对差值 |",
            "|---|---:|---:|",
        ]
    )
    if comparisons:
        for vendor in vendors:
            comparison = comparisons[str(vendor["vendor"])]
            report.append(
                "| {} | {}/{}/{} | {} |".format(
                    vendor["vendor"],
                    comparison["candidate_wins"],
                    comparison["candidate_losses"],
                    comparison["ties"],
                    percent(comparison["paired_top1_delta"]),
                )
            )
    else:
        report.append("| CNIME 基线未提供 | — | — |")

    if focus_cases:
        report.extend(
            [
                "",
                "## 用户报告焦点用例",
                "",
                "| 输入 → 目标 | CNIME | 万象 Base | 万象 + Gram |",
                "|---|---:|---:|---:|",
            ]
        )
        for focus in focus_cases:
            systems = focus["systems"]
            assert isinstance(systems, dict)

            def display_rank(system: str) -> str:
                result = systems.get(system)
                if not isinstance(result, dict):
                    return "—"
                rank = result.get("final_rank")
                return f"Top-{rank}" if rank is not None else "未召回"

            report.append(
                "| `{}` → {} | {} | {} | {} |".format(
                    focus["input"],
                    focus["target"],
                    display_rank("cnime"),
                    display_rank("wanxiang"),
                    display_rank("rime_wanxiang_with_gram"),
                )
            )

    dictionaries = asset_audit["dictionaries"]
    gram = asset_audit.get("gram")
    report.extend(
        [
            "",
            "## 数据资产审计",
            "",
            f"- 默认导入词库：{dictionaries['file_count']} 个，{dictionaries['entries']:,} 行，"
            f"{dictionaries['unique_terms']:,} 个唯一词面，{dictionaries['bytes'] / 1024 / 1024:.2f} MiB。",
            f"- 5 字以上词条：{dictionaries['length_buckets'].get('5-8', 0) + dictionaries['length_buckets'].get('9+', 0):,} 行；"
            "它是万象长短语覆盖的直接优势，但必须单独监控陈旧词、低频噪声和体积。",
            f"- Gram：{gram['bytes'] / 1024 / 1024:.2f} MiB，SHA-256 `{gram['sha256']}`。"
            if gram
            else "- Gram：未提供，本轮不能代表万象完整能力。",
            "",
            "## 延迟口径",
            "",
        ]
    )
    for label, _metrics, _by_mode, _sentence_exact, _char_acc, boundary in rows:
        report.append(f"- {label}: `{boundary}`。")
    report.extend(
        [
            "",
            "因此延迟只做各自回归门，不在本表判输赢。万象五轮候选指纹必须完全一致；"
            "CNIME 与万象都固定学习关闭、云关闭、解码过程断网。",
            "",
            "## 能力边界",
            "",
            "- 拼音转汉字：同一动作轨迹、同一目标、同一 Top-5 宽度，可直接配对。",
            "- 下一词/联想：CNIME Q1.x 是已上屏上下文的候选无关预测；万象当前配置关闭 "
            "`contextual_suggestions`，不能把“不提供相同接口”记成 0 分。",
            "- RIME-LMDG：作为词库、注音和 Gram 数据工程评估，不冒充完整输入法。",
            "- 宿主兼容：Notepad/Chrome/VS Code 候选窗与 TSF 生命周期仍走人工黑盒门，"
            "librime 进程内结果不能替代。",
            "",
            "## 采用建议",
            "",
            "1. 吸收：带调“词面+读音+词频”联合统计、词库分层、长短语独立层、Gram 与词库协同、"
            "真实 librime 整句回放。",
            "2. 重做：把手调权重改成冻结 validation 选型；每个领域保留最差切片、配对差和失败账本。",
            "3. 不照搬：400 MB Gram 直接进入 CNIME 快路径、数据来源只写类别不写逐源权利、"
            "以自有语料测试或同义词归一化后的数字作为对外胜负结论。",
            "4. 研究用途继续外置；若要产品化，先完成逐源权利、CC-BY 署名、变更标记和可撤回更新清单。",
            "",
        ]
    )
    (args.out / "report.md").write_text("\n".join(report), encoding="utf-8")
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
