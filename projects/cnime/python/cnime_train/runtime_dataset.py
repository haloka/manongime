"""Convert observed model inputs to training cases without inventing path features."""
from __future__ import annotations

import math

SCHEMA = "cnime-structured-rank-case-v2"
PATH_FIELDS = (
    "stable_id", "text", "normalized_pinyin", "word_boundary_after", "base_score",
    "generation_rank", "decoder_rank", "product_rank", "consumed_input_bytes",
    "lexical_covered_syllables", "total_syllables", "term_count", "correction_kind",
    "correction_cost", "correction_count",
)


def attach_primary_baseline(case: dict, prediction: dict) -> None:
    """Attach the actual actionable IPC baseline, never a generation-rank surrogate."""
    primary = prediction.get("primary", [])
    input_bytes = len(case["raw_pinyin"])
    first = primary[0] if primary else None
    target = next(row["text"] for row in case["candidates"]
                  if row["stable_id"] == case["target_stable_id"])
    case["baseline_index"] = next((i for i, row in enumerate(case["candidates"])
        if first and first["consumed_input_bytes"] == input_bytes and row["text"] == first["text"]), -1)
    case["baseline_target_rank"] = next((i + 1 for i, row in enumerate(primary)
        if row["text"] == target and row["consumed_input_bytes"] == input_bytes), 0)
    case["baseline_source"] = "observed-primary-ipc"


def observed_case(source: dict, runtime: dict | None) -> tuple[dict | None, dict]:
    raw = source.get("raw_pinyin") or "".join(source["pinyin"].split())
    target = source.get("target")
    if target is None:
        target = next(item.get("text", item.get("term")) for item in source["candidates"]
                      if item["stable_id"] == source["target_stable_id"])
    audit = {"case_id": source["case_id"], "split": source["split"], "raw_pinyin": raw,
             "target": target, "status": "runtime_record_missing"}
    if runtime is None:
        return None, audit
    if runtime.get("schema") != "cnime-runtime-training-paths-v1" or runtime.get("raw_pinyin") != raw:
        raise ValueError("runtime path provenance or raw input mismatch")
    candidates = []
    seen_ids, seen_texts = set(), set()
    previous_rank = 0
    completion_candidates = 0
    for item in runtime["runtime_candidates"]:
        if any(key not in item for key in (*PATH_FIELDS, "terms", "term_pinyin")):
            raise ValueError("runtime path fields are missing; replay the decoder")
        readings = item["normalized_pinyin"].split()
        terms, term_readings = item["terms"], item["term_pinyin"]
        if len(terms) != len(term_readings) or not terms or any(not term for term in terms):
            raise ValueError("invalid observed term alignment")
        flattened = [syllable for reading in term_readings for syllable in reading.split()]
        boundaries = [False] * len(flattened)
        offset = 0
        for reading in term_readings:
            if not reading.split():
                raise ValueError("empty observed term reading")
            offset += len(reading.split())
            boundaries[offset - 1] = True
        if ("".join(terms) != item["text"] or readings != flattened
                or boundaries != item["word_boundary_after"] or len(terms) != item["term_count"]
                or len(readings) != item["total_syllables"]
                or not 0 <= item["lexical_covered_syllables"] <= len(readings)
                or item["consumed_input_bytes"] != len(raw)
                or not math.isfinite(item["base_score"])
                or not previous_rank < item["generation_rank"] <= 128
                or item["stable_id"] in seen_ids or item["text"] in seen_texts):
            raise ValueError("runtime candidate structure or identity is inconsistent")
        if item["correction_count"] == 0 and "".join(readings) != raw:
            if not "".join(readings).startswith(raw):
                raise ValueError("uncorrected runtime reading does not consume the input")
            # Active completion is distinct from an edit correction. Preserve that observed
            # relation; unrelated prior-composition readings still fail the prefix check.
            completion_candidates += 1
        previous_rank = item["generation_rank"]
        seen_ids.add(item["stable_id"])
        seen_texts.add(item["text"])
        observed = {key: item[key] for key in PATH_FIELDS}
        if "base_log_score" in item or "score_kind" in item:
            if (not math.isfinite(item.get("base_log_score", float("nan")))
                    or item.get("score_kind") not in ("LexiconFrequency", "DecoderLogScore")):
                raise ValueError("invalid observed base-score unit")
            observed.update(base_log_score=item["base_log_score"], score_kind=item["score_kind"])
        candidates.append(observed)
    target_id = next((row["stable_id"] for row in candidates if row["text"] == target), None)
    audit.update(candidate_count=len(candidates), target_recalled=target_id is not None, completion_candidates=completion_candidates)
    if target_id is None:
        audit["status"] = "target_not_recalled"
        return None, audit
    if not 2 <= len(candidates) <= 64:
        audit["status"] = "not_rankable"
        return None, audit
    audit["status"] = "rankable"
    return {"schema": SCHEMA, "case_id": source["case_id"], "split": source["split"],
            "source_group": source["source_group"], "source_class": source["source_class"],
            "context": runtime["context"], "raw_pinyin": raw,
            "target_stable_id": target_id, "candidates": candidates}, audit
