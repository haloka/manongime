"""Prepare the LIN3046 cleaned Chinese lyrics (pure version) as line-per-sentence corpus files.

Songs, not lines, are assigned to train/validation/test buckets, so a held-out song never shares
lines with the training text. Credit lines that survived upstream cleaning, mostly non-Chinese
lines and traditional-script songs are dropped; repeated lines inside one song are kept once.
No lyric text is printed: the report contains counts and hashes only.
"""
from __future__ import annotations

import argparse
from collections import Counter
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re

HAN = re.compile(r"[㐀-䶿一-鿿]")
SPLIT_SEED = "cnime-lyrics-20261001-v1|"
CREDIT = re.compile(
    r"^\s*(作词|作曲|词|曲|编曲|演唱|原唱|翻唱|歌手|制作人?|监制|混音|母带|录音|和声|合声|吉他|贝斯|鼓|键盘|"
    r"弦乐|口琴|出品|发行|企划|策划|统筹|OP|SP|ISRC|版权|词曲|填词|作詞|作曲|編曲)\s*[:：]"
)
TRADITIONAL = set("們這說愛個會來時對為讓還無與麼裡頭實點聽夢開見現經過後間樂嗎從給當應兩東車長門問話隻邊錢風飛馬鳥歲淚戀憶傷離願聲誰變學讀寫歡")
SIMPLIFIED = set("们这说爱个会来时对为让还无与么里头实点听梦开见现经过后间乐吗从给当应两东车长门问话只边钱风飞马鸟岁泪恋忆伤离愿声谁变学读写欢")


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def song_split(song: dict) -> str:
    identity = "|".join(str(song.get(field) or "") for field in ("singer", "name", "lyric"))
    bucket = int.from_bytes(hashlib.sha256((SPLIT_SEED + identity).encode()).digest()[:8], "big") % 100
    return "train" if bucket < 80 else "validation" if bucket < 90 else "test"


def lyric_lines(text: str, audit: Counter) -> list[str]:
    kept, seen = [], set()
    for raw in str(text or "").splitlines():
        line = " ".join(raw.split())
        if not line:
            continue
        if CREDIT.match(line):
            audit["credit_line"] += 1
            continue
        han = sum(1 for character in line if HAN.match(character))
        if han < 2 or han / len(line.replace(" ", "")) < 0.5:
            audit["non_chinese_line"] += 1
            continue
        if line in seen:
            audit["repeated_line_in_song"] += 1
            continue
        seen.add(line)
        kept.append(line)
    return kept


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--source-sha256", required=True)
    parser.add_argument("--source-url", required=True)
    parser.add_argument("--data-root", type=Path, required=True)
    args = parser.parse_args()
    if digest(args.source) != args.source_sha256.lower():
        raise ValueError("lyrics source hash mismatch")
    songs = json.loads(args.source.read_text(encoding="utf-8"))
    if not isinstance(songs, list) or not all(isinstance(song, dict) and "lyric" in song for song in songs):
        raise ValueError("unexpected lyrics schema")

    staging = args.data_root / "datasets" / "lyrics-lin3046-lines" / ".staging"
    staging.mkdir(parents=True, exist_ok=False)
    audit, outputs = Counter(), {}
    handles = {split: (staging / f"{split}.lines.txt").open("x", encoding="utf-8")
               for split in ("train", "validation", "test")}
    try:
        for song in songs:
            text = str(song.get("lyric") or "")
            if sum(c in TRADITIONAL for c in text) > sum(c in SIMPLIFIED for c in text):
                audit["traditional_script_song"] += 1
                continue
            lines = lyric_lines(text, audit)
            if not lines:
                audit["empty_song"] += 1
                continue
            split = song_split(song)
            audit[f"{split}_songs"] += 1
            audit[f"{split}_lines"] += len(lines)
            for line in lines:
                handles[split].write(line + "\n")
    finally:
        for handle in handles.values():
            handle.close()
    files = []
    for split in ("train", "validation", "test"):
        path = staging / f"{split}.lines.txt"
        outputs[split] = {"bytes": path.stat().st_size, "sha256": digest(path)}
        files.append({"path": f"files/{split}.lines.txt", "bytes": outputs[split]["bytes"],
                      "sha256": outputs[split]["sha256"], "storage": "file"})
    content_id = outputs["train"]["sha256"].upper()
    destination = args.data_root / "datasets" / "lyrics-lin3046-lines" / content_id
    (staging / "files").mkdir()
    for split in ("train", "validation", "test"):
        (staging / f"{split}.lines.txt").rename(staging / "files" / f"{split}.lines.txt")
    manifest = {
        "schema": "cnime-data-asset-v1", "kind": "dataset", "asset_id": "lyrics-lin3046-lines",
        "version": "pure-v1", "content_id": content_id,
        "created_at_utc": datetime.now(timezone.utc).isoformat(),
        "metadata": {
            "role": "lyrics-language-train-snapshot", "release_eligible": False, "intended_use": "train",
            "source_url": args.source_url, "source_sha256": args.source_sha256.lower(),
            "source_songs": len(songs), "split": "song-level sha256('" + SPLIT_SEED + "singer|name|lyric') mod 100",
            "license_declared": "CC-BY-4.0 (dataset card, compilation by Xiaojy061212)",
            "copyright_note": "Lyrics remain copyrighted by their rights holders; web-crawled upstream. "
                              "Only pruned character n-gram statistics may leave this machine.",
            "attribution": "LIN3046 Chinese Lyrics Dataset, Xiaojy061212, Hugging Face, CC-BY-4.0",
            "audit": dict(audit),
        },
        "files": files,
    }
    (staging / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")
    if destination.exists():
        raise FileExistsError(destination)
    staging.rename(destination)
    print(json.dumps({"content_id": content_id, "audit": dict(audit), "outputs": outputs}, ensure_ascii=False))


if __name__ == "__main__":
    main()
