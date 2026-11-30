"""Traditional-to-Simplified normalization for language-model training data.

The general corpus (notably its Wikipedia encyclopedia domain) mixes scripts, while the IME's
candidates and model context are Simplified (OpenCC T2s in the TIP). Trainers read text from a
line-aligned converted copy (scripts/convert-dataset-script.py) but keep computing buckets from the
source line, so no sentence moves between train and held-out buckets.
"""
from __future__ import annotations

import hashlib
from pathlib import Path
import subprocess
from typing import Iterator

ROOT = Path(__file__).resolve().parents[2]
CONVERTER = ROOT / "target/release/cnime-script-convert.exe"


def convert_texts(texts: list[str]) -> list[str]:
    """Convert single-line strings with the same OpenCC T2s converter the data files used."""
    if not texts:
        return []
    if any("\n" in text or "\r" in text for text in texts):
        raise ValueError("texts must be single lines")
    result = subprocess.run([str(CONVERTER), "-", "-"], input=("\n".join(texts) + "\n").encode("utf-8"),
                            capture_output=True, check=True)
    lines = result.stdout.decode("utf-8").split("\n")
    if lines and lines[-1] == "":
        lines.pop()
    lines = [line.rstrip("\r") for line in lines]
    if len(lines) != len(texts):
        raise ValueError("converter changed the number of lines")
    return lines


def lockstep(source: Path, converted: Path) -> Iterator[tuple[bytes, str]]:
    """Yield (source raw line, converted line); both files split on "\\n" only and must align."""
    with source.open("rb") as original, converted.open(encoding="utf-8", newline="\n") as simplified:
        for raw in original:
            line = simplified.readline()
            if not line:
                raise ValueError("converted corpus has fewer lines than its source")
            yield raw, line.rstrip("\r\n")
        if simplified.readline():
            raise ValueError("converted corpus has more lines than its source")


def text_identity(text: str) -> bytes:
    """De-duplication identity of a converted sentence (Traditional and Simplified copies collapse)."""
    return hashlib.sha256(("cnime-t2s-sentence|" + text).encode("utf-8")).digest()[:16]
