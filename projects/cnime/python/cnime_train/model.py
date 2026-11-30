from __future__ import annotations

from dataclasses import asdict, dataclass

import torch
from torch import nn


@dataclass(frozen=True)
class ModelConfig:
    architecture: str
    char_vocab_size: int
    pinyin_vocab_size: int
    embedding_dim: int = 128
    hidden_dim: int = 256
    layers: int = 2
    heads: int = 4
    dropout: float = 0.1
    max_context: int = 64
    max_pinyin: int = 16
    max_candidate_chars: int = 8
    max_candidates: int = 16
    base_feature_dim: int = 2

    def validate(self) -> None:
        if self.architecture not in {"gru", "transformer"}:
            raise ValueError("architecture must be gru or transformer")
        if min(
            self.char_vocab_size,
            self.pinyin_vocab_size,
            self.embedding_dim,
            self.hidden_dim,
            self.layers,
            self.max_context,
            self.max_pinyin,
            self.max_candidate_chars,
            self.max_candidates,
            self.base_feature_dim,
        ) <= 0:
            raise ValueError("model dimensions must be positive")
        if self.base_feature_dim not in {2, 9}:
            raise ValueError("base_feature_dim must be 2 or 9")
        if self.architecture == "transformer" and self.hidden_dim % self.heads != 0:
            raise ValueError("hidden_dim must be divisible by heads")
        if not 0.0 <= self.dropout < 1.0:
            raise ValueError("dropout must be in [0, 1)")

    def to_dict(self) -> dict[str, object]:
        return {"schema_version": 1, **asdict(self)}

    @classmethod
    def from_dict(cls, value: dict[str, object]) -> "ModelConfig":
        if value.get("schema_version") != 1:
            raise ValueError("unsupported model config schema")
        fields = {key: item for key, item in value.items() if key != "schema_version"}
        config = cls(**fields)
        config.validate()
        return config


class Ranker(nn.Module):
    def __init__(self, config: ModelConfig) -> None:
        super().__init__()
        config.validate()
        self.config = config
        self.char_embedding = nn.Embedding(
            config.char_vocab_size, config.embedding_dim, padding_idx=0
        )
        self.pinyin_embedding = nn.Embedding(
            config.pinyin_vocab_size, config.embedding_dim, padding_idx=0
        )
        if config.architecture == "gru":
            self.context_input = nn.Identity()
            self.context_encoder = nn.GRU(
                config.embedding_dim,
                config.hidden_dim,
                num_layers=config.layers,
                batch_first=True,
                dropout=config.dropout if config.layers > 1 else 0.0,
            )
            context_output_dim = config.hidden_dim
        else:
            self.context_input = nn.Linear(config.embedding_dim, config.hidden_dim)
            encoder_layer = nn.TransformerEncoderLayer(
                d_model=config.hidden_dim,
                nhead=config.heads,
                dim_feedforward=config.hidden_dim * 4,
                dropout=config.dropout,
                activation="gelu",
                batch_first=True,
                norm_first=False,
            )
            self.context_encoder = nn.TransformerEncoder(
                encoder_layer, num_layers=config.layers, enable_nested_tensor=False
            )
            self.position_embedding = nn.Embedding(config.max_context, config.hidden_dim)
            context_output_dim = config.hidden_dim
        self.candidate_projection = nn.Linear(config.embedding_dim, context_output_dim)
        scorer_input = (
            context_output_dim
            + config.embedding_dim
            + config.embedding_dim
            + context_output_dim
            + config.base_feature_dim
        )
        self.scorer = nn.Sequential(
            nn.Linear(scorer_input, config.hidden_dim),
            nn.GELU(),
            nn.Dropout(config.dropout),
            nn.Linear(config.hidden_dim, 1),
        )

    def encode_context(
        self, context_ids: torch.Tensor, context_lengths: torch.Tensor
    ) -> torch.Tensor:
        embedded = self.char_embedding(context_ids)
        if self.config.architecture == "gru":
            initial_state = embedded.new_zeros(
                (self.config.layers, embedded.shape[0], self.config.hidden_dim)
            )
            output, _ = self.context_encoder(embedded, initial_state)
        else:
            sequence_length = context_ids.shape[1]
            positions = torch.arange(sequence_length, device=context_ids.device).unsqueeze(0)
            hidden = self.context_input(embedded) + self.position_embedding(positions)
            padding_mask = context_ids.eq(0)
            output = self.context_encoder(hidden, src_key_padding_mask=padding_mask)
        indices = (context_lengths - 1).clamp(min=0).view(-1, 1, 1)
        indices = indices.expand(-1, 1, output.shape[-1])
        return output.gather(1, indices).squeeze(1)

    @staticmethod
    def masked_mean(embedded: torch.Tensor, lengths: torch.Tensor) -> torch.Tensor:
        maximum = embedded.shape[-2]
        positions = torch.arange(maximum, device=embedded.device)
        mask = positions.view(*([1] * (lengths.dim())), maximum) < lengths.unsqueeze(-1)
        weighted = embedded * mask.unsqueeze(-1).to(embedded.dtype)
        denominator = lengths.clamp(min=1).unsqueeze(-1).to(embedded.dtype)
        return weighted.sum(dim=-2) / denominator

    def forward(
        self,
        context_ids: torch.Tensor,
        context_lengths: torch.Tensor,
        pinyin_ids: torch.Tensor,
        pinyin_lengths: torch.Tensor,
        candidate_ids: torch.Tensor,
        candidate_lengths: torch.Tensor,
        base_features: torch.Tensor,
        candidate_mask: torch.Tensor,
    ) -> torch.Tensor:
        context = self.encode_context(context_ids, context_lengths)
        pinyin = self.masked_mean(self.pinyin_embedding(pinyin_ids), pinyin_lengths)
        candidate = self.masked_mean(
            self.char_embedding(candidate_ids), candidate_lengths
        )
        candidate_projected = self.candidate_projection(candidate)
        count = candidate_ids.shape[1]
        context_expanded = context.unsqueeze(1).expand(-1, count, -1)
        pinyin_expanded = pinyin.unsqueeze(1).expand(-1, count, -1)
        interaction = context_expanded * candidate_projected
        combined = torch.cat(
            [
                context_expanded,
                pinyin_expanded,
                candidate,
                interaction,
                base_features,
            ],
            dim=-1,
        )
        scores = self.scorer(combined).squeeze(-1)
        return scores.masked_fill(~candidate_mask, -10_000.0)


def parameter_count(model: nn.Module) -> int:
    return sum(parameter.numel() for parameter in model.parameters())
