"""Train-only reachability evidence for validation multi-word pool misses."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path

from .phrase_retrieval import domain_for_sentence, iter_token_sentences


@dataclass(frozen=True)
class MultiwordTarget:
    case_id: str
    span: int
    term: str
    tokens: tuple[str, ...]
    context: tuple[str, ...]
    domain: str

    def __post_init__(self) -> None:
        if self.span not in {2, 3} or len(self.tokens) != self.span:
            raise ValueError("multi-word target span and tokens do not align")
        if not self.term or self.term != "".join(self.tokens):
            raise ValueError("multi-word target surface does not align")


@dataclass
class TrainingReachability:
    train_count: int = 0
    domain_count: int = 0
    exact_context_counts: list[int] = field(
        default_factory=lambda: [0, 0, 0, 0]
    )

    @property
    def bridge_count(self) -> int:
        return self.exact_context_counts[0]

    @property
    def maximum_context_order(self) -> int:
        return max(
            (
                order
                for order, count in enumerate(
                    self.exact_context_counts,
                    1,
                )
                if count
            ),
            default=0,
        )


def scan_training_reachability(
    train_path: Path,
    domain_ranges: Sequence[tuple[int, str]],
    targets: Sequence[MultiwordTarget],
) -> list[TrainingReachability]:
    if not targets:
        raise ValueError("multi-word reachability target set is empty")
    lookups: dict[
        int,
        dict[str, dict[tuple[str, ...], list[int]]],
    ] = {2: {}, 3: {}}
    for index, target in enumerate(targets):
        by_first = lookups[target.span].setdefault(target.tokens[0], {})
        by_first.setdefault(target.tokens[1:], []).append(index)
    result = [TrainingReachability() for _ in targets]
    for sentence_index, tokens in enumerate(iter_token_sentences(train_path)):
        domain = domain_for_sentence(sentence_index, domain_ranges)
        for position, first in enumerate(tokens):
            for span in (2, 3):
                by_tail = lookups[span].get(first)
                if by_tail is None or position + span > len(tokens):
                    continue
                indices = by_tail.get(tuple(tokens[position + 1 : position + span]))
                if indices is None:
                    continue
                for index in indices:
                    target = targets[index]
                    evidence = result[index]
                    evidence.train_count += 1
                    evidence.domain_count += int(domain == target.domain)
                    maximum_order = min(4, position, len(target.context))
                    for order in range(1, maximum_order + 1):
                        if (
                            tuple(tokens[position - order : position])
                            == target.context[-order:]
                        ):
                            evidence.exact_context_counts[order - 1] += 1
    return result


def bucket_contains(
    bucket: Sequence[tuple[str, int, int]] | None,
    term: str,
    span: int,
) -> bool:
    return bool(
        bucket
        and any(
            candidate == term and candidate_span == span
            for candidate, _, candidate_span in bucket
        )
    )


def index_sources_for_target(
    index: Mapping[str, object],
    target: MultiwordTarget,
) -> list[str]:
    result = []
    word = index["word"]
    for order in range(1, min(4, len(target.context)) + 1):
        key = target.context[-order:]
        bucket = word.get(order, {}).get(key)  # type: ignore[union-attr]
        if bucket_contains(bucket, target.term, target.span):
            result.append(f"word{order}")
    chars = index["char"]
    context_chars = "".join(target.context[-4:])
    for width in sorted(int(value) for value in chars):
        key = context_chars[-width:]
        bucket = chars.get(width, {}).get(key)  # type: ignore[union-attr]
        if bucket_contains(bucket, target.term, target.span):
            result.append(f"char{width}")
    domain = index["domain"]
    if bucket_contains(
        domain.get(target.domain),  # type: ignore[union-attr]
        target.term,
        target.span,
    ):
        result.append("domain")
    if bucket_contains(
        index["global"],  # type: ignore[arg-type]
        target.term,
        target.span,
    ):
        result.append("global")
    chain = index.get("chain", {})
    chain_bucket = chain.get(target.span, {}).get(target.tokens[0])  # type: ignore[union-attr]
    if bucket_contains(chain_bucket, target.term, target.span):
        result.append(f"chain{target.span}")
    if target.context:
        direct = index.get("multi_direct", {})
        direct_bucket = direct.get(target.context[-1])  # type: ignore[union-attr]
        if bucket_contains(direct_bucket, target.term, target.span):
            result.append(f"direct_multi{target.span}")
        multi_context = index.get("multi_context", {})
        for order in range(2, min(4, len(target.context)) + 1):
            table = multi_context.get(order, {})  # type: ignore[union-attr]
            if not table:
                table = multi_context.get(str(order), {})  # type: ignore[union-attr]
            context_bucket = table.get(target.context[-order:])
            if bucket_contains(context_bucket, target.term, target.span):
                result.append(f"context{order}_multi{target.span}")
        bridge = index.get("bridge", {})
        bridge_key = (target.context[-1], target.tokens[0])
        bridge_bucket = bridge.get(target.span, {}).get(bridge_key)  # type: ignore[union-attr]
        if bucket_contains(bridge_bucket, target.term, target.span):
            result.append(f"bridge{target.span}")
    return result


def classify_multiword_failure(
    *,
    recalled: bool,
    reachability: TrainingReachability,
    index_sources: Sequence[str],
) -> str:
    if recalled:
        return "recalled"
    if any(
        source.startswith(("word", "char"))
        or source.startswith("context")
        or source in {"domain", "global", "direct_multi2", "direct_multi3"}
        for source in index_sources
    ):
        return "collector_or_span_identity_gap"
    if index_sources:
        return "chain_or_bridge_seed_gating"
    if reachability.train_count == 0:
        return "unseen_boundary_sequence"
    if reachability.maximum_context_order >= 2:
        return "direct_context_bucket_truncation"
    if reachability.bridge_count:
        return "bridge_inventory_or_bucket_truncation"
    if reachability.domain_count:
        return "domain_inventory_truncation"
    return "cross_domain_long_tail"
