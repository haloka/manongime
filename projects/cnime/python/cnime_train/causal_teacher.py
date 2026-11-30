from __future__ import annotations

import math
from dataclasses import asdict, dataclass

import torch
from torch import nn


@dataclass(frozen=True)
class CausalTeacherConfig:
    vocabulary_size: int
    domain_count: int
    embedding_dim: int = 128
    model_dim: int = 256
    layers: int = 4
    heads: int = 4
    feedforward_dim: int = 768
    dropout: float = 0.1
    max_context: int = 16

    def validate(self) -> None:
        if min(
            self.vocabulary_size,
            self.domain_count,
            self.embedding_dim,
            self.model_dim,
            self.layers,
            self.heads,
            self.feedforward_dim,
            self.max_context,
        ) <= 0:
            raise ValueError("causal teacher dimensions must be positive")
        if self.model_dim % self.heads:
            raise ValueError("model_dim must be divisible by heads")
        if not 0.0 <= self.dropout < 1.0:
            raise ValueError("dropout must be in [0, 1)")

    @property
    def pad_id(self) -> int:
        return self.vocabulary_size

    def to_dict(self) -> dict[str, object]:
        return {
            "schema": "cnime-causal-transformer-config-v1",
            "schema_version": 1,
            **asdict(self),
            "pad_id": self.pad_id,
        }

    @classmethod
    def from_dict(cls, value: dict[str, object]) -> "CausalTeacherConfig":
        if (
            value.get("schema") != "cnime-causal-transformer-config-v1"
            or value.get("schema_version") != 1
        ):
            raise ValueError("unsupported causal teacher config")
        fields = {
            key: item
            for key, item in value.items()
            if key not in {"schema", "schema_version", "pad_id"}
        }
        config = cls(**fields)
        config.validate()
        if int(value.get("pad_id", -1)) != config.pad_id:
            raise ValueError("causal teacher pad_id does not match vocabulary")
        return config


class CausalTransformerTeacher(nn.Module):
    def __init__(self, config: CausalTeacherConfig) -> None:
        super().__init__()
        config.validate()
        self.config = config
        self.token_embedding = nn.Embedding(
            config.vocabulary_size + 1,
            config.embedding_dim,
            padding_idx=config.pad_id,
        )
        self.input_projection = nn.Linear(
            config.embedding_dim, config.model_dim, bias=False
        )
        self.position_embedding = nn.Embedding(
            config.max_context, config.model_dim
        )
        self.domain_embedding = nn.Embedding(
            config.domain_count, config.model_dim
        )
        layer = nn.TransformerEncoderLayer(
            d_model=config.model_dim,
            nhead=config.heads,
            dim_feedforward=config.feedforward_dim,
            dropout=config.dropout,
            activation="gelu",
            batch_first=True,
            norm_first=True,
        )
        self.encoder = nn.TransformerEncoder(
            layer, num_layers=config.layers, enable_nested_tensor=False
        )
        self.output_norm = nn.LayerNorm(config.model_dim)
        self.output_projection = nn.Linear(
            config.model_dim, config.embedding_dim, bias=False
        )
        self.token_bias = nn.Parameter(torch.zeros(config.vocabulary_size))
        self.logit_scale = nn.Parameter(torch.tensor(math.log(5.0)))
        self.reset_parameters()

    def reset_parameters(self) -> None:
        nn.init.normal_(self.token_embedding.weight, std=0.02)
        with torch.no_grad():
            self.token_embedding.weight[self.config.pad_id].zero_()
        nn.init.normal_(self.position_embedding.weight, std=0.02)
        nn.init.normal_(self.domain_embedding.weight, std=0.02)

    def encode(
        self,
        contexts: torch.Tensor,
        lengths: torch.Tensor,
        domains: torch.Tensor,
    ) -> torch.Tensor:
        if contexts.ndim != 2 or contexts.shape[1] != self.config.max_context:
            raise ValueError("contexts have the wrong shape")
        positions = torch.arange(
            contexts.shape[1], device=contexts.device
        ).unsqueeze(0)
        padding_mask = positions >= lengths.unsqueeze(1)
        encoded = self.input_projection(self.token_embedding(contexts))
        encoded = encoded + self.position_embedding(positions)
        encoded = encoded + self.domain_embedding(domains).unsqueeze(1)
        encoded = self.encoder(
            encoded, src_key_padding_mask=padding_mask
        )
        row_indices = torch.arange(contexts.shape[0], device=contexts.device)
        last_indices = (lengths - 1).clamp(min=0)
        pooled = encoded[row_indices, last_indices]
        return nn.functional.normalize(
            self.output_projection(self.output_norm(pooled)), dim=-1
        )

    def candidate_scores(
        self, encoded: torch.Tensor, candidate_ids: torch.Tensor
    ) -> torch.Tensor:
        candidates = nn.functional.normalize(
            self.token_embedding(candidate_ids), dim=-1
        )
        scale = self.logit_scale.exp().clamp(max=30.0)
        return scale * (encoded @ candidates.t()) + self.token_bias[candidate_ids]

    def row_candidate_scores(
        self, encoded: torch.Tensor, candidate_ids: torch.Tensor
    ) -> torch.Tensor:
        candidates = nn.functional.normalize(
            self.token_embedding(candidate_ids), dim=-1
        )
        scale = self.logit_scale.exp().clamp(max=30.0)
        return (
            scale * torch.einsum("bd,bkd->bk", encoded, candidates)
            + self.token_bias[candidate_ids]
        )

    def full_scores(self, encoded: torch.Tensor) -> torch.Tensor:
        candidates = nn.functional.normalize(
            self.token_embedding.weight[: self.config.vocabulary_size], dim=-1
        )
        scale = self.logit_scale.exp().clamp(max=30.0)
        return scale * (encoded @ candidates.t()) + self.token_bias
