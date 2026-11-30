"""Minimal NumPy/ONNX G2PW inference for offline lexicon construction.

The upstream package routes ONNX inference through PyTorch's DataLoader.  CNIME
only needs deterministic build-time inference, so this module keeps the
published preprocessing and model inputs while avoiding the PyTorch runtime.
"""

from __future__ import annotations

import importlib.metadata
import importlib.util
import json
import re
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable

try:
    import numpy as np
    import onnxruntime
    from transformers import BertTokenizer
except ModuleNotFoundError:
    # The normal training/test environment intentionally does not carry the
    # 600 MiB build-time G2PW stack. Pure preprocessing helpers remain usable.
    np = None  # type: ignore[assignment]
    onnxruntime = None  # type: ignore[assignment]
    BertTokenizer = object  # type: ignore[assignment,misc]


_ASCII_WORD = re.compile(r"^[a-zA-Z0-9]+")
_WORDPIECE_PREFIX = re.compile(r"^##")


@dataclass(frozen=True)
class Pronunciation:
    pinyin: tuple[str | None, ...]
    confidence: tuple[float | None, ...]


def _package_resource(name: str) -> Path:
    distribution = importlib.metadata.distribution("g2pw")
    path = Path(distribution.locate_file(f"g2pw/{name}"))
    if not path.is_file():
        raise FileNotFoundError(f"missing g2pw package resource: {path}")
    return path


def _load_config(path: Path):
    spec = importlib.util.spec_from_file_location("cnime_g2pw_config", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load G2PW config: {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _wordize_and_map(text: str) -> tuple[list[str], list[int | None], list[tuple[int, int]]]:
    words: list[str] = []
    text_to_word: list[int | None] = []
    word_to_text: list[tuple[int, int]] = []
    remaining = text
    while remaining:
        spaces = re.match(r"^ +", remaining)
        if spaces:
            length = len(spaces.group(0))
            text_to_word.extend([None] * length)
            remaining = remaining[length:]
            continue
        ascii_word = _ASCII_WORD.match(remaining)
        word = ascii_word.group(0) if ascii_word else remaining[0]
        start = len(text_to_word)
        end = start + len(word)
        word_to_text.append((start, end))
        text_to_word.extend([len(words)] * len(word))
        words.append(word)
        remaining = remaining[len(word):]
    return words, text_to_word, word_to_text


def _tokenize_and_map(
    tokenizer: BertTokenizer, text: str
) -> tuple[list[str], list[int | None], list[tuple[int, int]]]:
    words, text_to_word, word_to_text = _wordize_and_map(text)
    tokens: list[str] = []
    token_to_text: list[tuple[int, int]] = []
    for word, (word_start, word_end) in zip(words, word_to_text):
        pieces = tokenizer.tokenize(word)
        if not pieces or pieces == ["[UNK]"]:
            pieces = ["[UNK]"]
            token_to_text.append((word_start, word_end))
        else:
            current = word_start
            for piece in pieces:
                length = len(_WORDPIECE_PREFIX.sub("", piece))
                token_to_text.append((current, current + length))
                current += length
        tokens.extend(pieces)
    text_to_token = list(text_to_word)
    for token_index, (start, end) in enumerate(token_to_text):
        for position in range(start, end):
            text_to_token[position] = token_index
    return tokens, text_to_token, token_to_text


def _truncate(
    text: str,
    query: int,
    tokens: list[str],
    text_to_token: list[int | None],
    token_to_text: list[tuple[int, int]],
    maximum_tokens: int = 510,
) -> tuple[str, int, list[str], list[int | None]]:
    if len(tokens) <= maximum_tokens:
        return text, query, tokens, text_to_token
    token_position = text_to_token[query]
    if token_position is None:
        raise ValueError("G2PW query points at whitespace")
    start_token = max(0, token_position - maximum_tokens // 2)
    end_token = min(len(tokens), start_token + maximum_tokens)
    start_token = max(0, end_token - maximum_tokens)
    start_text = token_to_text[start_token][0]
    end_text = token_to_text[end_token - 1][1]
    mapped = [
        value - start_token if value is not None else None
        for value in text_to_token[start_text:end_text]
    ]
    return text[start_text:end_text], query - start_text, tokens[start_token:end_token], mapped


class G2PWOnnx:
    def __init__(self, model_dir: Path, vocab_path: Path, threads: int = 2) -> None:
        if np is None or onnxruntime is None:
            raise RuntimeError("requirements-g2pw.txt must be installed in the G2PW environment")
        self.model_dir = model_dir.resolve(strict=True)
        self.vocab_path = vocab_path.resolve(strict=True)
        config = _load_config(self.model_dir / "config.py")
        self.window_size = int(getattr(config, "window_size", 32))
        self.use_mask = bool(getattr(config, "use_mask", True))
        # transformers 5 renamed the constructor argument from vocab_file to
        # vocab. Passing the old name silently creates a five-token vocabulary.
        self.tokenizer = BertTokenizer(vocab=str(self.vocab_path), do_lower_case=True)
        if self.tokenizer.vocab_size < 20_000:
            raise ValueError("BERT tokenizer vocabulary was not loaded")

        polyphonic = self._read_pairs(self.model_dir / "POLYPHONIC_CHARS.txt")
        monophonic = self._read_pairs(self.model_dir / "MONOPHONIC_CHARS.txt")
        self.labels = sorted({phoneme for _, phoneme in polyphonic})
        label_ids = {label: index for index, label in enumerate(self.labels)}
        self.char_to_label_ids: dict[str, list[int]] = {}
        for char, phoneme in polyphonic:
            self.char_to_label_ids.setdefault(char, []).append(label_ids[phoneme])
        self.chars = sorted(self.char_to_label_ids)
        self.char_ids = {char: index for index, char in enumerate(self.chars)}
        self.monophonic = dict(monophonic)

        self.bopomofo_to_pinyin = json.loads(
            _package_resource("bopomofo_to_pinyin_wo_tune_dict.json").read_text(encoding="utf-8")
        )
        self.simplified_to_traditional = dict(
            line.split("\t", 1)
            for line in _package_resource("bert-base-chinese_s2t_dict.txt")
            .read_text(encoding="utf-8")
            .splitlines()
            if "\t" in line
        )

        options = onnxruntime.SessionOptions()
        options.graph_optimization_level = onnxruntime.GraphOptimizationLevel.ORT_ENABLE_ALL
        options.execution_mode = onnxruntime.ExecutionMode.ORT_SEQUENTIAL
        options.intra_op_num_threads = max(1, min(2, threads))
        options.inter_op_num_threads = 1
        self.session = onnxruntime.InferenceSession(
            str(self.model_dir / "g2pw.onnx"),
            sess_options=options,
            providers=["CPUExecutionProvider"],
        )

    @staticmethod
    def _read_pairs(path: Path) -> list[tuple[str, str]]:
        return [
            tuple(line.split("\t", 1))  # type: ignore[misc]
            for line in path.read_text(encoding="utf-8").splitlines()
            if "\t" in line
        ]

    def _to_pinyin(self, bopomofo: str) -> str | None:
        if not bopomofo or bopomofo[-1] not in "12345":
            return None
        component = self.bopomofo_to_pinyin.get(bopomofo[:-1])
        return f"{component}{bopomofo[-1]}" if component else None

    def _convert_text(self, text: str) -> str:
        converted = "".join(self.simplified_to_traditional.get(char, char) for char in text)
        if len(converted) != len(text):
            raise ValueError("simplified-to-traditional conversion changed character alignment")
        return converted

    def _encode_query(self, text: str, query: int) -> dict[str, np.ndarray]:
        start = max(0, query - self.window_size // 2)
        end = min(len(text), query + self.window_size // 2)
        text = text[start:end].lower()
        query -= start
        tokens, text_to_token, token_to_text = _tokenize_and_map(self.tokenizer, text)
        text, query, tokens, text_to_token = _truncate(
            text, query, tokens, text_to_token, token_to_text
        )
        position = text_to_token[query]
        if position is None:
            raise ValueError("G2PW query could not be aligned to a BERT token")
        char = text[query]
        allowed = self.char_to_label_ids[char]
        mask = np.zeros(len(self.labels), dtype=np.float32)
        mask[allowed if self.use_mask else slice(None)] = 1.0
        processed = ["[CLS]", *tokens, "[SEP]"]
        return {
            "input_ids": np.asarray(self.tokenizer.convert_tokens_to_ids(processed), dtype=np.int64),
            "token_type_ids": np.zeros(len(processed), dtype=np.int64),
            "attention_mask": np.ones(len(processed), dtype=np.int64),
            "phoneme_mask": mask,
            "char_ids": np.asarray(self.char_ids[char], dtype=np.int64),
            "position_ids": np.asarray(position + 1, dtype=np.int64),
        }

    @staticmethod
    def _batch(rows: list[dict[str, np.ndarray]]) -> dict[str, np.ndarray]:
        maximum = max(len(row["input_ids"]) for row in rows)
        result: dict[str, np.ndarray] = {}
        for name in ("input_ids", "token_type_ids", "attention_mask"):
            values = np.zeros((len(rows), maximum), dtype=np.int64)
            for index, row in enumerate(rows):
                values[index, : len(row[name])] = row[name]
            result[name] = values
        result["phoneme_mask"] = np.stack([row["phoneme_mask"] for row in rows])
        result["char_ids"] = np.asarray([row["char_ids"].item() for row in rows], dtype=np.int64)
        result["position_ids"] = np.asarray(
            [row["position_ids"].item() for row in rows], dtype=np.int64
        )
        return result

    def convert(
        self,
        sentences: Iterable[str],
        batch_size: int = 64,
        query_positions: Iterable[Iterable[int]] | None = None,
    ) -> list[Pronunciation]:
        originals = list(sentences)
        converted = [self._convert_text(sentence) for sentence in originals]
        selected_positions = (
            [set(positions) for positions in query_positions]
            if query_positions is not None
            else None
        )
        if selected_positions is not None and len(selected_positions) != len(originals):
            raise ValueError("query_positions length must match sentences")
        values: list[list[str | None]] = []
        confidences: list[list[float | None]] = []
        queries: list[tuple[int, int]] = []
        encoded: list[dict[str, np.ndarray]] = []
        for sentence_index, sentence in enumerate(converted):
            row: list[str | None] = []
            confidence_row: list[float | None] = []
            for position, char in enumerate(sentence):
                if (
                    selected_positions is not None
                    and position not in selected_positions[sentence_index]
                ):
                    row.append(None)
                    confidence_row.append(None)
                    continue
                if char in self.char_to_label_ids:
                    row.append(None)
                    confidence_row.append(None)
                    queries.append((sentence_index, position))
                    encoded.append(self._encode_query(sentence, position))
                else:
                    row.append(self._to_pinyin(self.monophonic.get(char, "")))
                    confidence_row.append(1.0 if row[-1] else None)
            values.append(row)
            confidences.append(confidence_row)

        for offset in range(0, len(encoded), batch_size):
            batch = self._batch(encoded[offset : offset + batch_size])
            probabilities = self.session.run(None, batch)[0]
            predictions = np.argmax(probabilities, axis=1)
            for local_index, prediction in enumerate(predictions):
                sentence_index, position = queries[offset + local_index]
                values[sentence_index][position] = self._to_pinyin(self.labels[int(prediction)])
                confidences[sentence_index][position] = float(
                    probabilities[local_index, int(prediction)]
                )
        return [
            Pronunciation(tuple(pinyin), tuple(confidence))
            for pinyin, confidence in zip(values, confidences)
        ]
