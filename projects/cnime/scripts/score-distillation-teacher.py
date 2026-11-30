"""Teacher scores for candidate-level distillation (docs/106).

Reads traced Host replays of build-distillation-requests.py requests and writes one record per
request: the editor context, the candidates the student must rank (the current first plus the best
--top-k by unit n-gram evidence, the Host's neural selection rule) and the teacher's log P(candidate |
context). The teacher is a causal language model loaded locally (Qwen3.5 base; never shipped). With
--precision int8 its linear layers use bitsandbytes LLM.int8() vector-wise quantization on CUDA.
Requests the decision layer leaves alone (dictionary-held, homepage-locked, unscored first) and
requests with fewer than two candidates are skipped. Finished output is never overwritten.
"""
from __future__ import annotations

import argparse
import glob
import hashlib
import json
from pathlib import Path
import re
import time

import torch
from transformers import AutoModelForCausalLM, AutoTokenizer

HAN = re.compile(r"[㐀-䶿一-鿿]")
SENTENCE_END = set("。！？!?；;…\n")


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def context_text(context: str, limit: int = 64) -> str:
    """Last `limit` Han characters; sentence ends become 。 and other non-Han runs one ，."""
    kept = []
    for character in context:
        if HAN.fullmatch(character):
            kept.append(character)
        elif character in SENTENCE_END:
            kept.append("。")
        elif kept and kept[-1] != "，":
            kept.append("，")
    text = "".join(kept)
    han = [i for i, c in enumerate(text) if HAN.fullmatch(c)]
    return text[han[-limit]:] if len(han) > limit else text


def chosen_texts(candidates, top_k: int) -> list[str]:
    order = sorted(range(len(candidates)), key=lambda i: (
        -(candidates[i]["lexical"] + candidates[i]["language"] + candidates[i]["association"]), i))
    return [candidates[i]["text"] for i in sorted(set(order[:top_k]) | {0})]


class Teacher:
    def __init__(self, model_dir: Path, precision: str):
        path = model_dir if (model_dir / "config.json").exists() else next(
            Path(p) for p in sorted(glob.glob(str(model_dir / "*" / "config.json")))).parent
        self.path = path
        self.tokenizer = AutoTokenizer.from_pretrained(path)
        kwargs = {"dtype": torch.float32}
        if precision == "int8":
            from transformers import BitsAndBytesConfig
            kwargs = {"quantization_config": BitsAndBytesConfig(load_in_8bit=True, llm_int8_threshold=6.0),
                      "device_map": {"": 0}, "dtype": torch.float16}
        self.model = AutoModelForCausalLM.from_pretrained(path, **kwargs).eval()
        if precision != "int8":
            self.model.to("cuda")
        self.device = next(self.model.parameters()).device
        self.decoder, self.head = self.model.get_decoder(), self.model.get_output_embeddings()
        self.start = self.tokenizer("\n", add_special_tokens=False)["input_ids"]
        self.pad = self.tokenizer.pad_token_id if self.tokenizer.pad_token_id is not None else 0
        self.cache: dict[str, list[int]] = {}

    def ids(self, text: str) -> list[int]:
        if text not in self.cache:
            self.cache[text] = self.tokenizer(text, add_special_tokens=False)["input_ids"] if text else []
        return self.cache[text]

    @torch.no_grad()
    def score_many(self, requests, max_tokens: int = 512):
        """[(context, [texts])] -> [[log P(text | context)]]; length-sorted rows packed into batches of
        at most max_tokens padded tokens; the output layer only runs at candidate positions."""
        rows = []
        for r, (context, texts) in enumerate(requests):
            prefix = self.start + self.ids(context)
            for t, text in enumerate(texts):
                rows.append((r, t, prefix + self.ids(text), len(prefix)))
        out = [[0.0] * len(texts) for _, texts in requests]
        rows.sort(key=lambda row: len(row[2]))
        i = 0
        while i < len(rows):
            j = i + 1
            while j < len(rows) and (j - i + 1) * len(rows[j][2]) <= max_tokens:
                j += 1
            chunk = rows[i:j]
            width = max(len(row[2]) for row in chunk)
            ids = torch.full((len(chunk), width), self.pad, dtype=torch.long)
            mask = torch.zeros((len(chunk), width), dtype=torch.long)
            for k, (_, _, sequence, _) in enumerate(chunk):
                ids[k, :len(sequence)] = torch.tensor(sequence)
                mask[k, :len(sequence)] = 1
            ids, mask = ids.to(self.device), mask.to(self.device)
            hidden = self.decoder(input_ids=ids, attention_mask=mask).last_hidden_state
            index, positions, targets = [], [], []
            for k, (_, _, sequence, begin) in enumerate(chunk):
                for position in range(begin - 1, len(sequence) - 1):
                    index.append(k)
                    positions.append(position)
                    targets.append(sequence[position + 1])
            index = torch.tensor(index, device=self.device)
            logits = self.head(hidden[index, torch.tensor(positions, device=self.device)]).float()
            token = torch.log_softmax(logits, dim=-1).gather(1, torch.tensor(targets, device=self.device)[:, None])[:, 0]
            sums = torch.zeros(len(chunk), device=self.device).index_add_(0, index, token).tolist()
            for k, (r, t, _, _) in enumerate(chunk):
                out[r][t] = sums[k]
            i = j
        return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--teacher", type=Path, required=True)
    parser.add_argument("--precision", choices=["int8", "fp32"], default="int8")
    parser.add_argument("--run", action="append", required=True, help="RUN_DIR=CASES_FILE")
    parser.add_argument("--top-k", type=int, default=16)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    teacher = Teacher(args.teacher, args.precision)
    started, records = time.time(), []
    sources = []
    for item in args.run:
        run, cases_path = (Path(part) for part in item.split("=", 1))
        cases = {}
        for line in cases_path.read_text(encoding="utf-8").splitlines():
            row = json.loads(line)
            if row.get("split") != "distillation-train":
                raise ValueError("teacher records may only be built from distillation-train requests")
            cases[(row["raw_pinyin"], row["context"])] = row
        sources.append({"run": str(run.resolve()), "cases_sha256": digest(cases_path)})
        traces = []
        for line in (run / "host.stdout.log").read_text(encoding="utf-8").splitlines():
            if line.startswith("trace=language_decision "):
                trace = json.loads(line.split(" ", 2)[2])
                if (trace["base_scored"] and not trace.get("held_by_dictionary") and not trace.get("homepage_locked")
                        and len(trace["candidates"]) >= 2 and (trace["raw"], trace["context"]) in cases):
                    traces.append(trace)
        for offset in range(0, len(traces), 64):
            batch = traces[offset:offset + 64]
            chosen = [chosen_texts(t["candidates"], args.top_k) for t in batch]
            values = teacher.score_many([(context_text(t["context"]), texts) for t, texts in zip(batch, chosen)])
            for trace, texts, scores in zip(batch, chosen, values):
                case = cases[(trace["raw"], trace["context"])]
                records.append({"case_id": case["case_id"], "domain": case["domain"], "raw": trace["raw"],
                                "context": trace["context"], "texts": texts, "teacher": scores})
            if offset % 1280 == 0:
                print(json.dumps({"records": len(records), "seconds": round(time.time() - started)}), flush=True)
    with args.out.open("x", encoding="utf-8") as stream:
        for record in records:
            stream.write(json.dumps(record, ensure_ascii=False) + "\n")
    report = {"schema": "cnime-distillation-teacher-v1", "teacher": str(teacher.path), "precision": args.precision,
              "top_k": args.top_k, "records": len(records), "sources": sources, "out_sha256": digest(args.out),
              "seconds": round(time.time() - started), "max_cuda_mib": round(torch.cuda.max_memory_allocated() / 2**20)}
    args.out.with_suffix(".report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
