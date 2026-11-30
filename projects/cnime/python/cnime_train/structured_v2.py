from __future__ import annotations

import json
import math
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Sequence

import torch
from torch import nn


FEATURE_SCHEMA = "structured-listwise-v2"
RAW_PINYIN_VOCAB_SIZE = 28
PATH_FEATURE_DIM = 10
PAD = "<pad>"
UNK = "<unk>"
BOS = "<bos>"
CORRECTION_IDS = {
    "none": 0,
    "keyboardneighbor": 1,
    "keyboard-neighbor": 1,
    "transposedletters": 2,
    "transposition": 2,
    "missingletter": 3,
    "missing-letter": 3,
    "extraletter": 4,
    "extra-letter": 4,
    "fuzzyinitial": 5,
    "fuzzy-initial": 5,
    "fuzzyfinal": 6,
    "fuzzy-final": 6,
}


@dataclass(frozen=True)
class StructuredModelConfig:
    char_vocab_size: int
    pinyin_vocab_size: int
    embedding_dim: int = 96
    hidden_dim: int = 192
    layers: int = 2
    heads: int = 4
    dropout: float = 0.1
    max_context: int = 512
    max_raw_pinyin: int = 64
    max_candidate_chars: int = 64
    max_candidate_syllables: int = 16
    max_candidates: int = 64
    raw_pinyin_vocab_size: int = RAW_PINYIN_VOCAB_SIZE
    path_feature_dim: int = PATH_FEATURE_DIM
    feature_schema: str = FEATURE_SCHEMA
    architecture: str = "transformer"
    selective_gate_threshold: float = 0.0

    def validate(self) -> None:
        if (
            self.feature_schema != FEATURE_SCHEMA
            or self.architecture not in {"transformer", "transformer-residual-v3"}
            or self.raw_pinyin_vocab_size != RAW_PINYIN_VOCAB_SIZE
            or self.path_feature_dim != PATH_FEATURE_DIM
            or min(
                self.char_vocab_size,
                self.pinyin_vocab_size,
                self.embedding_dim,
                self.hidden_dim,
                self.layers,
                self.heads,
                self.max_context,
                self.max_raw_pinyin,
                self.max_candidate_chars,
                self.max_candidate_syllables,
                self.max_candidates,
            )
            <= 0
            or self.max_candidates > 64
            or self.max_context > 512
            or self.max_raw_pinyin > 64
            or self.max_candidate_chars > 64
            or self.max_candidate_syllables > 16
            or self.hidden_dim % self.heads != 0
            or not 0.0 <= self.dropout < 1.0
            or not 0.0 <= self.selective_gate_threshold <= 10.0
        ):
            raise ValueError("invalid structured-v2 model configuration")

    def to_dict(self) -> dict[str, object]:
        self.validate()
        return {"schema_version": 2, **asdict(self)}

    @classmethod
    def from_dict(cls, value: dict[str, object]) -> "StructuredModelConfig":
        if value.get("schema_version") != 2:
            raise ValueError("unsupported structured model schema")
        config = cls(**{key: item for key, item in value.items() if key != "schema_version"})
        config.validate()
        return config


@dataclass(frozen=True)
class StructuredCandidate:
    stable_id: str
    text: str
    normalized_pinyin: str
    word_boundary_after: tuple[bool, ...]
    base_score: float
    generation_rank: int
    decoder_rank: int
    product_rank: int
    consumed_input_bytes: int
    lexical_covered_syllables: int
    total_syllables: int
    term_count: int
    correction_kind: str
    correction_cost: int
    correction_count: int


@dataclass(frozen=True)
class StructuredCase:
    case_id: str
    split: str
    source_group: str
    source_class: str
    context: str
    raw_pinyin: str
    target_stable_id: str
    candidates: tuple[StructuredCandidate, ...]
    baseline_index: int = 0
    baseline_target_rank: int | None = None


@dataclass(frozen=True)
class StructuredVocab:
    chars: dict[str, int]
    pinyin: dict[str, int]

    def to_dict(self) -> dict[str, object]:
        return {"schema_version": 1, "chars": self.chars, "pinyin": self.pinyin}


def load_structured_cases(path: Path) -> list[StructuredCase]:
    cases: list[StructuredCase] = []
    with path.open("r", encoding="utf-8") as handle:
        for line_number, line in enumerate(handle, 1):
            if not line.strip():
                continue
            value = json.loads(line)
            if value.get("schema") != "cnime-structured-rank-case-v2":
                raise ValueError(f"{path}:{line_number}: invalid schema")
            candidates = tuple(
                StructuredCandidate(
                    stable_id=str(item["stable_id"]),
                    text=str(item["text"]),
                    normalized_pinyin=str(item["normalized_pinyin"]),
                    word_boundary_after=tuple(bool(flag) for flag in item["word_boundary_after"]),
                    base_score=float(item["base_score"]),
                    generation_rank=int(item["generation_rank"]),
                    decoder_rank=int(item.get("decoder_rank", 0)),
                    product_rank=int(item.get("product_rank", 0)),
                    consumed_input_bytes=int(item["consumed_input_bytes"]),
                    lexical_covered_syllables=int(item["lexical_covered_syllables"]),
                    total_syllables=int(item["total_syllables"]),
                    term_count=int(item["term_count"]),
                    correction_kind=str(item["correction_kind"]),
                    correction_cost=int(item["correction_cost"]),
                    correction_count=int(item["correction_count"]),
                )
                for item in value["candidates"]
            )
            case = StructuredCase(
                case_id=str(value["case_id"]),
                split=str(value["split"]),
                source_group=str(value["source_group"]),
                source_class=str(value["source_class"]),
                context=str(value["context"]),
                raw_pinyin=str(value["raw_pinyin"]),
                target_stable_id=str(value["target_stable_id"]),
                candidates=candidates,
                baseline_index=int(value.get("baseline_index", 0)),
                baseline_target_rank=value.get("baseline_target_rank"),
            )
            validate_case(case, path, line_number)
            cases.append(case)
    if not cases:
        raise ValueError(f"{path}: dataset is empty")
    validate_split_isolation(cases, path)
    return cases


def validate_case(case: StructuredCase, path: Path, line_number: int) -> None:
    ids = [candidate.stable_id for candidate in case.candidates]
    if (
        not case.case_id
        or case.split not in {"train", "validation", "test"}
        or case.source_class not in {"licensed", "consented-deidentified", "local-private"}
        or len(case.context) > 512
        or not case.raw_pinyin
        or len(case.raw_pinyin) > 64
        or not case.raw_pinyin.isascii()
        or not case.raw_pinyin.isalpha()
        or not case.raw_pinyin.islower()
        or not 2 <= len(case.candidates) <= 64
        or len(ids) != len(set(ids))
        or case.target_stable_id not in ids
        or not -1 <= case.baseline_index < len(case.candidates)
        or (case.baseline_target_rank is not None and not 0 <= case.baseline_target_rank <= 64)
    ):
        raise ValueError(f"{path}:{line_number}: invalid structured case")
    previous_generation_rank = 0
    for candidate in case.candidates:
        syllables = candidate.normalized_pinyin.split()
        if (
            not candidate.text
            or len(candidate.text) > 64
            or not math.isfinite(candidate.base_score)
            or candidate.generation_rank <= previous_generation_rank
            or candidate.generation_rank > 128
            or not syllables
            or len(syllables) > 16
            or sum(map(len, syllables)) > 64
            or any(not syllable.isascii() or not syllable.isalpha() or not syllable.islower() for syllable in syllables)
            or len(syllables) != candidate.total_syllables
            or len(candidate.word_boundary_after) != candidate.total_syllables
            or not candidate.word_boundary_after[-1]
            or sum(candidate.word_boundary_after) != candidate.term_count
            or not 0 <= candidate.lexical_covered_syllables <= candidate.total_syllables
            or not 0 < candidate.consumed_input_bytes <= len(case.raw_pinyin)
            or not 0 <= candidate.decoder_rank <= 128
            or not 0 <= candidate.product_rank <= 128
            or not 0 <= candidate.correction_cost <= 65535
            or not 0 <= candidate.correction_count <= 255
            or candidate.correction_kind not in CORRECTION_IDS
            or (candidate.correction_count == 0) != (candidate.correction_cost == 0)
        ):
            raise ValueError(f"{path}:{line_number}: invalid candidate path")
        previous_generation_rank = candidate.generation_rank


def validate_split_isolation(cases: Sequence[StructuredCase], path: Path) -> None:
    groups: dict[str, str] = {}
    for case in cases:
        previous = groups.setdefault(case.source_group, case.split)
        if previous != case.split:
            raise ValueError(f"{path}: source group crosses splits")


def build_vocab(cases: Sequence[StructuredCase]) -> StructuredVocab:
    training = [case for case in cases if case.split == "train"]
    if not training:
        raise ValueError("dataset contains no training cases")
    chars = {value for case in training for value in case.context}
    chars.update(value for case in training for candidate in case.candidates for value in candidate.text)
    syllables = {
        value
        for case in training
        for candidate in case.candidates
        for value in candidate.normalized_pinyin.split()
    }
    char_vocab = {PAD: 0, UNK: 1, BOS: 2}
    pinyin_vocab = {PAD: 0, UNK: 1, BOS: 2}
    for value in sorted(chars):
        if value not in char_vocab:
            char_vocab[value] = len(char_vocab)
    for value in sorted(syllables):
        if value not in pinyin_vocab:
            pinyin_vocab[value] = len(pinyin_vocab)
    return StructuredVocab(char_vocab, pinyin_vocab)


class StructuredCollator:
    def __init__(self, vocab: StructuredVocab, config: StructuredModelConfig) -> None:
        config.validate()
        self.vocab = vocab
        self.config = config

    def __call__(self, cases: Sequence[StructuredCase]) -> dict[str, object]:
        if not cases:
            raise ValueError("cannot collate an empty batch")
        context_size = max(1, min(self.config.max_context, max(len(case.context) for case in cases)))
        raw_size = max(1, max(len(case.raw_pinyin) for case in cases))
        count = max(len(case.candidates) for case in cases)
        char_size = max(len(candidate.text) for case in cases for candidate in case.candidates)
        syllable_size = max(candidate.total_syllables for case in cases for candidate in case.candidates)
        context_rows: list[list[int]] = []
        context_lengths: list[int] = []
        raw_rows: list[list[int]] = []
        raw_lengths: list[int] = []
        candidate_rows: list[list[list[int]]] = []
        candidate_length_rows: list[list[int]] = []
        pinyin_rows: list[list[list[int]]] = []
        pinyin_length_rows: list[list[int]] = []
        boundary_rows: list[list[list[bool]]] = []
        correction_rows: list[list[int]] = []
        path_feature_rows: list[list[list[float]]] = []
        candidate_mask_rows: list[list[bool]] = []
        targets: list[int] = []
        for case in cases:
            context = list(case.context)[-self.config.max_context :] or [BOS]
            context_values = [self.vocab.chars.get(value, 1) for value in context]
            context_rows.append(context_values + [0] * (context_size - len(context_values)))
            context_lengths.append(len(context_values))
            raw_values = [ord(value) - ord("a") + 1 for value in case.raw_pinyin]
            raw_rows.append(raw_values + [0] * (raw_size - len(raw_values)))
            raw_lengths.append(len(raw_values))

            case_candidates: list[list[int]] = []
            case_candidate_lengths: list[int] = []
            case_pinyin: list[list[int]] = []
            case_pinyin_lengths: list[int] = []
            case_boundaries: list[list[bool]] = []
            case_corrections: list[int] = []
            case_features: list[list[float]] = []
            case_mask: list[bool] = []
            target_index = 0
            for column, candidate in enumerate(case.candidates):
                chars = list(candidate.text)
                syllables = candidate.normalized_pinyin.split()
                char_values = [self.vocab.chars.get(value, 1) for value in chars]
                pinyin_values = [self.vocab.pinyin.get(value, 1) for value in syllables]
                case_candidates.append(char_values + [0] * (char_size - len(char_values)))
                case_candidate_lengths.append(len(char_values))
                case_pinyin.append(pinyin_values + [0] * (syllable_size - len(pinyin_values)))
                case_pinyin_lengths.append(len(pinyin_values))
                case_boundaries.append(
                    list(candidate.word_boundary_after)
                    + [False] * (syllable_size - len(candidate.word_boundary_after))
                )
                case_corrections.append(CORRECTION_IDS[candidate.correction_kind])
                case_features.append(path_feature_values(case, candidate))
                case_mask.append(True)
                if candidate.stable_id == case.target_stable_id:
                    target_index = column
            missing = count - len(case.candidates)
            case_candidates.extend([[0] * char_size for _ in range(missing)])
            case_candidate_lengths.extend([1] * missing)
            case_pinyin.extend([[0] * syllable_size for _ in range(missing)])
            case_pinyin_lengths.extend([1] * missing)
            case_boundaries.extend([[False] * syllable_size for _ in range(missing)])
            case_corrections.extend([0] * missing)
            case_features.extend([[0.0] * PATH_FEATURE_DIM for _ in range(missing)])
            case_mask.extend([False] * missing)
            candidate_rows.append(case_candidates)
            candidate_length_rows.append(case_candidate_lengths)
            pinyin_rows.append(case_pinyin)
            pinyin_length_rows.append(case_pinyin_lengths)
            boundary_rows.append(case_boundaries)
            correction_rows.append(case_corrections)
            path_feature_rows.append(case_features)
            candidate_mask_rows.append(case_mask)
            targets.append(target_index)
        return {
            "context_ids": torch.tensor(context_rows, dtype=torch.long),
            "context_lengths": torch.tensor(context_lengths, dtype=torch.long),
            "raw_pinyin_ids": torch.tensor(raw_rows, dtype=torch.long),
            "raw_pinyin_lengths": torch.tensor(raw_lengths, dtype=torch.long),
            "candidate_ids": torch.tensor(candidate_rows, dtype=torch.long),
            "candidate_lengths": torch.tensor(candidate_length_rows, dtype=torch.long),
            "candidate_pinyin_ids": torch.tensor(pinyin_rows, dtype=torch.long),
            "candidate_pinyin_lengths": torch.tensor(pinyin_length_rows, dtype=torch.long),
            "word_boundary_after": torch.tensor(boundary_rows, dtype=torch.bool),
            "correction_ids": torch.tensor(correction_rows, dtype=torch.long),
            "path_features": torch.tensor(path_feature_rows, dtype=torch.float32),
            "candidate_mask": torch.tensor(candidate_mask_rows, dtype=torch.bool),
            "target_indices": torch.tensor(targets, dtype=torch.long),
            "baseline_indices": torch.tensor([case.baseline_index for case in cases], dtype=torch.long),
            "baseline_target_ranks": torch.tensor([case.baseline_target_rank if case.baseline_target_rank is not None else targets[index] + 1
                                                     for index, case in enumerate(cases)], dtype=torch.long),
        }


def path_feature_values(case: StructuredCase, candidate: StructuredCandidate) -> list[float]:
    signed_log = math.copysign(math.log1p(abs(candidate.base_score)), candidate.base_score)
    return [
        signed_log,
        1.0 / candidate.generation_rank,
        candidate.consumed_input_bytes / len(case.raw_pinyin),
        candidate.lexical_covered_syllables / candidate.total_syllables,
        candidate.term_count / 16.0,
        len(candidate.text) / 64.0,
        candidate.correction_cost / 8.0,
        candidate.correction_count / 2.0,
        0.0 if candidate.decoder_rank == 0 else 1.0 / candidate.decoder_rank,
        0.0 if candidate.product_rank == 0 else 1.0 / candidate.product_rank,
    ]


class StructuredRanker(nn.Module):
    def __init__(self, config: StructuredModelConfig) -> None:
        super().__init__()
        config.validate()
        self.config = config
        self.char_embedding = nn.Embedding(config.char_vocab_size, config.embedding_dim, padding_idx=0)
        self.pinyin_embedding = nn.Embedding(config.pinyin_vocab_size, config.embedding_dim, padding_idx=0)
        self.raw_embedding = nn.Embedding(config.raw_pinyin_vocab_size, config.embedding_dim, padding_idx=0)
        self.boundary_embedding = nn.Embedding(2, config.embedding_dim)
        self.correction_embedding = nn.Embedding(7, config.embedding_dim)
        self.context_position_embedding = nn.Embedding(config.max_context, config.embedding_dim)
        self.context_projection = nn.Linear(config.embedding_dim, config.hidden_dim)
        context_layer = nn.TransformerEncoderLayer(
            config.hidden_dim, config.heads, config.hidden_dim * 4, config.dropout,
            activation="gelu", batch_first=True
        )
        self.context_encoder = nn.TransformerEncoder(
            context_layer, config.layers, enable_nested_tensor=False
        )
        combined_dim = config.hidden_dim + config.embedding_dim * 4 + config.path_feature_dim
        self.candidate_projection = nn.Linear(combined_dim, config.hidden_dim)
        list_layer = nn.TransformerEncoderLayer(
            config.hidden_dim, config.heads, config.hidden_dim * 2, config.dropout,
            activation="gelu", batch_first=True
        )
        self.list_encoder = nn.TransformerEncoder(
            list_layer, 1, enable_nested_tensor=False
        )
        self.scorer = nn.Linear(config.hidden_dim, 1)

    @staticmethod
    def masked_mean(values: torch.Tensor, lengths: torch.Tensor) -> torch.Tensor:
        maximum = values.shape[-2]
        positions = torch.arange(maximum, device=values.device)
        mask = positions.view(*([1] * lengths.dim()), maximum) < lengths.unsqueeze(-1)
        return (values * mask.unsqueeze(-1)).sum(-2) / lengths.clamp(min=1).unsqueeze(-1)

    def forward(
        self, context_ids: torch.Tensor, context_lengths: torch.Tensor,
        raw_pinyin_ids: torch.Tensor, raw_pinyin_lengths: torch.Tensor,
        candidate_ids: torch.Tensor, candidate_lengths: torch.Tensor,
        candidate_pinyin_ids: torch.Tensor, candidate_pinyin_lengths: torch.Tensor,
        word_boundary_after: torch.Tensor, correction_ids: torch.Tensor,
        path_features: torch.Tensor, candidate_mask: torch.Tensor,
    ) -> torch.Tensor:
        context_positions = torch.arange(context_ids.shape[1], device=context_ids.device)
        context = self.context_projection(
            self.char_embedding(context_ids)
            + self.context_position_embedding(context_positions).unsqueeze(0)
        )
        context = self.context_encoder(context, src_key_padding_mask=context_ids.eq(0))
        indices = (context_lengths - 1).clamp(min=0).view(-1, 1, 1).expand(-1, 1, context.shape[-1])
        context = context.gather(1, indices).squeeze(1)
        raw = self.masked_mean(self.raw_embedding(raw_pinyin_ids), raw_pinyin_lengths)
        chars = self.masked_mean(self.char_embedding(candidate_ids), candidate_lengths)
        pinyin_values = self.pinyin_embedding(candidate_pinyin_ids) + self.boundary_embedding(
            word_boundary_after.long()
        )
        pinyin = self.masked_mean(pinyin_values, candidate_pinyin_lengths)
        count = candidate_ids.shape[1]
        combined = torch.cat([
            context.unsqueeze(1).expand(-1, count, -1),
            raw.unsqueeze(1).expand(-1, count, -1),
            chars, pinyin, self.correction_embedding(correction_ids), path_features,
        ], dim=-1)
        hidden = self.candidate_projection(combined)
        hidden = self.list_encoder(hidden, src_key_padding_mask=~candidate_mask)
        return self.scorer(hidden).squeeze(-1).masked_fill(~candidate_mask, -10_000.0)


class StructuredResidualRankerV3(nn.Module):
    """Sequence-aware residual ranker that keeps the generation order as an anchor."""

    BASELINE_RANK_WEIGHT = 2.0
    BASELINE_SCORE_WEIGHT = 0.05
    RESIDUAL_SCALE = 1.5

    def __init__(self, config: StructuredModelConfig) -> None:
        super().__init__()
        config.validate()
        if config.architecture != "transformer-residual-v3":
            raise ValueError("residual v3 requires transformer-residual-v3 architecture")
        self.config = config
        self.char_embedding = nn.Embedding(
            config.char_vocab_size, config.embedding_dim, padding_idx=0
        )
        self.pinyin_embedding = nn.Embedding(
            config.pinyin_vocab_size, config.embedding_dim, padding_idx=0
        )
        self.raw_embedding = nn.Embedding(
            config.raw_pinyin_vocab_size, config.embedding_dim, padding_idx=0
        )
        self.boundary_embedding = nn.Embedding(2, config.embedding_dim)
        self.correction_embedding = nn.Embedding(7, config.embedding_dim)
        self.context_position_embedding = nn.Embedding(
            config.max_context, config.embedding_dim
        )
        self.raw_position_embedding = nn.Embedding(
            config.max_raw_pinyin, config.embedding_dim
        )
        self.candidate_position_embedding = nn.Embedding(
            config.max_candidate_chars, config.embedding_dim
        )
        self.pinyin_position_embedding = nn.Embedding(
            config.max_candidate_syllables, config.embedding_dim
        )
        self.raw_pool_score = nn.Linear(config.embedding_dim, 1)
        self.candidate_pool_score = nn.Linear(config.embedding_dim, 1)
        self.pinyin_pool_score = nn.Linear(config.embedding_dim, 1)
        self.context_projection = nn.Linear(config.embedding_dim, config.hidden_dim)
        context_layer = nn.TransformerEncoderLayer(
            config.hidden_dim,
            config.heads,
            config.hidden_dim * 4,
            config.dropout,
            activation="gelu",
            batch_first=True,
        )
        self.context_encoder = nn.TransformerEncoder(
            context_layer, config.layers, enable_nested_tensor=False
        )
        self.context_query = nn.Linear(config.embedding_dim * 3, config.hidden_dim)
        self.boundary_projection = nn.Linear(config.embedding_dim * 4, config.embedding_dim)
        combined_dim = config.hidden_dim * 2 + config.embedding_dim * 5 + config.path_feature_dim
        self.candidate_projection = nn.Linear(combined_dim, config.hidden_dim)
        list_layer = nn.TransformerEncoderLayer(
            config.hidden_dim,
            config.heads,
            config.hidden_dim * 2,
            config.dropout,
            activation="gelu",
            batch_first=True,
        )
        self.list_encoder = nn.TransformerEncoder(
            list_layer, 1, enable_nested_tensor=False
        )
        self.residual_scorer = nn.Linear(config.hidden_dim, 1)

    @staticmethod
    def attentive_pool(
        values: torch.Tensor,
        lengths: torch.Tensor,
        scorer: nn.Linear,
    ) -> torch.Tensor:
        maximum = values.shape[-2]
        positions = torch.arange(maximum, device=values.device)
        mask = positions.view(*([1] * lengths.dim()), maximum) < lengths.unsqueeze(-1)
        logits = scorer(torch.tanh(values)).squeeze(-1).masked_fill(~mask, -10_000.0)
        weights = torch.softmax(logits, dim=-1)
        return (values * weights.unsqueeze(-1)).sum(-2)

    def forward(
        self,
        context_ids: torch.Tensor,
        context_lengths: torch.Tensor,
        raw_pinyin_ids: torch.Tensor,
        raw_pinyin_lengths: torch.Tensor,
        candidate_ids: torch.Tensor,
        candidate_lengths: torch.Tensor,
        candidate_pinyin_ids: torch.Tensor,
        candidate_pinyin_lengths: torch.Tensor,
        word_boundary_after: torch.Tensor,
        correction_ids: torch.Tensor,
        path_features: torch.Tensor,
        candidate_mask: torch.Tensor,
    ) -> torch.Tensor:
        context_positions = torch.arange(context_ids.shape[1], device=context_ids.device)
        context_chars = self.char_embedding(context_ids)
        context = self.context_projection(
            context_chars + self.context_position_embedding(context_positions).unsqueeze(0)
        )
        context = self.context_encoder(context, src_key_padding_mask=context_ids.eq(0))
        last_indices = (context_lengths - 1).clamp(min=0)
        hidden_indices = last_indices.view(-1, 1, 1).expand(-1, 1, context.shape[-1])
        last_context = context.gather(1, hidden_indices).squeeze(1)
        char_indices = last_indices.view(-1, 1, 1).expand(-1, 1, context_chars.shape[-1])
        last_context_char = context_chars.gather(1, char_indices).squeeze(1)

        raw_positions = torch.arange(raw_pinyin_ids.shape[1], device=raw_pinyin_ids.device)
        raw_values = self.raw_embedding(raw_pinyin_ids) + self.raw_position_embedding(
            raw_positions
        ).unsqueeze(0)
        raw = self.attentive_pool(raw_values, raw_pinyin_lengths, self.raw_pool_score)

        candidate_positions = torch.arange(candidate_ids.shape[2], device=candidate_ids.device)
        candidate_values = self.char_embedding(candidate_ids) + self.candidate_position_embedding(
            candidate_positions
        ).view(1, 1, -1, self.config.embedding_dim)
        chars = self.attentive_pool(
            candidate_values, candidate_lengths, self.candidate_pool_score
        )

        pinyin_positions = torch.arange(
            candidate_pinyin_ids.shape[2], device=candidate_pinyin_ids.device
        )
        pinyin_values = (
            self.pinyin_embedding(candidate_pinyin_ids)
            + self.pinyin_position_embedding(pinyin_positions).view(
                1, 1, -1, self.config.embedding_dim
            )
            + self.boundary_embedding(word_boundary_after.long())
        )
        pinyin = self.attentive_pool(
            pinyin_values, candidate_pinyin_lengths, self.pinyin_pool_score
        )

        count = candidate_ids.shape[1]
        raw_expanded = raw.unsqueeze(1).expand(-1, count, -1)
        query = self.context_query(torch.cat([raw_expanded, chars, pinyin], dim=-1))
        attention_logits = torch.matmul(query, context.transpose(1, 2)) / math.sqrt(
            self.config.hidden_dim
        )
        attention_logits = attention_logits.masked_fill(
            context_ids.eq(0).unsqueeze(1), -10_000.0
        )
        attended_context = torch.matmul(torch.softmax(attention_logits, dim=-1), context)

        first_candidate_char = self.char_embedding(candidate_ids[:, :, 0])
        left = last_context_char.unsqueeze(1).expand(-1, count, -1)
        boundary = self.boundary_projection(
            torch.cat(
                [left, first_candidate_char, left * first_candidate_char, (left - first_candidate_char).abs()],
                dim=-1,
            )
        )
        combined = torch.cat(
            [
                last_context.unsqueeze(1).expand(-1, count, -1),
                attended_context,
                raw_expanded,
                chars,
                pinyin,
                self.correction_embedding(correction_ids),
                boundary,
                path_features,
            ],
            dim=-1,
        )
        hidden = self.candidate_projection(combined)
        hidden = self.list_encoder(hidden, src_key_padding_mask=~candidate_mask)
        residual = self.RESIDUAL_SCALE * torch.tanh(self.residual_scorer(hidden).squeeze(-1))
        baseline = (
            self.BASELINE_RANK_WEIGHT * path_features[:, :, 1]
            + self.BASELINE_SCORE_WEIGHT * path_features[:, :, 0]
        )
        return (baseline + residual).masked_fill(~candidate_mask, -10_000.0)


def build_structured_ranker(config: StructuredModelConfig) -> nn.Module:
    if config.architecture == "transformer-residual-v3":
        return StructuredResidualRankerV3(config)
    return StructuredRanker(config)


TENSOR_INPUT_NAMES = (
    "context_ids", "context_lengths", "raw_pinyin_ids", "raw_pinyin_lengths",
    "candidate_ids", "candidate_lengths", "candidate_pinyin_ids",
    "candidate_pinyin_lengths", "word_boundary_after", "correction_ids",
    "path_features", "candidate_mask",
)


def tensor_inputs(batch: dict[str, object]) -> tuple[torch.Tensor, ...]:
    return tuple(batch[name] for name in TENSOR_INPUT_NAMES)
