"""Freeze lyrics cases, replay an isolated Host and compare primary-column results.

All replays use a private test endpoint and an empty user store; no learning feedback is sent.
Parameter selection must only read validation bundles; test bundles are replayed once at the end.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import random
import re
import subprocess
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
HAN = re.compile(r"[㐀-䶿一-鿿]+")
SEED = "cnime-lyrics-cases-20261001-v1"


def digest(path: Path) -> str:
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read_rows(path: Path):
    return [json.loads(line) for line in Path(path).read_text(encoding="utf-8-sig").splitlines() if line.strip()]


def write_rows(path: Path, rows):
    with Path(path).open("x", encoding="utf-8") as stream:
        for row in rows:
            stream.write(json.dumps(row, ensure_ascii=False) + "\n")


def raw_pinyin(text: str) -> str | None:
    from pypinyin import Style, lazy_pinyin
    syllables = lazy_pinyin(text, style=Style.NORMAL, errors=lambda value: ["?"] * len(value))
    raw = "".join(syllables).replace("ü", "v").replace("u:", "v")
    return raw if re.fullmatch("[a-z]+", raw) else None


def freeze_lyrics(args):
    """Sample one target span per chosen held-out line; its context is the previous line(s)."""
    dataset = Path(args.lyrics_dataset)
    manifest = json.loads((dataset / "manifest.json").read_text(encoding="utf-8"))
    training = set()
    with (dataset / "files" / "train.lines.txt").open(encoding="utf-8") as source:
        for line in source:
            training.add("".join(line.split()))
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=False)
    summary = {}
    for split in ("validation", "test"):
        lines = (dataset / "files" / f"{split}.lines.txt").read_text(encoding="utf-8").splitlines()
        rng = random.Random(f"{SEED}|{split}")
        order = list(range(1, len(lines)))
        rng.shuffle(order)
        rows, audit = [], Counter()
        for index in order:
            if len(rows) == args.per_split:
                break
            line = lines[index]
            if "".join(line.split()) in training:
                audit["training_duplicate"] += 1
                continue
            phrases = [phrase for phrase in line.split() if HAN.fullmatch(phrase)]
            eligible = [i for i, phrase in enumerate(phrases) if 4 <= len(phrase) <= 12]
            if not eligible:
                audit["no_eligible_phrase"] += 1
                continue
            chosen = eligible[rng.randrange(len(eligible))]
            target = phrases[chosen]
            pinyin = raw_pinyin(target)
            if pinyin is None:
                audit["unresolved_pronunciation"] += 1
                continue
            previous = lines[index - 1].split()
            context = "".join(previous[-2:] + phrases[:chosen])[-24:]
            identity = hashlib.sha256(f"{SEED}|{split}|{index}|{target}".encode()).hexdigest()[:24]
            rows.append({"case_id": f"lyrics-{identity}", "split": split, "domain": "lyrics", "context": context,
                         "target": target, "raw_pinyin": pinyin, "source_kind": "lyrics-heldout-song",
                         "label_status": "automatic-pypinyin-not-candidate-corrected"})
        write_rows(out / f"{split}.jsonl", rows)
        summary[split] = {"cases": len(rows), "audit": dict(audit), "sha256": digest(out / f"{split}.jsonl")}
    (out / "manifest.json").write_text(json.dumps({
        "schema": "cnime-lyrics-language-cases-v1", "seed": SEED, "dataset_content_id": manifest["content_id"],
        "dataset_files": manifest["files"], "selection": "random held-out song lines; one 4-12 character phrase;"
        " previous-line context; exact training-line duplicates removed", "splits": summary,
        "test_selects_parameters": False}, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(summary, ensure_ascii=False))


def freeze_starts(args):
    """Validation-only sentence starts with no editor context (general corpus and lyrics)."""
    import importlib.util
    spec = importlib.util.spec_from_file_location("language_freeze", ROOT / "scripts/prepare-language-ranking-experiment.py")
    freeze = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(freeze)
    used = set()
    for path in args.exclude_sentences:
        for row in read_rows(Path(path)):
            if row.get("sentence_sha256"):
                used.add(row["sentence_sha256"])
    rng = random.Random(SEED + "|starts")
    general = []
    with Path(args.corpus).open(encoding="utf-8") as source:
        for line in source:
            tokens = line.split()
            text = "".join(tokens)
            split, _ = freeze.split_for(text)
            if split != "validation" or hashlib.sha256(text.encode()).hexdigest() in used:
                continue
            chosen = []
            for token in tokens:
                if not HAN.fullmatch(token) or sum(map(len, chosen)) + len(token) > 12:
                    break
                chosen.append(token)
            target = "".join(chosen)
            if 6 <= len(target) <= 12:
                general.append(target)
    rng.shuffle(general)
    rows = []
    for target in dict.fromkeys(general):
        pinyin = raw_pinyin(target)
        if pinyin:
            identity = hashlib.sha256(f"{SEED}|start|{target}".encode()).hexdigest()[:24]
            rows.append({"case_id": f"start-{identity}", "split": "validation", "domain": "general-start",
                         "context": "", "target": target, "raw_pinyin": pinyin, "source_kind": "general-validation-sentence-start",
                         "label_status": "automatic-pypinyin-not-candidate-corrected"})
        if len(rows) == args.general:
            break
    dataset = Path(args.lyrics_dataset)
    training = {"".join(line.split()) for line in (dataset / "files/train.lines.txt").read_text(encoding="utf-8").splitlines()}
    lines = (dataset / "files/validation.lines.txt").read_text(encoding="utf-8").splitlines()
    order = list(range(len(lines)))
    rng.shuffle(order)
    lyric_rows = 0
    for index in order:
        if lyric_rows == args.lyrics:
            break
        line = lines[index]
        phrases = line.split()
        if not phrases or "".join(phrases) in training or not HAN.fullmatch(phrases[0]) or not 4 <= len(phrases[0]) <= 12:
            continue
        pinyin = raw_pinyin(phrases[0])
        if pinyin is None:
            continue
        identity = hashlib.sha256(f"{SEED}|lyric-start|{index}".encode()).hexdigest()[:24]
        rows.append({"case_id": f"lyric-start-{identity}", "split": "validation", "domain": "lyrics-start", "context": "",
                     "target": phrases[0], "raw_pinyin": pinyin, "source_kind": "lyrics-heldout-line-start",
                     "label_status": "automatic-pypinyin-not-candidate-corrected"})
        lyric_rows += 1
    out = Path(args.out)
    write_rows(out, rows)
    print(json.dumps({"cases": len(rows), "general": len(rows) - lyric_rows, "lyrics": lyric_rows, "sha256": digest(out)}))


def replay(args):
    engine = Path(args.engine).resolve()
    cases = Path(args.cases).resolve()
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=False)
    host = Path(args.host).resolve()
    probe = (ROOT / "target/release/cnime-decode-ipc-probe.exe").resolve()
    scope = "language-lab-" + uuid.uuid4().hex
    env = {key: value for key, value in os.environ.items() if not key.startswith("CNIME_")}
    if args.trace:
        env["CNIME_TRACE_LANGUAGE_DECISION"] = "1"
    if args.trace_boundaries:
        env["CNIME_TRACE_BOUNDARIES"] = "1"
    command = [str(host), "--persistent", "true", "--test-endpoint-scope", scope, "--engine-current", str(engine),
               "--user-data-store", str(out / "empty-user.dpapi"), "--accept-timeout-ms", "20000",
               "--io-timeout-ms", "10000"]
    if args.model:
        command += ["--primary-language-experiment", str(Path(args.model).resolve())]
    if args.parameters:
        command += ["--language-decision-experiment", str(Path(args.parameters).resolve())]
    if args.neural:
        command += ["--primary-neural-experiment", str(Path(args.neural).resolve())]
    if getattr(args, "p2c", None):
        command += ["--primary-p2c-experiment", str(Path(args.p2c).resolve())]
    if getattr(args, "phrase_plausibility", None):
        command += ["--phrase-plausibility-experiment", str(Path(args.phrase_plausibility).resolve())]
    if args.enhanced_model:
        env["CNIME_TEST_ENHANCED_MODEL"] = "1"
    for switch in args.test_switch:
        if not switch.startswith("CNIME_TEST_"):
            raise SystemExit(f"--test-switch takes a CNIME_TEST_* variable, not {switch}")
        name, _, value = switch.partition("=")
        env[name] = value or "1"
    if args.neural_threads:
        command += ["--primary-neural-threads", str(args.neural_threads)]
    if args.input_config:
        command += ["--input-config", str(Path(args.input_config).resolve())]
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    started = time.monotonic()
    code, error = None, None
    with (out / "host.stdout.log").open("x", encoding="utf-8") as stdout, \
            (out / "host.stderr.log").open("x", encoding="utf-8") as stderr:
        process = subprocess.Popen(command, stdout=stdout, stderr=stderr, env=env, creationflags=flags)
        if args.affinity:
            # Latency studies on hybrid CPUs: pin the private Host to a set of logical processors.
            import ctypes
            if not ctypes.windll.kernel32.SetProcessAffinityMask(int(process._handle), int(args.affinity, 16)):
                raise OSError("SetProcessAffinityMask failed")
        try:
            deadline = time.monotonic() + 60
            while "ready pipe=" not in (out / "host.stdout.log").read_text(encoding="utf-8", errors="replace"):
                if process.poll() is not None:
                    raise RuntimeError("private Host exited; inspect host.stderr.log")
                if time.monotonic() >= deadline:
                    raise TimeoutError("private Host readiness timeout")
                time.sleep(0.05)
            time.sleep(2)
            with (out / "probe.stdout.log").open("x") as probe_out, (out / "probe.stderr.log").open("x") as probe_err:
                code = subprocess.run([str(probe), "--test-endpoint-scope", scope, "--batch-cases", str(cases),
                                       "--batch-out", str(out / "predictions.jsonl"), "--context-preview", "false",
                                       "--incremental", str(args.incremental).lower(), "--io-timeout-ms", "10000"],
                                      stdout=probe_out, stderr=probe_err, timeout=args.timeout,
                                      creationflags=flags).returncode
        except (RuntimeError, TimeoutError, subprocess.TimeoutExpired) as exc:
            error = str(exc)
        finally:
            subprocess.run([str(host), "--shutdown-existing", "true", "--test-endpoint-scope", scope,
                            "--accept-timeout-ms", "3000", "--io-timeout-ms", "1000"],
                           capture_output=True, timeout=10, creationflags=flags)
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()  # Only the private child started above.
                process.wait()
    rows = read_rows(out / "predictions.jsonl") if (out / "predictions.jsonl").exists() else []
    expected = {row["case_id"] for row in read_rows(cases)}
    measurement = {"complete": code == 0 and not error and {row["case_id"] for row in rows} == expected,
                   "cases": len(expected), "observed": len(rows), "probe_exit_code": code, "error": error,
                   "incremental": args.incremental, "seconds": round(time.monotonic() - started, 1),
                   "host_sha256": digest(host), "cases_sha256": digest(cases),
                   "model_sha256": digest(Path(args.model)) if args.model else None,
                   "parameters": json.loads(Path(args.parameters).read_text(encoding="utf-8")) if args.parameters else None,
                   "neural": str(Path(args.neural).resolve()) if args.neural else None,
                   "p2c": str(Path(args.p2c).resolve()) if getattr(args, "p2c", None) else None,
                   "private_endpoint": scope, "learning_feedback_sent": False}
    (out / "measurement.json").write_text(json.dumps(measurement, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({key: measurement[key] for key in ("complete", "cases", "observed", "seconds", "error")}))


def full_rank(candidates, target, raw):
    return next((index + 1 for index, candidate in enumerate(candidates)
                 if candidate["text"] == target and candidate["consumed_input_bytes"] == len(raw)), None)


def compare(args):
    cases = read_rows(Path(args.cases))
    before = {row["case_id"]: row for row in read_rows(Path(args.before) / "predictions.jsonl")}
    after = {row["case_id"]: row for row in read_rows(Path(args.after) / "predictions.jsonl")}
    metrics = {label: Counter() for label in ("before", "after")}
    gains, losses, changed, lost_complete, by_domain = {1: [], 3: []}, {1: [], 3: []}, [], [], {}
    for case in cases:
        a, b = before.get(case["case_id"], {}), after.get(case["case_id"], {})
        ranks = [full_rank(row.get("primary", []), case["target"], case["raw_pinyin"]) or 999 for row in (a, b)]
        domain = case.get("domain") or case.get("source_group") or "all"
        bucket = by_domain.setdefault(domain, Counter())
        bucket["cases"] += 1
        for k in (1, 3):
            metrics["before"][f"top{k}"] += ranks[0] <= k
            metrics["after"][f"top{k}"] += ranks[1] <= k
            bucket[f"before_top{k}"] += ranks[0] <= k
            bucket[f"after_top{k}"] += ranks[1] <= k
            if ranks[0] <= k < ranks[1]:
                losses[k].append({"case_id": case["case_id"], "target": case["target"], "context": case.get("context", ""),
                                  "before": [c["text"] for c in a.get("primary", [])[:3]],
                                  "after": [c["text"] for c in b.get("primary", [])[:3]]})
            if ranks[1] <= k < ranks[0]:
                gains[k].append(case["case_id"])
        if a.get("primary") != b.get("primary"):
            changed.append(case["case_id"])
        full = len(case["raw_pinyin"])
        old = {c["text"] for c in a.get("primary", []) if c["consumed_input_bytes"] == full}
        new = {c["text"] for c in b.get("primary", []) if c["consumed_input_bytes"] == full}
        if old - new:
            lost_complete.append({"case_id": case["case_id"], "missing": sorted(old - new)})
    times = {label: sorted(row.get("engine_elapsed_us") or 0 for row in rows.values())
             for label, rows in (("before", before), ("after", after))}
    for label, values in times.items():
        if values:
            metrics[label]["p95_us"] = values[int((len(values) - 1) * 0.95)]
    result = {"cases": len(cases), "metrics": {label: dict(value) for label, value in metrics.items()},
              "gains": {str(k): len(v) for k, v in gains.items()}, "losses": {str(k): len(v) for k, v in losses.items()},
              "loss_details": {str(k): v for k, v in losses.items()}, "primary_changed": len(changed),
              "lost_complete_candidates": len(lost_complete), "lost_complete_details": lost_complete[:50],
              "by_domain": {domain: dict(value) for domain, value in by_domain.items()},
              "before": str(Path(args.before).resolve()), "after": str(Path(args.after).resolve()),
              "cases_sha256": digest(Path(args.cases))}
    if args.out:
        Path(args.out).write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({key: result[key] for key in ("cases", "metrics", "gains", "losses", "primary_changed",
                                                   "lost_complete_candidates")}, ensure_ascii=False))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    lyrics = commands.add_parser("freeze-lyrics")
    lyrics.add_argument("--lyrics-dataset", required=True)
    lyrics.add_argument("--out", required=True)
    lyrics.add_argument("--per-split", type=int, default=400)
    starts = commands.add_parser("freeze-starts")
    starts.add_argument("--corpus", required=True)
    starts.add_argument("--lyrics-dataset", required=True)
    starts.add_argument("--exclude-sentences", action="append", default=[])
    starts.add_argument("--out", required=True)
    starts.add_argument("--general", type=int, default=400)
    starts.add_argument("--lyrics", type=int, default=200)
    run = commands.add_parser("replay")
    run.add_argument("--engine", required=True)
    run.add_argument("--host", required=True)
    run.add_argument("--cases", required=True)
    run.add_argument("--out", required=True)
    run.add_argument("--model")
    run.add_argument("--parameters")
    run.add_argument("--neural", help="directory with primary-neural.onnx and primary-neural-vocab.json")
    run.add_argument("--p2c", help="directory with primary-p2c.onnx and primary-p2c-vocab.json (docs/112)")
    run.add_argument("--phrase-plausibility", help="path to phrase-plausibility.onnx (docs/164)")
    run.add_argument("--enhanced-model", action="store_true",
                     help="use the generation's neural model regardless of the user preference (test endpoint only)")
    run.add_argument("--input-config", help="user input configuration (preferences) for the private Host")
    run.add_argument("--neural-threads", type=int, choices=[1, 2], help="neural model threads (default 2)")
    run.add_argument("--affinity", help="hexadecimal logical-processor mask for the private Host (latency studies)")
    run.add_argument("--trace", action="store_true")
    run.add_argument("--trace-boundaries", action="store_true", help="candidate stage trace (CNIME_TRACE_BOUNDARIES)")
    run.add_argument("--incremental", action="store_true")
    run.add_argument("--test-switch", action="append", default=[],
                     help="CNIME_TEST_* variable for the private Host, NAME or NAME=VALUE (1 without a value; "
                          "ablations on the test endpoint)")
    run.add_argument("--timeout", type=int, default=3600)
    diff = commands.add_parser("compare")
    diff.add_argument("--cases", required=True)
    diff.add_argument("--before", required=True)
    diff.add_argument("--after", required=True)
    diff.add_argument("--out")
    args = parser.parse_args()
    {"freeze-lyrics": freeze_lyrics, "freeze-starts": freeze_starts, "replay": replay,
     "compare": compare}[args.command](args)


if __name__ == "__main__":
    main()
