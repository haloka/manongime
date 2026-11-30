from __future__ import annotations

import json
import math
import struct
from dataclasses import dataclass
from pathlib import Path
from typing import Mapping, Sequence


ORDER_MAGIC = b"CNIMEOG1"
ORDER_VERSION = 1


@dataclass(frozen=True)
class FiveGramProposal:
    token_id: int
    probability: float
    orders: tuple[int, ...]


@dataclass(frozen=True)
class FiveGramSection:
    order: int
    records: Mapping[tuple[int, ...], tuple[tuple[int, int], ...]]


class FiveGramModel:
    def __init__(
        self,
        sections: Sequence[FiveGramSection],
        vocabulary_size: int,
        *,
        order_weight: float = 1.5,
    ) -> None:
        if not sections or [value.order for value in sections] != list(
            range(1, len(sections) + 1)
        ):
            raise ValueError("five-gram sections must be contiguous from order one")
        if vocabulary_size <= 3:
            raise ValueError("five-gram vocabulary is unexpectedly small")
        if not math.isfinite(order_weight) or order_weight <= 0.0:
            raise ValueError("order_weight must be finite and positive")
        self.sections = tuple(sections)
        self.vocabulary_size = vocabulary_size
        self.order_weight = order_weight

    @classmethod
    def load(
        cls, model_dir: Path, *, order_weight: float = 1.5
    ) -> "FiveGramModel":
        manifest = json.loads(
            (model_dir / "model.json").read_text(encoding="utf-8")
        )
        if (
            manifest.get("model_type") != "pruned-top-successor-ngram"
            or int(manifest.get("order", 0)) not in range(1, 6)
        ):
            raise ValueError(f"{model_dir}: unsupported five-gram model")
        sections = [
            read_section(model_dir / f"order-{order}.bin")
            for order in range(1, int(manifest["order"]) + 1)
        ]
        return cls(
            sections,
            int(manifest["vocabulary_size"]),
            order_weight=order_weight,
        )

    def next_tokens(
        self, context: Sequence[int], width: int
    ) -> list[FiveGramProposal]:
        if width <= 0:
            raise ValueError("five-gram proposal width must be positive")
        scores: dict[int, float] = {}
        observed_orders: dict[int, list[int]] = {}
        for section in reversed(self.sections):
            context_length = section.order - 1
            if context_length > len(context):
                continue
            key = (
                tuple(context[-context_length:])
                if context_length
                else ()
            )
            successors = section.records.get(key)
            if not successors:
                continue
            maximum = max(1, successors[0][1])
            weight = self.order_weight ** (section.order - 1)
            for token_id, count in successors:
                if token_id <= 2:
                    continue
                scores[token_id] = scores.get(token_id, 0.0) + weight * (
                    count / maximum
                )
                observed_orders.setdefault(token_id, []).append(section.order)
        ordered = sorted(scores, key=lambda token: (-scores[token], token))[:width]
        total = sum(scores[token] for token in ordered)
        if total <= 0.0:
            return []
        return [
            FiveGramProposal(
                token_id=token,
                probability=scores[token] / total,
                orders=tuple(sorted(observed_orders[token], reverse=True)),
            )
            for token in ordered
        ]


def read_section(path: Path) -> FiveGramSection:
    data = path.read_bytes()
    if len(data) < 40 or data[:8] != ORDER_MAGIC:
        raise ValueError(f"{path}: invalid five-gram section header")
    version, order, top_k, reserved = struct.unpack_from("<IIII", data, 8)
    contexts, successors = struct.unpack_from("<QQ", data, 24)
    if (
        version != ORDER_VERSION
        or not 1 <= order <= 5
        or not 1 <= top_k <= 64
        or reserved != 0
    ):
        raise ValueError(f"{path}: unsupported five-gram section")
    cursor = 40
    records: dict[tuple[int, ...], tuple[tuple[int, int], ...]] = {}
    observed_successors = 0
    for _ in range(contexts):
        context_length = order - 1
        if cursor + context_length * 4 + 4 > len(data):
            raise ValueError(f"{path}: truncated five-gram context")
        context = (
            struct.unpack_from(f"<{context_length}I", data, cursor)
            if context_length
            else ()
        )
        cursor += context_length * 4
        count = struct.unpack_from("<I", data, cursor)[0]
        cursor += 4
        if count > top_k or cursor + count * 8 > len(data):
            raise ValueError(f"{path}: invalid five-gram successor count")
        values = tuple(
            struct.unpack_from("<II", data, cursor + index * 8)
            for index in range(count)
        )
        cursor += count * 8
        if context in records:
            raise ValueError(f"{path}: duplicate five-gram context")
        records[context] = values
        observed_successors += count
    if cursor != len(data) or observed_successors != successors:
        raise ValueError(f"{path}: five-gram section accounting mismatch")
    return FiveGramSection(order=order, records=records)
