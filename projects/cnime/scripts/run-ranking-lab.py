"""Local, immutable ranking evaluation and selective-context calibration.

Uses the real installed Host on a private pipe with empty personal data. No
feedback, application typing, model installation, or test-set parameter search.
The policy is an offline proposal, never a claim of changed primary candidates.
"""
from __future__ import annotations

import argparse
from collections import Counter
from datetime import datetime, timezone
import hashlib
import importlib.metadata
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
HAN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")
RECIPE = {
    "schema": "cnime-selective-context-lab-v1",
    "margins": [0.0, 0.5, 1.0, 1.5, 2.0, 3.0],
    "minimum_validation_families": 400,
    "minimum_net_gain": 0.02,
    "maximum_harm_fraction": 0.01,
    "deadline_us": 45000,
    "minimum_candidate_characters": 3,
    "policy": "complete model winner; primary anchor present in model list; model-score margin; timely fallback",
    "selection_split": "validation original cases only",
    "model_weight_training": False,
    "primary_mutation": False,
}


def digest(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read_rows(path):
    return [json.loads(line) for line in Path(path).read_text(encoding="utf-8-sig").splitlines() if line.strip()]


def write_json(path, value):
    with Path(path).open("x", encoding="utf-8") as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2, allow_nan=False)
        stream.write("\n")


def write_rows(path, rows):
    with Path(path).open("x", encoding="utf-8") as stream:
        for row in rows:
            stream.write(json.dumps(row, ensure_ascii=False, allow_nan=False) + "\n")


def pinyin(text):
    from pypinyin import Style, lazy_pinyin
    syllables = lazy_pinyin(text, style=Style.NORMAL, errors=lambda value: ["?"] * len(value))
    return "".join(syllables).replace("ü", "v").replace("u:", "v")


def variants(sources):
    """All descendants remain in their source family and split, including typos."""
    result = []
    for source in sources:
        raw = source.get("raw_pinyin") or pinyin(source["target"])
        base = {**source, "raw_pinyin": raw, "family_id": source["case_id"], "variant": "original"}
        result.append(base)
        if source.get("generate_variants") is False:
            continue
        if source.get("context"):
            result.append({**base, "case_id": base["case_id"] + "-empty", "context": "", "variant": "empty-context"})
        # Preserve user-reported bytes; only synthesize a typo from a canonical spelling.
        if raw == source.get("canonical_pinyin", pinyin(source["target"])) and len(raw) > 2:
            at = int(hashlib.sha256(source["case_id"].encode()).hexdigest()[:8], 16) % len(raw)
            result.append({**base, "case_id": base["case_id"] + "-repeat", "raw_pinyin": raw[:at] + raw[at] + raw[at:],
                           "variant": "repeated-key", "mutation_offset": at})
    return result


def validate_cases(cases):
    ids, families, sentences = set(), {}, {}
    for case in cases:
        identity = case["case_id"]
        if identity in ids:
            raise ValueError("duplicate case ID: " + identity)
        ids.add(identity)
        for registry, key in ((families, case.get("family_id", identity)),
                              (sentences, case.get("sentence_sha256"))):
            if key and registry.setdefault(key, case["split"]) != case["split"]:
                raise ValueError("a source family/sentence crosses splits")
        if not HAN.fullmatch(case["target"]) or not re.fullmatch("[a-z]+", case["raw_pinyin"]):
            raise ValueError("unresolved pronunciation/target: " + identity)


def full_rank(candidates, target, raw):
    return next((index + 1 for index, candidate in enumerate(candidates)
                 if candidate["text"] == target and candidate["consumed_input_bytes"] == len(raw)), None)


def timely(row, context=False):
    if (row.get("status") != "ready" or row.get("deadline_exceeded", True)
            or row.get("incremental_deadline_steps", 1) != 0):
        return False
    if context:
        return (row.get("context_status") == "ready"
                and row.get("roundtrip_us", math.inf) + row.get("context_wait_us", math.inf) <= RECIPE["deadline_us"])
    return True


def proposed_candidates(case, row, policy):
    primary = row.get("primary", [])
    if policy.get("kind") != "selective-context" or not primary or not timely(row, context=True):
        return primary
    preview = row.get("context", [])
    if not preview:
        return primary
    winner, baseline = preview[0], primary[0]
    required = len(case["raw_pinyin"])
    if (winner["consumed_input_bytes"] != required or baseline["consumed_input_bytes"] != required
            or len(winner["text"]) < RECIPE["minimum_candidate_characters"]):
        return primary
    anchor = next((item for item in preview if item["text"] == baseline["text"]
                   and item["consumed_input_bytes"] == required), None)
    if anchor is None or not all(math.isfinite(item.get("score", math.nan)) for item in (winner, anchor)):
        return primary
    if winner["score"] - anchor["score"] < policy["margin"]:
        return primary
    return [winner] + [item for item in primary if item["text"] != winner["text"]]


def score(cases, predictions, policy=None):
    counts = Counter({"cases": 0})
    details = []
    for case in cases:
        row = predictions.get(case["case_id"], {})
        counts["cases"] += 1
        counts[row.get("status", "missing")] += 1
        counts["final_deadline_exceeded"] += int(row.get("deadline_exceeded", False))
        counts["incremental_late_cases"] += int(row.get("incremental_deadline_steps", 0) > 0)
        counts["incremental_late_steps"] += row.get("incremental_deadline_steps", 0)
        counts["context_unavailable"] += int(row.get("context_status") != "ready")
        ranks = {}
        views = {view: row.get(view, []) for view in ("primary", "reranked", "context")}
        if policy is not None:
            views["proposed"] = proposed_candidates(case, row, policy)
        for view, candidates in views.items():
            rank = full_rank(candidates, case["target"], case["raw_pinyin"])
            ranks[view] = rank
            for k in (1, 3, 64):
                hit = rank is not None and rank <= k
                counts[f"{view}_top{k}"] += int(hit)
                counts[f"{view}_timely_top{k}"] += int(hit and timely(row, view == "context"))
            if view != "primary":
                counts[f"{view}_improved"] += int(rank == 1 and ranks["primary"] != 1)
                counts[f"{view}_harmed"] += int(rank != 1 and ranks["primary"] == 1)
        category = ("unmeasured" if row.get("status") != "ready" else
                    "primary-correct" if ranks["primary"] == 1 else
                    "primary-order" if ranks["primary"] else
                    "target-only-in-comparison" if ranks["context"] or ranks["reranked"] else
                    "target-not-observed-in-wire-lists")
        counts[category] += 1
        details.append({"case_id": case["case_id"], "family_id": case.get("family_id"),
                        "target": case["target"], "raw_pinyin": case["raw_pinyin"], "context": case.get("context", ""),
                        "category": category, "ranks": ranks,
                        "top": {view: values[0]["text"] if values else None for view, values in views.items()},
                        "timely_primary": timely(row), "timely_context": timely(row, True)})
    result = dict(counts)
    for view in ("reranked", "context", "proposed"):
        result[f"{view}_net_gain"] = (counts[f"{view}_improved"] - counts[f"{view}_harmed"]) / max(1, len(cases))
        result[f"{view}_harm_fraction"] = counts[f"{view}_harmed"] / max(1, counts["primary_top1"])
    return result, details


def quality_ok(metrics):
    return (metrics["cases"] >= RECIPE["minimum_validation_families"]
            and metrics.get("ready", 0) == metrics["cases"]
            and metrics.get("primary_top1", 0) > 0
            and metrics["proposed_net_gain"] >= RECIPE["minimum_net_gain"]
            and metrics["proposed_harm_fraction"] <= RECIPE["maximum_harm_fraction"])


def select_policy(cases, predictions):
    if any(case["split"] != "validation" for case in cases):
        raise ValueError("parameter selection must never read test or diagnostic cases")
    originals = [case for case in cases if case["variant"] == "original"]
    trials = []
    for margin in RECIPE["margins"]:
        policy = {"kind": "selective-context", "margin": margin}
        metrics, _ = score(originals, predictions, policy)
        domains = {}
        for domain in sorted({case["domain"] for case in originals}):
            domains[domain], _ = score([case for case in originals if case["domain"] == domain], predictions, policy)
        no_domain_regression = all(value["proposed_net_gain"] >= 0 for value in domains.values())
        # Empty context and typing noise are safeguards, not independent validation examples.
        controls = {}
        for variant in ("empty-context", "repeated-key"):
            subset = [case for case in cases if case["variant"] == variant]
            controls[variant], _ = score(subset, predictions, policy)
        protected = all(value["proposed_net_gain"] >= 0 and value["proposed_harm_fraction"] <= RECIPE["maximum_harm_fraction"]
                        for value in controls.values())
        trials.append({"policy": policy, "metrics": metrics, "by_domain": domains, "variants": controls,
                       "qualified": quality_ok(metrics) and no_domain_regression and protected})
    qualified = [trial for trial in trials if trial["qualified"]]
    best = max(qualified, key=lambda row: (row["metrics"]["proposed_net_gain"], -row["metrics"].get("proposed_harmed", 0), row["policy"]["margin"])) if qualified else None
    return {"schema": "cnime-ranking-lab-selection-v1", "validation_passed": best is not None,
            "selected": best["policy"] if best else {"kind": "baseline"}, "trials": trials,
            "test_used_for_selection": False}


def replay(cases_path, out, host_path, probe_path, engine_path, timeout, *, incremental=True, context_preview=True, syntax_frame=None):
    out.mkdir()
    scope = "ranking-lab-" + uuid.uuid4().hex
    stdout_path, stderr_path = out / "host.stdout.log", out / "host.stderr.log"
    env = dict(os.environ)
    for name in list(env):
        if name.startswith("CNIME_"):
            del env[name]
    command = [str(host_path), "--persistent", "true", "--test-endpoint-scope", scope,
               "--engine-current", str(engine_path), "--user-data-store", str(out / "empty-user.dpapi"),
               "--accept-timeout-ms", "20000", "--io-timeout-ms", "10000"]
    if syntax_frame is not None:
        command += ["--syntax-frame-experiment", str(Path(syntax_frame).resolve())]
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    result_code, error = None, None
    with stdout_path.open("x", encoding="utf-8") as stdout, stderr_path.open("x", encoding="utf-8") as stderr:
        process = subprocess.Popen(command, stdout=stdout, stderr=stderr, env=env, creationflags=flags)
        try:
            deadline = time.monotonic() + 30
            while "ready pipe=" not in stdout_path.read_text(encoding="utf-8", errors="replace"):
                if process.poll() is not None:
                    raise RuntimeError("private Host exited; inspect host.stderr.log")
                if time.monotonic() >= deadline:
                    raise TimeoutError("private Host readiness timeout")
                time.sleep(0.05)
            # A fixed readiness grace for optional asynchronous model loading, not target warmup.
            time.sleep(2)
            with (out / "probe.stdout.log").open("x") as probe_out, (out / "probe.stderr.log").open("x") as probe_err:
                command = [str(probe_path), "--test-endpoint-scope", scope, "--batch-cases", str(cases_path),
                           "--batch-out", str(out / "predictions.jsonl"), "--context-preview", str(context_preview).lower(),
                           "--incremental", str(incremental).lower(), "--io-timeout-ms", "10000"]
                result_code = subprocess.run(command, stdout=probe_out, stderr=probe_err, timeout=timeout, creationflags=flags).returncode
        except (RuntimeError, TimeoutError, subprocess.TimeoutExpired) as exc:
            error = str(exc)
        finally:
            try:
                subprocess.run([str(host_path), "--shutdown-existing", "true", "--test-endpoint-scope", scope,
                                "--accept-timeout-ms", "3000", "--io-timeout-ms", "1000"],
                               capture_output=True, timeout=5, creationflags=flags)
            except subprocess.TimeoutExpired:
                pass
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()  # Only the private child created above, never a user process.
                process.wait()
    predictions_path = out / "predictions.jsonl"
    rows, parse_errors = [], []
    if predictions_path.exists():
        for number, line in enumerate(predictions_path.read_text(encoding="utf-8").splitlines(), 1):
            try:
                rows.append(json.loads(line))
            except json.JSONDecodeError:
                parse_errors.append(number)
    cases = read_rows(cases_path)
    ids = {case["case_id"] for case in cases}
    predictions = {row["case_id"]: row for row in rows}
    if len(predictions) != len(rows) or set(predictions) - ids:
        raise ValueError("duplicate or foreign predictions")
    expected_generation = json.loads(engine_path.read_text(encoding="utf-8-sig"))["generation_id"]
    if any(row["generation"] != expected_generation for row in rows):
        raise ValueError("prediction engine identity changed")
    metadata = {"complete": len(predictions) == len(cases) and result_code == 0 and not error and not parse_errors,
                "cases": len(cases), "observed": len(predictions), "missing": len(ids - set(predictions)),
                "probe_exit_code": result_code, "error": error, "invalid_lines": parse_errors,
                "private_endpoint": scope, "incremental": incremental,
                "context_preview_requested": context_preview, "learning_feedback_sent": False}
    if syntax_frame is not None:
        metadata["syntax_frame_sha256"] = digest(syntax_frame)
    write_json(out / "measurement.json", metadata)
    return predictions, metadata


def freeze(args, out):
    frozen = out / "frozen"
    frozen.mkdir()
    exclusions = list(args.exclude)
    # Prior test identities remain excluded even after their results have been inspected.
    exclusions += sorted((ROOT / "artifacts/language-ranking-20260915").glob("*/inputs.jsonl"))
    exclusions += sorted(args.output_root.glob("*/frozen/*/inputs.jsonl"))
    exclusions += [ROOT / "benchmarks/reported-language-ranking-20260915.jsonl", args.scenarios]
    exclusions += sorted((ROOT / "benchmarks").glob("generated-sentences-*/sentences.jsonl"))
    exclusions = sorted(set(path.resolve() for path in exclusions if path.exists()))
    old_sentences = {}
    for path in exclusions:
        for row in read_rows(path):
            if row.get("sentence_sha256"):
                old_sentences[row["sentence_sha256"]] = {"sentence_sha256": row["sentence_sha256"]}
    exclusion_rows = frozen / "excluded-sentences.jsonl"
    write_rows(exclusion_rows, old_sentences.values())
    sources = []
    for label, minimum, maximum in (("short", 3, 6), ("long", 7, 12)):
        dest = frozen / label
        command = [sys.executable, str(ROOT / "scripts/prepare-language-ranking-experiment.py"),
                   "--corpus-root", str(args.corpus_root), "--out", str(dest), "--evaluation-only",
                   "--evaluation-per-domain", str(args.per_domain), "--minimum-characters", str(minimum),
                   "--maximum-characters", str(maximum), "--exclude-sentences", str(exclusion_rows)]
        for path in exclusions:
            command += ["--exclude", str(path)]
        with (frozen / (label + ".log")).open("x", encoding="utf-8") as log:
            subprocess.run(command, check=True, stdout=log, stderr=subprocess.STDOUT)
        added = read_rows(dest / "inputs.jsonl")
        for row in added:
            row["length_group"] = label
            old_sentences[row["sentence_sha256"]] = {"sentence_sha256": row["sentence_sha256"]}
        sources += added
        if label == "short":
            exclusion_rows = frozen / "excluded-plus-short.jsonl"
            write_rows(exclusion_rows, old_sentences.values())
            exclusions.append(dest / "inputs.jsonl")
    for row in read_rows(args.scenarios):
        sources.append({**row, "split": "diagnostic", "domain": row.get("domain", "scenario"),
                        "raw_input_protected": "raw_pinyin" in row,
                        "label_status": "agent-authored-before-replay"})
    for row in read_rows(ROOT / "benchmarks/reported-language-ranking-20260915.jsonl"):
        sources.append({**row, "case_id": "history-" + row["case_id"], "split": "diagnostic",
                        "raw_input_protected": True,
                        "domain": "historical-controls", "label_status": "existing-reported-control"})
    write_rows(frozen / "source-cases.jsonl", sources)
    cases = variants(sources)
    validate_cases(cases)
    for split in ("validation", "test", "diagnostic"):
        write_rows(frozen / (split + ".jsonl"), [case for case in cases if case["split"] == split])
    write_json(frozen / "manifest.json", {
        "schema": "cnime-ranking-lab-freeze-v1", "created_at": datetime.now(timezone.utc).isoformat(),
        "sampled_before_decoding": True, "recipe": RECIPE, "pypinyin": importlib.metadata.version("pypinyin"),
        "counts": dict(Counter(case["split"] for case in cases)),
        "independent_families": dict(Counter(source["split"] for source in sources)),
        "exclusions": [{"path": str(path), "sha256": digest(path)} for path in exclusions],
        "outputs": {split: digest(frozen / (split + ".jsonl")) for split in ("validation", "test", "diagnostic")},
        "exposure": "Historical installed models may have seen local corpus. Fresh article-inspired scenarios are diagnostics, not a population estimate.",
        "labels": "Exact intended-text metric, automatically pronounced; alternate natural readings are not automatically semantic errors.",
        "source_cases_sha256": digest(frozen / "source-cases.jsonl"),
    })
    return frozen


def review_pronunciations(args, out, frozen):
    command = [str(args.pronunciation_python.resolve()), str(ROOT / "scripts/review-ranking-pronunciations.py"),
               "--source", str(frozen / "source-cases.jsonl"), "--model", str(args.pronunciation_model.resolve()),
               "--out", str(out / "pronunciation")]
    with (out / "pronunciation.log").open("x", encoding="utf-8") as log:
        subprocess.run(command, check=True, stdout=log, stderr=subprocess.STDOUT,
                       creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))


def seal_pronunciations(out, decisions_path):
    from pypinyin import pinyin as alternatives, Style
    if any((out / split).exists() for split in ("validation", "test", "diagnostic")):
        raise ValueError("cannot change labels after decoding has started")
    frozen, review = out / "frozen", out / "pronunciation"
    parent = json.loads((frozen / "manifest.json").read_text(encoding="utf-8"))
    manifest = json.loads((review / "manifest.json").read_text(encoding="utf-8"))
    if (digest(frozen / "source-cases.jsonl") != parent["source_cases_sha256"]
            or manifest["source_sha256"] != parent["source_cases_sha256"]
            or digest(review / "proposals.jsonl") != manifest["proposals_sha256"]):
        raise ValueError("pronunciation source/outputs changed")
    decision_rows = read_rows(decisions_path) if decisions_path else []
    decisions = {row["case_id"]: row for row in decision_rows}
    if len(decisions) != len(decision_rows):
        raise ValueError("duplicate pronunciation decisions")
    proposals = read_rows(review / "proposals.jsonl")
    if set(decisions) - {row["case_id"] for row in proposals}:
        raise ValueError("foreign pronunciation decisions")
    pending = [row["case_id"] for row in proposals if row["pronunciation_status"] == "needs-review" and row["case_id"] not in decisions]
    if pending:
        print(json.dumps({"pronunciation_review_pending": len(pending), "review_queue": str(review / "review-queue.jsonl"),
                          "note": "No input-method predictions have been read. Agent may supply bound decisions and resume."}), flush=True)
        return None
    sources = []
    for row in proposals:
        chosen = row["dictionary_pinyin"]
        if row["case_id"] in decisions:
            decision = decisions[row["case_id"]]
            if decision["label_identity"] != row["label_identity"] or not decision.get("reason"):
                raise ValueError("decision lacks matching source identity or reasoning")
            chosen = decision["pinyin"].split()
            if len(chosen) != len(row["target"]):
                raise ValueError("decision is not aligned to source characters")
            for char, reading in zip(row["target"], chosen):
                allowed = {value.replace("ü", "v").replace("u:", "v") for value in alternatives(char, style=Style.NORMAL, heteronym=True)[0]}
                allowed |= {"en" if value == "n" else "eng" if value == "ng" else value for value in allowed}
                if reading not in allowed:
                    raise ValueError("decision uses an unsupported character reading")
        canonical = "".join(chosen)
        sources.append({**row, "pinyin_original": row.get("pinyin"), "raw_pinyin_original": row.get("raw_pinyin"),
                        "pinyin": " ".join(chosen), "canonical_pinyin": canonical,
                        "raw_pinyin": row["raw_pinyin"] if row.get("raw_input_protected") else canonical,
                        "label_status": "agent-reviewed-before-replay" if row["case_id"] in decisions else "cross-checked-before-replay"})
    cases = variants(sources)
    validate_cases(cases)
    dest = out / "reviewed"
    dest.mkdir()
    for split in ("validation", "test", "diagnostic"):
        write_rows(dest / (split + ".jsonl"), [case for case in cases if case["split"] == split])
    write_rows(dest / "decisions.jsonl", decision_rows)
    write_json(dest / "manifest.json", {"parent_manifest_sha256": digest(frozen / "manifest.json"),
               "review_manifest_sha256": digest(review / "manifest.json"),
               "decisions_sha256": digest(dest / "decisions.jsonl"), "labels_frozen_before_replay": True,
               "raw_reported_inputs_preserved": True,
               "counts": dict(Counter(row["label_status"] for row in sources)),
               "outputs": {split: digest(dest / (split + ".jsonl")) for split in ("validation", "test", "diagnostic")}})
    return dest


def markdown(report, details):
    lines = ["# 输入法自动排序实验", "", f"版本：`{report['engine_generation']}`", "",
             "真实主列、重排列和上下文列分别测量；建议策略仅为离线模拟，尚未改变输入法。", "",
             "| 范围（原始样本） | 样本 | 主列首选 | 上下文首选 | 上下文纠正/误改 | 建议策略首选 |",
             "|---|---:|---:|---:|---:|---:|"]
    for split, value in report["scores"].items():
        m = value["original"]
        lines.append(f"| {split} | {m['cases']} | {m.get('primary_top1', 0)} | {m.get('context_top1', 0)} | {m.get('context_improved', 0)}/{m.get('context_harmed', 0)} | {m.get('proposed_top1', 0)} |")
    lines += ["", f"验证集自动选择：`{report['selection']['selected']}`。", "",
              f"完整测量：{report['measurement_complete']}；允许进入主列集成实验：{report['eligible_for_runtime_trial']}。", "",
              "阻断项：" + "；".join(report["blockers"] or ["无离线阻断，仍需实际主列与安装验收"]), "",
              "## 阅读范围", "", "测试集在参数封存后回放一次。空前文和重复键是配对对照，不计为独立样本；历史训练暴露已声明。",
              "拼音由整句词组读音与G2PW交叉检查，分歧在回放前由助手复核；报告例原始字节保留。自动匹配衡量原文复现，不等同于人工语义准确率。超时、未返回与未召回保留在分母。",
              "上下文及时性采用解码往返加模型查询等待的保守观测时间，不冒充纯模型推理耗时。",
              "逐键回放覆盖解码与IPC；实际TSF窗口、选词上屏、连续会话纠错仍需另外的界面验收。", "",
              "## 新闻与报告例", "", "新闻对话为根据标明来源编写的输入场景，不是新闻原文或输入法自行生成的回答。", "",
              "| 目标 | 原始拼音 | 主列首选 | 上下文首选 | 目标主列名次 |", "|---|---|---|---|---:|"]
    for detail in details:
        if detail["split"] == "diagnostic" and detail["variant"] == "original":
            lines.append(f"| {detail['target']} | {detail['raw_pinyin']} | {detail['top']['primary']} | {detail['top']['context']} | {detail['ranks']['primary'] or '未出现'} |")
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus-root", type=Path, default=ROOT / "data-local/datasets/general-train-tokenized/653EB1870C888FBC9806A106A2D7E6B0DC5753D05892DFE270727964100FD906/files")
    parser.add_argument("--engine", type=Path, default=Path("C:/Program Files/MaNongIme/engine-current.json"))
    parser.add_argument("--host", type=Path)
    parser.add_argument("--probe", type=Path, default=ROOT / "target/release/cnime-decode-ipc-probe.exe")
    parser.add_argument("--scenarios", type=Path, default=ROOT / "benchmarks/ranking-lab-scenarios-20260925.jsonl")
    parser.add_argument("--output-root", type=Path, default=ROOT / "artifacts/ranking-lab")
    parser.add_argument("--exclude", type=Path, action="append", default=[])
    parser.add_argument("--per-domain", type=int, default=40, help="Per split and length group; 40 yields 400 independent cases per split")
    parser.add_argument("--phase-timeout", type=int, default=1800)
    parser.add_argument("--prepare-only", action="store_true", help="Freeze text and cross-check pronunciations without any decoding")
    parser.add_argument("--resume-prepared", type=Path, help="Resume a prepared run before any predictions exist")
    parser.add_argument("--label-decisions", type=Path, help="Source-bound blind pronunciation decisions")
    parser.add_argument("--pronunciation-python", type=Path, default=Path(sys.executable))
    parser.add_argument("--pronunciation-model", type=Path, default=ROOT / "data-local/models/g2pw-lexicon-helper/3DD43701BE95A28A302179D661BAC82F22A5C3439A8C04754467E908D1C7F51A/files")
    args = parser.parse_args()
    if args.per_domain < 1 or args.phase_timeout < 1:
        parser.error("positive sampling size and timeout required")
    for name in ("engine", "probe", "scenarios", "corpus_root", "output_root"):
        setattr(args, name, getattr(args, name).resolve())
    engine = json.loads(args.engine.read_text(encoding="utf-8-sig"))
    host = (args.host or args.engine.parent / engine["version_directory"] / "model-runtime/ime-host-windows.exe").resolve()
    identities = {"host": (host, digest(host)), "probe": (args.probe, digest(args.probe)), "engine": (args.engine, digest(args.engine)),
                  "runner": (Path(__file__).resolve(), digest(__file__))}
    for name in ("ranking_lab_recovery.py", "review-ranking-pronunciations.py", "prepare-language-ranking-experiment.py"):
        path = ROOT / "scripts" / name
        identities[name] = (path, digest(path))
    out = args.resume_prepared.resolve() if args.resume_prepared else args.output_root / (datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ") + "-" + uuid.uuid4().hex[:8])
    print("run=" + str(out), flush=True)
    if args.resume_prepared:
        saved = json.loads((out / "runtime.json").read_text(encoding="utf-8"))
        if any(str(path) != saved[key]["path"] or sha != saved[key]["sha256"] for key, (path, sha) in identities.items()):
            raise ValueError("prepared run runtime/runner differs from resume")
        if json.loads((out / "recipe.json").read_text(encoding="utf-8")) != RECIPE:
            raise ValueError("prepared recipe differs from resume")
    else:
        out.mkdir(parents=True, exist_ok=False)
        write_json(out / "recipe.json", RECIPE)
        write_json(out / "runtime.json", {key: {"path": str(path), "sha256": sha} for key, (path, sha) in identities.items()})
        frozen = freeze(args, out)
        print("phase=pronunciation-review", flush=True)
        review_pronunciations(args, out, frozen)
    if args.prepare_only:
        print("prepared=" + str(out / "pronunciation/review-queue.jsonl"), flush=True)
        return 0
    frozen = seal_pronunciations(out, args.label_decisions)
    if frozen is None:
        return 3
    frozen_hashes = {path: digest(path) for path in frozen.glob("*.json*")}
    measurements, scores, all_details = {}, {}, []
    selection = None
    selection_sha = None
    for split in ("validation", "test", "diagnostic"):
        if any(digest(path) != sha for path, sha in frozen_hashes.items()):
            raise ValueError("frozen data changed")
        if selection_sha and digest(out / "selection.json") != selection_sha:
            raise ValueError("sealed selection changed")
        if any(digest(path) != sha for path, sha in identities.values()):
            raise ValueError("runtime or runner changed")
        print("replay=" + split, flush=True)
        cases_path = frozen / (split + ".jsonl")
        cases = read_rows(cases_path)
        predictions, measurements[split] = replay(cases_path, out / split, host, args.probe, args.engine, args.phase_timeout)
        if not measurements[split]["complete"]:
            from ranking_lab_recovery import finish_phase
            predictions, measurements[split] = finish_phase(sys.modules[__name__], cases_path, out / split,
                                                            host, args.probe, args.engine, args.phase_timeout)
        if split == "validation":
            selection = select_policy(cases, predictions)
            if not measurements[split]["complete"]:
                selection["validation_passed"], selection["selected"] = False, {"kind": "baseline"}
            selection["validation_cases_sha256"] = digest(cases_path)
            selection["validation_predictions_sha256"] = digest(out / split / "predictions.jsonl") if (out / split / "predictions.jsonl").exists() else None
            write_json(out / "selection.json", selection)
            selection_sha = digest(out / "selection.json")
        scores[split] = {}
        for variant in ("original", "empty-context", "repeated-key"):
            subset = [case for case in cases if case["variant"] == variant]
            scores[split][variant], details = score(subset, predictions, selection["selected"])
            all_details += [{**detail, "split": split, "variant": variant} for detail in details]
    unchanged = all(digest(path) == sha for path, sha in identities.values())
    complete = all(item["complete"] for item in measurements.values())
    test_passed = quality_ok(scores["test"]["original"])
    no_control_harm = all(scores[split][variant].get("proposed_harmed", 0) == 0
                          for split, variant in (("diagnostic", "original"), ("test", "empty-context"), ("test", "repeated-key")))
    required_ranks = {case["case_id"]: case["maximum_rank"] for case in read_rows(frozen / "diagnostic.jsonl")
                      if case["variant"] == "original" and "maximum_rank" in case}
    reported_goals_passed = all((row["ranks"]["proposed"] or math.inf) <= required_ranks[row["case_id"]]
                               for row in all_details if row["case_id"] in required_ranks)
    latency_passed = all(item.get("ready", 0) == item["cases"] and not item.get("final_deadline_exceeded", 0)
                         and not item.get("incremental_late_steps", 0) for group in scores.values() for item in group.values())
    blockers = [label for passed, label in (
        (complete, "测量不完整"), (unchanged, "运行期间文件发生改变"),
        (selection["validation_passed"], "验证集无合格接管策略"), (test_passed, "独立测试未达到净提升与误改门槛"),
        (reported_goals_passed, "报告原例或声明的候选名次要求未通过"),
        (no_control_harm, "保护例或输入变体出现误改"), (latency_passed, "存在45毫秒超限或不可用请求")) if not passed]
    report = {"schema": "cnime-ranking-lab-report-v1", "engine_generation": engine["generation_id"],
              "measurement_complete": complete, "runtime_unchanged": unchanged, "measurements": measurements,
              "selection": {key: value for key, value in selection.items() if key != "trials"}, "scores": scores,
              "eligible_for_runtime_trial": not blockers, "blockers": blockers, "system_modified": False,
              "model_weights_trained": False, "primary_auto_rerank_enabled": False,
              "reported_goals_passed": reported_goals_passed,
              "interpretation": "Exact intended-text reconstruction; paired variants are not independent samples; offline promotion simulation only"}
    write_json(out / "report.json", report)
    write_rows(out / "case-review.jsonl", all_details)
    write_rows(out / "failure-queue.jsonl", [row for row in all_details if row["category"] != "primary-correct" or not row["timely_primary"]])
    (out / "report.md").write_text(markdown(report, all_details), encoding="utf-8")
    print(json.dumps({"report": str(out / "report.md"), "measurement_complete": complete,
                      "eligible_for_runtime_trial": not blockers, "blockers": blockers}, ensure_ascii=False), flush=True)
    return 0 if not blockers else 2


if __name__ == "__main__":
    raise SystemExit(main())
