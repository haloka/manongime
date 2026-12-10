"""Freeze novel clauses before decoding and score exact, visible Top-3 coverage.

No candidate-dependent sampling, target injection, feedback learning or live IME use.
All source excerpts and predictions stay in the caller's local artifact directory.
"""
from __future__ import annotations

import argparse
import collections
import csv
import hashlib
import heapq
import json
import math
import re
import subprocess
import time
import uuid
from pathlib import Path

HAN = re.compile(r"[\u3400-\u4dbf\u4e00-\u9fff]+")
CHAPTER = re.compile(r"^\s*(第.{1,20}[章节卷回部]|作者[：:]|书名[：:]|内容简介)")
SEED = "cnime-novel-long-sentence-20260908-v1"


def digest(path):
    h = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def write_json(path, value):
    with Path(path).open("x", encoding="utf-8") as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2)
        stream.write("\n")


def read_cases(path):
    with Path(path).open(encoding="utf-8-sig") as stream:
        return [json.loads(line) for line in stream if line.strip()]


def length_group(n):
    return "7-10" if n <= 10 else "11-16" if n <= 16 else "17+"


def freeze(args):
    from pypinyin import Style, lazy_pinyin
    import importlib.metadata

    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    source = json.loads(args.source_manifest.read_text(encoding="utf-8-sig"))
    files = sorted(source["files"], key=lambda row: hashlib.sha256(
        (SEED + row["sha256"]).encode()).hexdigest())
    if len(files) < 4 or args.count < 2000:
        raise ValueError("need at least four books and 2000 clauses per split")
    # Book-disjoint for this calibration. Historical model exposure is declared below.
    acceptance_books = max(2, len(files) // 3)
    pools = {"acceptance": files[:acceptance_books], "calibration": files[acceptance_books:]}
    encodings = {}
    if args.audit:
        with args.audit.open(encoding="utf-8-sig", newline="") as stream:
            encodings = {row["sha256"]: row["encoding"] for row in csv.DictReader(stream, delimiter="\t")}
    seen = set()
    manifests = []
    outputs = {}
    for split, books in pools.items():
        selected = []
        for book_index, book in enumerate(books):
            quota = args.count // len(books) + (book_index < args.count % len(books))
            path = args.source_manifest.parent / book["path"]
            if digest(path) != book["sha256"].lower():
                raise ValueError(f"source hash mismatch: {path.name}")
            encoding = encodings.get(book["sha256"].lower())
            if not encoding:
                try:
                    path.read_text(encoding="utf-8-sig")
                    encoding = "utf-8-sig"
                except UnicodeDecodeError:
                    encoding = "gb18030"
            heap = []
            eligible = 0
            previous = ""
            with path.open(encoding=encoding, errors="strict") as stream:
                for line_no, raw_line in enumerate(stream, 1):
                    line = raw_line.strip()
                    if not line or CHAPTER.match(line):
                        previous = ""
                        continue
                    for match in HAN.finditer(line):
                        target = match.group()
                        if len(target) < 7:
                            continue
                        eligible += 1
                        key = hashlib.sha256((SEED + book["sha256"] + ":" + str(line_no)
                                              + ":" + str(match.start()) + ":" + target).encode()).hexdigest()
                        rank = int(key, 16)
                        if len(heap) >= quota * 3 and rank >= -heap[0][0]:
                            continue
                        row = {"case_id": key[:24], "split": split, "book_id": book["sha256"],
                               "source_line": line_no, "source_offset": match.start(),
                               "target": target, "context": (previous + line[:match.start()])[-128:],
                               "han_chars": len(target), "length_group": length_group(len(target))}
                        item = (-rank, key, row)
                        if len(heap) < quota * 3:
                            heapq.heappush(heap, item)
                        else:
                            heapq.heapreplace(heap, item)
                    previous = (previous + line + "\n")[-128:]
            added = 0
            for _, _, row in sorted(heap, reverse=True):
                if row["target"] in seen:
                    continue
                seen.add(row["target"])
                syllables = lazy_pinyin(row["target"], style=Style.NORMAL, errors=lambda s: ["?"] * len(s))
                syllables = [s.replace("ü", "v").replace("u:", "v") for s in syllables]
                row["pinyin"] = " ".join(syllables)
                row["raw_pinyin"] = "".join(syllables)
                row["label_status"] = "automatic" if len(syllables) == len(row["target"]) and re.fullmatch("[a-z]+", row["raw_pinyin"]) else "unresolved"
                row["over_decode_limit"] = len(row["raw_pinyin"]) > 64
                row["over_model_syllable_limit"] = len(syllables) > 16
                selected.append(row)
                added += 1
                if added == quota:
                    break
            if added != quota:
                raise ValueError(f"insufficient deduplicated clauses: {path.name}")
            manifests.append({**book, "split": split, "encoding": encoding,
                              "eligible_clauses": eligible, "sampled": added})
            print(f"frozen {split} books={book_index+1}/{len(books)} cases={len(selected)}", flush=True)
        output = out / f"{split}.jsonl"
        with output.open("x", encoding="utf-8") as stream:
            for row in selected:
                stream.write(json.dumps(row, ensure_ascii=False) + "\n")
        outputs[split] = {"file": output.name, "sha256": digest(output), "count": len(selected),
                          "lengths": dict(collections.Counter(row["length_group"] for row in selected)),
                          "over_decode_limit": sum(row["over_decode_limit"] for row in selected),
                          "unresolved_labels": sum(row["label_status"] != "automatic" for row in selected)}
    write_json(out / "manifest.json", {"schema": "cnime-novel-long-sentence-frozen-v1", "seed": SEED,
        "minimum_han_chars": 7, "maximum_han_chars": None, "top3_threshold": 0.95,
        "sampling": "source-hash verified; book-balanced bottom-hash sampling; complete contiguous Han clauses; no candidate filtering",
        "split_isolation": "book-disjoint; globally deduplicated target strings",
        "historical_model_exposure": "All 46 source books were used by existing models. This is a holdout for NEW calibration, not unseen-book model generalization.",
        "pinyin_labeler": f"pypinyin {importlib.metadata.version('pypinyin')} phrase-aware, automatic labels; polyphone review remains separate",
        "source_manifest": str(args.source_manifest.resolve()), "source_manifest_sha256": digest(args.source_manifest),
        "files": manifests, "outputs": outputs})
    print(json.dumps(outputs, ensure_ascii=False), flush=True)


def rank(candidates, target, input_bytes, k):
    # Take the actual visible positions first. Do not remove partials before Top-3.
    return next((i + 1 for i, c in enumerate(candidates[:k]) if c["text"] == target
                 and c["consumed_input_bytes"] == input_bytes), None)


def summarize(cases, rows):
    by_id = {row["case_id"]: row for row in rows}
    if len(by_id) != len(rows):
        raise ValueError("duplicate prediction case IDs")
    counts = collections.Counter()
    lengths = collections.defaultdict(collections.Counter)
    failures = []
    for case in cases:
        row = by_id.get(case["case_id"], {})
        ready = row.get("status") == "ready"
        within = ready and not row.get("deadline_exceeded", True)
        group = lengths[case["length_group"]]
        group["total"] += 1
        counts["total"] += 1
        if not within:
            counts[row.get("status", "missing") if not ready else "deadline_exceeded"] += 1
        for view in ("primary", "reranked", "context"):
            candidates = row.get(view, [])
            for k in (1, 3, 64):
                hit = rank(candidates, case["target"], len(case["raw_pinyin"]), k)
                counts[f"{view}_content_at_{k}"] += int(hit is not None)
                counts[f"{view}_usable_at_{k}"] += int(within and hit is not None)
                if k == 3:
                    group[f"{view}_usable_at_3"] += int(within and hit is not None)
        if not within or rank(row.get("primary", []), case["target"], len(case["raw_pinyin"]), 3) is None:
            failures.append({"case_id": case["case_id"], "target": case["target"], "raw_pinyin": case["raw_pinyin"],
                             "status": row.get("status", "missing"), "primary": row.get("primary", [])[:3]})
    unknown = set(by_id) - {case["case_id"] for case in cases}
    if unknown:
        raise ValueError("predictions contain cases outside the frozen set")
    count = len(cases)
    return {"schema": "cnime-novel-long-sentence-score-v1", "case_count": count,
            "status": "passed" if count >= 2000 and counts["primary_usable_at_3"] >= math.ceil(0.95 * count) else "failed",
            "required_hits": math.ceil(0.95 * count), "top3_threshold": 0.95,
            "primary_top3": counts["primary_usable_at_3"] / count,
            "counts": dict(counts), "by_length": {key: dict(value) for key, value in lengths.items()},
            "failures": failures,
            "metric": "Exact full-text match in actual primary positions 1-3, with complete input consumption and 45 ms decode/roundtrip bound; all frozen cases remain in denominator.",
            "candidate64_note": "Wire-list recall only; not the internal decoder beam or recall ledger."}


def run(args):
    cases = read_cases(args.cases)
    if len({case["case_id"] for case in cases}) != len(cases):
        raise ValueError("duplicate case IDs")
    frozen_manifest_path = args.cases.parent / "manifest.json"
    frozen_manifest = json.loads(frozen_manifest_path.read_text(encoding="utf-8"))
    matches = [entry for entry in frozen_manifest["outputs"].values() if entry["file"] == args.cases.name]
    if len(matches) != 1 or matches[0]["sha256"] != digest(args.cases) or matches[0]["count"] != len(cases):
        raise ValueError("cases do not match their frozen manifest")
    if len(cases) < 2000 or len({case["target"] for case in cases}) != len(cases) or any(
        not HAN.fullmatch(case["target"]) or len(case["target"]) < 7 for case in cases
    ):
        raise ValueError("gate requires at least 2000 distinct complete Han clauses, each at least 7 characters")
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    scope = "novel-gate-" + uuid.uuid4().hex
    stdout = (out / "host.stdout.log").open("x", encoding="utf-8")
    stderr = (out / "host.stderr.log").open("x", encoding="utf-8")
    started = time.monotonic()
    host = subprocess.Popen([str(args.host.resolve()), "--persistent", "true", "--test-endpoint-scope", scope,
                             "--engine-current", str(args.engine.resolve()), "--user-data-store", str(out / "empty-user.dpapi"),
                             "--accept-timeout-ms", "20000", "--io-timeout-ms", "1000"],
                            stdout=stdout, stderr=stderr, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    try:
        for _ in range(300):
            if host.poll() is not None:
                raise RuntimeError("isolated host exited during startup")
            if "ready pipe=" in (out / "host.stdout.log").read_text(encoding="utf-8", errors="replace"):
                break
            time.sleep(0.05)
        else:
            raise TimeoutError("isolated host did not become ready")
        result = subprocess.run([str(args.probe.resolve()), "--test-endpoint-scope", scope,
            "--batch-cases", str(args.cases.resolve()), "--batch-out", str(out / "predictions.jsonl"),
            "--left-context", "", "--context-preview", "true", "--incremental", str(args.incremental).lower()],
            capture_output=True, text=True, encoding="utf-8",
            errors="replace", timeout=max(300, len(cases) * (6 if args.incremental else 2)), creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        (out / "probe.stdout.log").write_text(result.stdout, encoding="utf-8")
        (out / "probe.stderr.log").write_text(result.stderr, encoding="utf-8")
        if result.returncode:
            # A new isolated connection lets the host reap/log a failed worker before shutdown.
            diagnostic = subprocess.run([str(args.probe.resolve()), "--test-endpoint-scope", scope,
                "--pinyin", "nihao", "--expected-candidate", "*", "--left-context", ""],
                capture_output=True, timeout=8, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            (out / "connection-diagnostic.stderr.log").write_bytes(diagnostic.stderr)
            time.sleep(0.2)
        rows = read_cases(out / "predictions.jsonl") if (out / "predictions.jsonl").exists() else []
        report = summarize(cases, rows)
        report.update({"cases_sha256": digest(args.cases), "host_sha256": digest(args.host),
                       "frozen_manifest_sha256": digest(frozen_manifest_path),
                       "engine_manifest_sha256": digest(args.engine), "probe_sha256": digest(args.probe),
                       "probe_exit_code": result.returncode, "wall_seconds": time.monotonic() - started,
                       "system_installation_modified": False, "empty_personal_data": True})
        report["input_mode"] = "incremental-final-composition" if args.incremental else "cold-full-composition"
        report["incremental_deadline_steps"] = sum(row.get("incremental_deadline_steps", 0) for row in rows)
        report["measurement_complete"] = result.returncode == 0 and len(rows) == len(cases)
        if result.returncode:
            report["status"] = "failed"
        write_json(out / "report.json", report)
        print(json.dumps({key: value for key, value in report.items() if key != "failures"}, ensure_ascii=False), flush=True)
        return report
    finally:
        try:
            subprocess.run([str(args.host.resolve()), "--shutdown-existing", "true", "--test-endpoint-scope", scope,
                            "--accept-timeout-ms", "3000", "--io-timeout-ms", "1000"],
                           capture_output=True, timeout=8, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            host.wait(timeout=8)
        except (subprocess.TimeoutExpired, OSError):
            # Only this isolated child process, never the installed host or user apps.
            host.kill()
            host.wait(timeout=5)
        stdout.close()
        stderr.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    prepare = commands.add_parser("freeze")
    prepare.add_argument("--source-manifest", type=Path, required=True)
    prepare.add_argument("--audit", type=Path)
    prepare.add_argument("--count", type=int, default=2000)
    prepare.add_argument("--out", type=Path, required=True)
    runner = commands.add_parser("run")
    runner.add_argument("--cases", type=Path, required=True)
    runner.add_argument("--host", type=Path, required=True)
    runner.add_argument("--engine", type=Path, required=True)
    runner.add_argument("--probe", type=Path, required=True)
    runner.add_argument("--out", type=Path, required=True)
    runner.add_argument("--incremental", action="store_true")
    args = parser.parse_args()
    if args.command == "freeze":
        freeze(args)
    else:
        report = run(args)
        raise SystemExit(0 if report["status"] == "passed" else 2)


if __name__ == "__main__":
    main()
