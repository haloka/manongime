#!/usr/bin/env python3
"""Audit a local text corpus without emitting its text contents.

The report is suitable for deciding whether a source is technically usable.  It
does not decide copyright ownership or grant permission to train/distribute a
model.  Source files are opened read-only and are never modified.
"""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import re
import statistics
import sys
from collections import Counter
from dataclasses import asdict, dataclass
from datetime import datetime, timezone
from pathlib import Path


TEXT_EXTENSIONS = {".txt"}
CHAPTER_RE = re.compile(
    r"^\s*(?:第[0-9〇零一二三四五六七八九十百千万两]+[章节卷回部篇]"
    r"|序章|楔子|引子|后记|尾声|番外)(?:\s|[:：、.．-]|$)"
)
URL_RE = re.compile(r"(?i)(?:https?://|www\.|\b[a-z0-9-]+\.(?:com|cn|net|org)\b)")
HTML_RE = re.compile(r"(?i)</?(?:html|body|div|span|p|br|a)(?:\s|>|/)")
BOILERPLATE_RE = re.compile(
    r"(?:最新网址|请记住本站|本书来自|更多(?:精彩)?(?:小说|内容)|"
    r"手机用户请|章节错误|加入书签|点击下一页|求收藏|求推荐|"
    r"下载(?:本书|地址)|小说网|txt下载)",
    re.IGNORECASE,
)
RIGHTS_EVIDENCE_NAME_RE = re.compile(
    r"(?:^|[-_. ])(?:license|licence|copying|notice|readme)(?:[-_. ]|$)|"
    r"(?:授权|许可|版权|著作权|来源|说明)",
    re.IGNORECASE,
)
MOJIBAKE_MARKERS = ("锟斤拷", "烫烫烫", "屯屯屯", "�")


@dataclass
class FileAudit:
    path: str
    bytes: int
    sha256: str
    encoding: str
    decode_status: str
    characters: int
    cjk_characters: int
    cjk_ratio: float
    lines: int
    nonempty_lines: int
    blank_line_ratio: float
    median_line_length: float
    p95_line_length: int
    max_line_length: int
    chapter_heading_lines: int
    url_lines: int
    html_lines: int
    boilerplate_lines: int
    control_characters: int
    private_use_characters: int
    mojibake_markers: int
    repeated_nonempty_lines: int
    repeated_nonempty_line_ratio: float
    substantive_lines: int
    repeated_substantive_lines: int
    repeated_substantive_line_ratio: float
    candidate_training_lines: int
    candidate_training_characters: int
    technical_status: str
    technical_reasons: str


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Audit corpus encoding, cleanliness and duplication without outputting text."
    )
    parser.add_argument("--source", required=True, type=Path, help="Read-only corpus directory")
    parser.add_argument("--out", required=True, type=Path, help="Report output directory")
    parser.add_argument(
        "--license-status",
        default="unverified",
        choices=("unverified", "verified", "rejected"),
    )
    parser.add_argument(
        "--intended-use",
        default="local-research-only",
        choices=("local-research-only", "release-training"),
    )
    return parser.parse_args()


def detect_and_decode(data: bytes) -> tuple[str, str, str]:
    if data.startswith(b"\xef\xbb\xbf"):
        candidates = ("utf-8-sig",)
    elif data.startswith((b"\xff\xfe", b"\xfe\xff")):
        candidates = ("utf-16",)
    else:
        # UTF-16 without a BOM is accepted only when NUL placement strongly
        # suggests it; otherwise permissive CJK codecs could hide corruption.
        sample = data[:8192]
        even_nuls = sample[0::2].count(0)
        odd_nuls = sample[1::2].count(0)
        utf16_likely = max(even_nuls, odd_nuls) >= max(8, len(sample) // 8)
        candidates = (
            ("utf-8", "utf-16-le", "utf-16-be", "gb18030", "big5")
            if utf16_likely
            else ("utf-8", "gb18030", "big5")
        )

    errors: list[str] = []
    for encoding in candidates:
        try:
            return encoding, data.decode(encoding, errors="strict"), "ok"
        except UnicodeDecodeError as error:
            errors.append(f"{encoding}:{error.start}")
    return "undecodable", "", "failed:" + ",".join(errors)


def is_cjk(codepoint: int) -> bool:
    return (
        0x3400 <= codepoint <= 0x4DBF
        or 0x4E00 <= codepoint <= 0x9FFF
        or 0xF900 <= codepoint <= 0xFAFF
        or 0x20000 <= codepoint <= 0x323AF
    )


def percentile_from_lengths(lengths: list[int], percentile: float) -> int:
    if not lengths:
        return 0
    lengths.sort()
    index = min(len(lengths) - 1, int((len(lengths) - 1) * percentile))
    return lengths[index]


def audit_file(path: Path, root: Path) -> FileAudit:
    data = path.read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    encoding, text, decode_status = detect_and_decode(data)
    relative = path.relative_to(root).as_posix()

    if not text:
        return FileAudit(
            path=relative,
            bytes=len(data),
            sha256=digest,
            encoding=encoding,
            decode_status=decode_status,
            characters=0,
            cjk_characters=0,
            cjk_ratio=0.0,
            lines=0,
            nonempty_lines=0,
            blank_line_ratio=0.0,
            median_line_length=0.0,
            p95_line_length=0,
            max_line_length=0,
            chapter_heading_lines=0,
            url_lines=0,
            html_lines=0,
            boilerplate_lines=0,
            control_characters=0,
            private_use_characters=0,
            mojibake_markers=0,
            repeated_nonempty_lines=0,
            repeated_nonempty_line_ratio=0.0,
            substantive_lines=0,
            repeated_substantive_lines=0,
            repeated_substantive_line_ratio=0.0,
            candidate_training_lines=0,
            candidate_training_characters=0,
            technical_status="reject",
            technical_reasons="decode-failed",
        )

    cjk_characters = 0
    control_characters = 0
    private_use_characters = 0
    for character in text:
        codepoint = ord(character)
        if is_cjk(codepoint):
            cjk_characters += 1
        if (codepoint < 32 and character not in "\r\n\t") or codepoint == 127:
            control_characters += 1
        if 0xE000 <= codepoint <= 0xF8FF:
            private_use_characters += 1

    line_lengths: list[int] = []
    seen_line_hashes: set[bytes] = set()
    seen_substantive_line_hashes: set[bytes] = set()
    lines = 0
    nonempty_lines = 0
    chapter_heading_lines = 0
    url_lines = 0
    html_lines = 0
    boilerplate_lines = 0
    repeated_nonempty_lines = 0
    substantive_lines = 0
    repeated_substantive_lines = 0
    candidate_training_lines = 0
    candidate_training_characters = 0

    for raw_line in text.splitlines():
        lines += 1
        line = raw_line.strip()
        line_lengths.append(len(line))
        if not line:
            continue
        nonempty_lines += 1
        line_digest = hashlib.blake2b(line.encode("utf-8"), digest_size=12).digest()
        if line_digest in seen_line_hashes:
            repeated_nonempty_lines += 1
        else:
            seen_line_hashes.add(line_digest)

        is_chapter = bool(CHAPTER_RE.search(line))
        has_url = bool(URL_RE.search(line))
        has_html = bool(HTML_RE.search(line))
        is_boilerplate = bool(BOILERPLATE_RE.search(line))
        if is_chapter:
            chapter_heading_lines += 1
        if has_url:
            url_lines += 1
        if has_html:
            html_lines += 1
        if is_boilerplate:
            boilerplate_lines += 1

        is_substantive = (
            len(line) >= 20
            and not is_chapter
            and not has_url
            and not has_html
            and not is_boilerplate
        )
        if is_substantive:
            substantive_lines += 1
            if line_digest in seen_substantive_line_hashes:
                repeated_substantive_lines += 1
            else:
                seen_substantive_line_hashes.add(line_digest)

        # This is an estimate only.  A later cleaning stage must retain source
        # boundaries and use the frozen rules recorded in its manifest.
        if (
            2 <= len(line) <= 500
            and not is_chapter
            and not has_url
            and not has_html
            and not is_boilerplate
            and "\x00" not in line
        ):
            candidate_training_lines += 1
            candidate_training_characters += len(line)

    characters = len(text)
    cjk_ratio = cjk_characters / characters if characters else 0.0
    blank_line_ratio = (lines - nonempty_lines) / lines if lines else 0.0
    repeated_ratio = repeated_nonempty_lines / nonempty_lines if nonempty_lines else 0.0
    repeated_substantive_ratio = (
        repeated_substantive_lines / substantive_lines if substantive_lines else 0.0
    )
    mojibake_markers = sum(text.count(marker) for marker in MOJIBAKE_MARKERS)

    reasons: list[str] = []
    status = "pass"
    if cjk_ratio < 0.35:
        status = "review"
        reasons.append("low-cjk-ratio")
    if mojibake_markers or control_characters or private_use_characters:
        status = "review"
        reasons.append("encoding-or-control-markers")
    if nonempty_lines and boilerplate_lines / nonempty_lines > 0.01:
        status = "review"
        reasons.append("boilerplate-over-1pct")
    if repeated_substantive_ratio > 0.03:
        status = "review"
        reasons.append("repeated-substantive-lines-over-3pct")
    if not reasons:
        reasons.append("none")

    return FileAudit(
        path=relative,
        bytes=len(data),
        sha256=digest,
        encoding=encoding,
        decode_status=decode_status,
        characters=characters,
        cjk_characters=cjk_characters,
        cjk_ratio=round(cjk_ratio, 6),
        lines=lines,
        nonempty_lines=nonempty_lines,
        blank_line_ratio=round(blank_line_ratio, 6),
        median_line_length=round(statistics.median(line_lengths), 2) if line_lengths else 0.0,
        p95_line_length=percentile_from_lengths(line_lengths, 0.95),
        max_line_length=max(line_lengths, default=0),
        chapter_heading_lines=chapter_heading_lines,
        url_lines=url_lines,
        html_lines=html_lines,
        boilerplate_lines=boilerplate_lines,
        control_characters=control_characters,
        private_use_characters=private_use_characters,
        mojibake_markers=mojibake_markers,
        repeated_nonempty_lines=repeated_nonempty_lines,
        repeated_nonempty_line_ratio=round(repeated_ratio, 6),
        substantive_lines=substantive_lines,
        repeated_substantive_lines=repeated_substantive_lines,
        repeated_substantive_line_ratio=round(repeated_substantive_ratio, 6),
        candidate_training_lines=candidate_training_lines,
        candidate_training_characters=candidate_training_characters,
        technical_status=status,
        technical_reasons=",".join(reasons),
    )


def aggregate(
    files: list[FileAudit],
    license_status: str,
    intended_use: str,
    rights_evidence_files: list[str],
) -> dict[str, object]:
    duplicate_hashes = Counter(item.sha256 for item in files)
    exact_duplicate_groups = sum(1 for count in duplicate_hashes.values() if count > 1)
    total_characters = sum(item.characters for item in files)
    total_cjk = sum(item.cjk_characters for item in files)
    total_nonempty = sum(item.nonempty_lines for item in files)
    total_repeated = sum(item.repeated_nonempty_lines for item in files)
    total_substantive = sum(item.substantive_lines for item in files)
    total_repeated_substantive = sum(item.repeated_substantive_lines for item in files)
    technical_counts = Counter(item.technical_status for item in files)
    encoding_counts = Counter(item.encoding for item in files)

    technical_gate = "pass" if technical_counts["reject"] == 0 else "blocked"
    release_gate = (
        "pass"
        if license_status == "verified" and intended_use == "release-training"
        else "blocked"
    )
    next_step = (
        "clean-split-and-train"
        if technical_gate == "pass" and release_gate == "pass"
        else "local-research-cleaning-only"
        if technical_gate == "pass"
        else "repair-or-remove-rejected-files"
    )

    return {
        "files": len(files),
        "bytes": sum(item.bytes for item in files),
        "characters": total_characters,
        "cjk_characters": total_cjk,
        "cjk_ratio": round(total_cjk / total_characters, 6) if total_characters else 0.0,
        "lines": sum(item.lines for item in files),
        "nonempty_lines": total_nonempty,
        "candidate_training_lines": sum(item.candidate_training_lines for item in files),
        "candidate_training_characters": sum(
            item.candidate_training_characters for item in files
        ),
        "repeated_nonempty_line_ratio": round(total_repeated / total_nonempty, 6)
        if total_nonempty
        else 0.0,
        "substantive_lines": total_substantive,
        "repeated_substantive_line_ratio": round(
            total_repeated_substantive / total_substantive, 6
        )
        if total_substantive
        else 0.0,
        "exact_duplicate_groups": exact_duplicate_groups,
        "rights_evidence_files": rights_evidence_files,
        "encoding_counts": dict(sorted(encoding_counts.items())),
        "technical_status_counts": dict(sorted(technical_counts.items())),
        "license_status": license_status,
        "intended_use": intended_use,
        "technical_gate": technical_gate,
        "release_gate": release_gate,
        "next_step": next_step,
    }


def source_content_id(files: list[FileAudit]) -> str:
    digest = hashlib.sha256(b"cnime-corpus-source-v1\0")
    for item in sorted(files, key=lambda value: value.path):
        path = item.path.encode("utf-8")
        digest.update(len(path).to_bytes(8, "big"))
        digest.update(path)
        digest.update(item.bytes.to_bytes(8, "big"))
        digest.update(bytes.fromhex(item.sha256))
    return digest.hexdigest().upper()


def write_manifest(path: Path, files: list[FileAudit], license_status: str, intended_use: str) -> None:
    columns = [
        "path",
        "bytes",
        "sha256",
        "encoding",
        "decode_status",
        "characters",
        "cjk_ratio",
        "lines",
        "nonempty_lines",
        "boilerplate_lines",
        "repeated_nonempty_line_ratio",
        "substantive_lines",
        "repeated_substantive_lines",
        "repeated_substantive_line_ratio",
        "candidate_training_lines",
        "candidate_training_characters",
        "technical_status",
        "technical_reasons",
        "license_status",
        "intended_use",
        "release_eligible",
    ]
    with path.open("w", encoding="utf-8", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=columns, delimiter="\t", lineterminator="\n")
        writer.writeheader()
        for item in files:
            row = asdict(item)
            row["license_status"] = license_status
            row["intended_use"] = intended_use
            row["release_eligible"] = (
                "yes"
                if license_status == "verified"
                and intended_use == "release-training"
                and item.technical_status != "reject"
                else "no"
            )
            writer.writerow({column: row[column] for column in columns})


def write_markdown(path: Path, source: Path, summary: dict[str, object], files: list[FileAudit]) -> None:
    encodings = ", ".join(f"{key}={value}" for key, value in summary["encoding_counts"].items())
    statuses = ", ".join(
        f"{key}={value}" for key, value in summary["technical_status_counts"].items()
    )
    review_files = [item for item in files if item.technical_status != "pass"]
    lines = [
        "# 语料审计报告",
        "",
        f"- 源目录：`{source}`（只读审计）",
        f"- 文件：{summary['files']} 个，共 {summary['bytes']} bytes",
        f"- 字符：{summary['characters']}，CJK 比例 {summary['cjk_ratio']:.2%}",
        f"- 非空行：{summary['nonempty_lines']}，候选训练行 {summary['candidate_training_lines']}",
        f"- 候选训练字符：{summary['candidate_training_characters']}",
        f"- 编码：{encodings}",
        f"- 技术状态：{statuses}；技术门：**{summary['technical_gate']}**",
        f"- 许可状态：**{summary['license_status']}**；发布门：**{summary['release_gate']}**",
        f"- 当前允许的下一步：**{summary['next_step']}**",
        "",
        "## 判定",
        "",
        "技术门只表示文本是否可被清洗和用于实验，不代表获得了复制、训练或分发许可。",
        "许可未验证时，不得把原文、派生 n-gram、模型权重或训练快照放入产品或对外发布。",
        "",
        "## 技术复核项",
        "",
        f"- 精确重复文件组：{summary['exact_duplicate_groups']}",
        f"- 全局重复非空行比例：{summary['repeated_nonempty_line_ratio']:.2%}",
        f"- 长度至少 20 字的实质行：{summary['substantive_lines']}，重复比例 "
        f"{summary['repeated_substantive_line_ratio']:.2%}",
        f"- 独立授权/来源证明文件：{len(summary['rights_evidence_files'])} 个",
    ]
    if review_files:
        lines.extend(["- 需人工复核文件：", ""])
        for item in review_files:
            lines.append(f"  - `{item.path}`：{item.technical_reasons}")
    else:
        lines.append("- 无文件触发自动拒绝或人工复核阈值。")
    lines.extend(
        [
            "",
            "## 领域风险",
            "",
            "该审计不读取语义标签，但单一小说集合天然偏向叙事句式、人物名、对话和特定题材。",
            "它适合验证清洗、切分和 5-gram 工具链，不足以代表日常聊天、办公、技术写作与短消息输入。",
            "正式训练必须补充许可明确的多领域语料，并按来源隔离训练/验证/测试集。",
            "",
        ]
    )
    path.write_text("\n".join(lines), encoding="utf-8")


def main() -> int:
    args = parse_args()
    source = args.source.resolve(strict=True)
    if not source.is_dir():
        raise NotADirectoryError(source)
    if args.intended_use == "release-training" and args.license_status != "verified":
        raise ValueError("release-training requires --license-status verified")

    source_files = sorted(path for path in source.rglob("*") if path.is_file())
    paths = [path for path in source_files if path.suffix.lower() in TEXT_EXTENSIONS]
    if not paths:
        raise FileNotFoundError(f"no supported text files under {source}")

    files: list[FileAudit] = []
    for index, path in enumerate(paths, start=1):
        print(f"[{index}/{len(paths)}] auditing {path.name}", file=sys.stderr)
        files.append(audit_file(path, source))

    rights_evidence_files = [
        path.relative_to(source).as_posix()
        for path in source_files
        if RIGHTS_EVIDENCE_NAME_RE.search(path.name)
    ]
    report_summary = aggregate(
        files, args.license_status, args.intended_use, rights_evidence_files
    )
    content_id = source_content_id(files)
    report_summary["source_content_id"] = content_id
    report = {
        "schema_version": 1,
        "generated_at_utc": datetime.now(timezone.utc).isoformat(),
        "source": str(source),
        "source_content_id": content_id,
        "summary": report_summary,
        "files": [asdict(item) for item in files],
    }

    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "corpus-audit.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    write_manifest(
        args.out / "corpus-manifest.tsv", files, args.license_status, args.intended_use
    )
    write_markdown(args.out / "corpus-audit.md", source, report_summary, files)
    print(json.dumps(report_summary, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
