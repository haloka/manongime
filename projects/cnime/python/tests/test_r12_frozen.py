from __future__ import annotations

import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from cnime_train.r12_frozen import (
    EXPECTED_DOMAINS,
    SOURCE_LOCK_SCHEMA,
    git_blob_sha1,
    iter_source_texts,
    load_source_lock,
    sample_source_pool,
    semantic_fingerprint,
    tokenized_text_fingerprint,
)


class R12FrozenTests(unittest.TestCase):
    def test_git_blob_sha1_uses_git_object_header(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "source.txt"
            path.write_bytes(b"hello\n")
            expected = hashlib.sha1(
                b"blob 6\0hello\n", usedforsecurity=False
            ).hexdigest()
            self.assertEqual(git_blob_sha1(path), expected)

    def test_semantic_fingerprint_ignores_source_and_domain(self) -> None:
        first = {
            "domain": "conversation",
            "source_group": "a",
            "context": "今天 天气",
            "gold": {"one": "很好", "two": "很好啊", "three": None},
        }
        second = {
            **first,
            "domain": "public-current",
            "source_group": "b",
        }
        self.assertEqual(
            semantic_fingerprint(first), semantic_fingerprint(second)
        )
        self.assertEqual(
            tokenized_text_fingerprint(["今天", "天气"]),
            hashlib.sha256("今天 天气".encode()).hexdigest(),
        )

    def test_jsonl_message_adapter_reads_only_locked_message(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "source.jsonl"
            path.write_text(
                json.dumps(
                    {
                        "messages": [
                            {
                                "role": "user",
                                "content": [
                                    {"type": "text", "text": "第一个问题"}
                                ],
                            },
                            {
                                "role": "assistant",
                                "content": [
                                    {"type": "text", "text": "不应读取的答案"}
                                ],
                            },
                        ]
                    },
                    ensure_ascii=False,
                )
                + "\n",
                encoding="utf-8",
            )
            source = {
                "source_id": "finance",
                "adapter": "jsonl-message-content",
                "fields": ["messages"],
                "message_index": 0,
                "content_field": "content",
                "text_field": "text",
                "expected_min_rows": 1,
            }
            self.assertEqual(
                list(iter_source_texts(path, source)),
                [("finance:0:messages:0:0:text", "第一个问题")],
            )

    def test_sample_pool_is_candidate_independent(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "source.jsonl"
            rows = [
                {
                    "messages": [
                        {
                            "content": [
                                {
                                    "text": (
                                        f"这是第{index}个独立问题需要测试多词联想效果"
                                    )
                                }
                            ]
                        }
                    ]
                }
                for index in range(20)
            ]
            path.write_text(
                "".join(
                    json.dumps(row, ensure_ascii=False) + "\n" for row in rows
                ),
                encoding="utf-8",
            )
            source = {
                "source_id": "finance",
                "source_family": "independent-finance",
                "domain": "bank-query",
                "adapter": "jsonl-message-content",
                "fields": ["messages"],
                "message_index": 0,
                "content_field": "content",
                "text_field": "text",
                "expected_min_rows": 20,
            }
            pool = sample_source_pool(
                path,
                source,
                seed="r12-test",
                maximum_cases=8,
                minimum_context_tokens=1,
            )
            self.assertEqual(len(pool), 8)
            self.assertTrue(
                all(row["split"] == "r12-frozen" for row in pool)
            )
            self.assertTrue(
                all(
                    row["source_family"] == "independent-finance"
                    for row in pool
                )
            )
            self.assertTrue(all("candidates" not in row for row in pool))

    def test_source_lock_requires_six_independent_families(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "lock.json"
            selection = {
                "seed": "r12",
                "cases_per_domain": 1,
                "total_cases": 6,
                "oversample_factor": 2,
                "minimum_context_tokens": 1,
                "maximum_context_tokens": 4,
                "candidate_independent": True,
            }
            path.write_text(
                json.dumps(
                    {
                        "schema": SOURCE_LOCK_SCHEMA,
                        "source_repositories_revisions_and_files_locked_before_local_payload_download_or_parse": True,
                        "schema_adapters_finalized_after_schema_only_probe_before_case_sampling_or_model_evaluation": True,
                        "source_family_independent_of_all_blacklisted_families": True,
                        "selection": selection,
                        "sources": [
                            {
                                "source_id": f"source-{index}",
                                "source_family": f"family-{index}",
                                "domain": domain,
                                "same_source_family_as_any_blacklisted_source": False,
                            }
                            for index, domain in enumerate(
                                sorted(EXPECTED_DOMAINS)
                            )
                        ],
                    }
                ),
                encoding="utf-8",
            )
            value = load_source_lock(
                path, protocol={"selection": selection}
            )
            self.assertEqual(len(value["sources"]), 6)


if __name__ == "__main__":
    unittest.main()
