from __future__ import annotations

import csv
import hashlib
import json
import math
import unicodedata
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable, Sequence


@dataclass(frozen=True)
class KeystrokeCase:
    case_id: str
    split: str
    domain: str
    input_mode: str
    actions: tuple[str, ...]
    target_text: str
    baseline_actions: int
    source_class: str
    source_ref: str


@dataclass
class ActionBuffer:
    text: str = ""
    cursor: int = 0

    def apply(self, action: str) -> str:
        if len(action) == 1 and action.isascii():
            self.text = self.text[: self.cursor] + action + self.text[self.cursor :]
            self.cursor += 1
        elif action == "<BS>":
            if self.cursor:
                self.text = self.text[: self.cursor - 1] + self.text[self.cursor :]
                self.cursor -= 1
        elif action == "<DEL>":
            if self.cursor < len(self.text):
                self.text = self.text[: self.cursor] + self.text[self.cursor + 1 :]
        elif action == "<LEFT>":
            self.cursor = max(0, self.cursor - 1)
        elif action == "<RIGHT>":
            self.cursor = min(len(self.text), self.cursor + 1)
        elif action == "<HOME>":
            self.cursor = 0
        elif action == "<END>":
            self.cursor = len(self.text)
        elif action == "<ESC>":
            self.text = ""
            self.cursor = 0
        else:
            raise ValueError(f"unsupported Rime evaluation action: {action}")
        return self.text


def read_keystroke_cases(path: Path) -> list[KeystrokeCase]:
    with path.open("r", encoding="utf-8-sig", newline="") as source:
        rows = list(csv.DictReader(source, delimiter="\t"))
    cases = []
    seen = set()
    for row in rows:
        case_id = row["case_id"]
        if not case_id or case_id in seen:
            raise ValueError(f"{path}: empty or duplicate case_id {case_id!r}")
        seen.add(case_id)
        cases.append(
            KeystrokeCase(
                case_id=case_id,
                split=row["split"],
                domain=row["domain"],
                input_mode=row["input_mode"],
                actions=tuple(row["actions"].split("|")),
                target_text=row["target_text"],
                baseline_actions=int(row["baseline_actions"]),
                source_class=row["source_class"],
                source_ref=row["source_ref"],
            )
        )
    if not cases:
        raise ValueError(f"{path}: no cases")
    return cases


def final_composition(case: KeystrokeCase) -> str:
    buffer = ActionBuffer()
    for action in case.actions:
        buffer.apply(action)
    return buffer.text


_UMLAUT_TO_V = str.maketrans(
    {
        "ü": "v",
        "ǖ": "v",
        "ǘ": "v",
        "ǚ": "v",
        "ǜ": "v",
        "Ü": "v",
        "Ǖ": "v",
        "Ǘ": "v",
        "Ǚ": "v",
        "Ǜ": "v",
    }
)


def normalize_tone_pinyin(value: str) -> str:
    value = value.translate(_UMLAUT_TO_V).lower()
    decomposed = unicodedata.normalize("NFD", value)
    plain = "".join(
        ch
        for ch in decomposed
        if unicodedata.category(ch) != "Mn" and not ch.isdigit()
    )
    return "".join(plain.split())


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def candidate_fingerprint(
    rows: Iterable[tuple[str, int, int, str]],
) -> str:
    digest = hashlib.sha256()
    for case_id, step, rank, candidate in rows:
        digest.update(
            f"{case_id}\t{step}\t{rank}\t{candidate}\n".encode("utf-8")
        )
    return digest.hexdigest()


def levenshtein(left: str, right: str) -> int:
    if len(left) < len(right):
        left, right = right, left
    previous = list(range(len(right) + 1))
    for left_index, left_char in enumerate(left, 1):
        current = [left_index]
        for right_index, right_char in enumerate(right, 1):
            current.append(
                min(
                    current[-1] + 1,
                    previous[right_index] + 1,
                    previous[right_index - 1] + (left_char != right_char),
                )
            )
        previous = current
    return previous[-1]


def character_accuracy(pairs: Sequence[tuple[str, str]]) -> float:
    total = sum(len(gold) for gold, _prediction in pairs)
    if not total:
        return 0.0
    distance = sum(levenshtein(gold, prediction) for gold, prediction in pairs)
    return max(0.0, 1.0 - distance / total)


def percentile(values: Sequence[int], fraction: float) -> int:
    if not values:
        return 0
    ordered = sorted(values)
    index = max(0, math.ceil(len(ordered) * fraction) - 1)
    return ordered[index]


def write_json(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(value, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
