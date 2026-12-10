"""Write a complete, per-sentence before/after checklist from preserved IPC evidence."""
import argparse
from collections import Counter
import importlib.util
import json
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("ranking_lab", Path(__file__).with_name("run-ranking-lab.py"))
lab = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(lab)


def predictions(phase, cases):
    source = phase / "recovery/predictions.jsonl"
    if not source.exists():
        source = phase / "predictions.jsonl"
    rows = lab.read_rows(source)
    by_id = {row["case_id"]: row for row in rows}
    if len(rows) != len(by_id) or set(by_id) - {case["case_id"] for case in cases}:
        raise ValueError("duplicate or foreign prediction identity")
    return by_id, {"path": str(source), "sha256": lab.digest(source), "observed": len(rows)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--repaired-root", type=Path, help="An immutable later repaired run; original measurements remain untouched")
    args = parser.parse_args()
    run, out = args.run.resolve(), args.out.resolve()
    manifest = json.loads((run / "reviewed/manifest.json").read_text(encoding="utf-8"))
    cases_path = run / "reviewed/test.jsonl"
    if lab.digest(cases_path) != manifest["outputs"]["test"]:
        raise ValueError("frozen cases changed")
    cases = lab.read_rows(cases_path)
    if len(cases) != 4000 or len({case["target"] for case in cases}) != 4000:
        raise ValueError("need the complete 4,000 unique-sentence checklist")
    before, before_id = predictions(run / "test", cases)
    repaired_root = args.repaired_root.resolve() if args.repaired_root else run / "repaired"
    after, after_id = predictions(repaired_root / "test", cases)
    out.mkdir(parents=True, exist_ok=False)
    summary = {"case_count": 4000, "template_families": len({case["template_family"] for case in cases}),
               "measurement_complete": len(before) == len(after) == 4000,
               "cases_sha256": lab.digest(cases_path), "predictions": {"before": before_id, "after": after_id},
               "new_independent_natural_sample": False, "latency_scope": "Observed under evaluation load; baseline and repaired processes may overlap. Not a controlled isolated timing comparison.",
               "domains": {}, "labels_frozen_before_replay": True}
    pairs, totals = [], Counter()
    for case in cases:
        old, new = before.get(case["case_id"], {}), after.get(case["case_id"], {})
        a = lab.full_rank(old.get("primary", []), case["target"], case["raw_pinyin"])
        b = lab.full_rank(new.get("primary", []), case["target"], case["raw_pinyin"])
        counts = summary["domains"].setdefault(case["domain"], Counter())
        values = {"cases": 1, "before_top1": int(a == 1), "after_top1": int(b == 1),
                  "before_top3": int(a is not None and a <= 3), "after_top3": int(b is not None and b <= 3),
                  "top1_improved": int(a != 1 and b == 1), "top1_harmed": int(a == 1 and b != 1),
                  "top3_harmed": int(a is not None and a <= 3 and (b is None or b > 3)),
                  "before_unavailable": int(old.get("status") != "ready"), "after_unavailable": int(new.get("status") != "ready"),
                  "before_late_cases": int(not lab.timely(old)), "after_late_cases": int(not lab.timely(new))}
        counts.update(values)
        totals.update(values)
        pairs.append({"case_id": case["case_id"], "domain": case["domain"], "template_family": case["template_family"],
                      "target": case["target"], "pinyin": case["pinyin"], "raw_pinyin": case["raw_pinyin"],
                      "before_rank": a, "after_rank": b,
                      "before_top1": old.get("primary", [{}])[0].get("text") if old.get("primary") else None,
                      "after_top1": new.get("primary", [{}])[0].get("text") if new.get("primary") else None,
                      "content_passed": new.get("status") == "ready" and b is not None and b <= case["maximum_rank"],
                      "after_status": new.get("status", "missing"), "timely": lab.timely(new),
                      "incremental_late_steps": new.get("incremental_deadline_steps"),
                      "roundtrip_us": new.get("roundtrip_us"), "engine_elapsed_us": new.get("engine_elapsed_us")})
    summary["totals"] = dict(totals)
    summary["all_4000_content_passed"] = totals["after_top3"] == 4000 and summary["measurement_complete"]
    lab.write_json(out / "summary.json", summary)
    lab.write_rows(out / "results.jsonl", pairs)
    lab.write_rows(out / "failures.jsonl", [row for row in pairs if not row["content_passed"] or not row["timely"]])
    with (out / "checked-checklist.txt").open("x", encoding="utf-8") as stream:
        stream.write("CNIME 4000句实际检查结果\n内容通过=真实主列前三内完整目标；延迟单列。原文与拼音在输入法回放之前已封存。\n\n")
        for row in pairs:
            state = "内容通过" if row["content_passed"] else "内容未通过"
            latency = "逐键及时" if row["timely"] else "超时或不可用"
            stream.write(f"[{state}] {row['case_id']} | {row['target']}。 | {row['pinyin']} | 旧首选={row['before_top1']} | 新首选={row['after_top1']} | 目标名次={row['after_rank'] or '未出现'} | {latency}\n")
    reviewed_count = manifest.get("counts", {}).get("agent-reviewed-before-replay", 0)
    lines = ["# 4000句自动检查结果", "", "句子和拼音由助手编写的160种句式及词槽组合而成；每种25条，8个领域各500条。", "",
             f"所有拼音在回放前经过交叉校验，{reviewed_count}条分歧经助手复核。这里是合成回归测试，不代表自然使用准确率。", "",
             "| 领域 | 句数 | 旧首选 | 新首选 | 旧前三 | 新前三 | 首选改善/误改 |", "|---|---:|---:|---:|---:|---:|---:|"]
    for domain, counts in summary["domains"].items():
        lines.append(f"| {domain} | {counts['cases']} | {counts['before_top1']} | {counts['after_top1']} | {counts['before_top3']} | {counts['after_top3']} | {counts['top1_improved']}/{counts['top1_harmed']} |")
    lines += ["", f"完整记录：{summary['measurement_complete']}；4000句内容全部通过：{summary['all_4000_content_passed']}。", "",
              "逐条结果见 `checked-checklist.txt` 和 `results.jsonl`，未通过项与超时见 `failures.jsonl`。", "",
              "两个隔离进程的部分回放时间重叠，时延是当时评测负载下的实测，不用于宣称正常负载性能改善；专项45毫秒门另行报告。"]
    (out / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(json.dumps({"report": str(out / "report.md"), **summary["totals"], "measurement_complete": summary["measurement_complete"]}, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
