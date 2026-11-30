from __future__ import annotations

import tempfile
import unittest
from collections import OrderedDict
from pathlib import Path

import numpy as np

from cnime_train.compact_phrase_index import CompactCandidate
from cnime_train.r11_multidomain import (
    NOVEL_FEATURE_COUNT,
    NOVEL_FEATURE_SCHEMA,
    candidate_features,
    candidate_pool,
    load_int8_model,
    save_int8_model,
)


class R11MultidomainTest(unittest.TestCase):
    def test_candidate_pool_reuses_bounded_query_cache_without_order_drift(self) -> None:
        class FakeIndex:
            sections = {14: object()}

            def __init__(self) -> None:
                self.calls = 0

            def query(self, _section: int, _key: tuple[str, ...]):
                self.calls += 1
                return [CompactCandidate("模型训练", 63, 2, 1)]

        index = FakeIndex()
        cache = OrderedDict()
        first = candidate_pool(
            index,
            domain="conversation",
            context=["机器", "学习"],
            query_cache=cache,
        )
        second = candidate_pool(
            index,
            domain="conversation",
            context=["深度", "学习"],
            query_cache=cache,
        )
        self.assertEqual(first, second)
        self.assertEqual(index.calls, 1)

    def test_candidate_dependent_domain_features_are_present(self) -> None:
        common = dict(
            context=["机器", "学习"],
            term="模型训练",
            sources={"direct_multi2_assoc": 3},
        )
        technical = candidate_features(
            domain="technical-scholarly", **common
        )
        conversation = candidate_features(domain="conversation", **common)
        self.assertEqual(
            technical,
            [
                804,
                3145,
                3723,
                1468,
                540,
                2082,
                3317,
                1493,
                1741,
                1244,
                3105,
                931,
                8055,
                7228,
                7816,
                4959,
                4315,
            ],
        )
        self.assertNotEqual(technical, conversation)
        self.assertGreater(len(technical), 10)

    def test_int8_round_trip_preserves_r11_schema(self) -> None:
        weights = np.linspace(-2.0, 2.0, 8192, dtype=np.float32)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "ranker.bin"
            report = save_int8_model(path, weights)
            loaded, header = load_int8_model(path)
        self.assertEqual(header["feature_schema"], 1)
        self.assertEqual(report["feature_count"], 8192)
        self.assertLess(float(np.max(np.abs(weights - loaded))), 0.02)

    def test_cross_partition_keeps_small_domain_delta(self) -> None:
        weights = np.zeros(8192, dtype=np.float32)
        weights[0] = 3.3
        weights[4096] = 0.01
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "ranker.bin"
            report = save_int8_model(path, weights)
            loaded, _ = load_int8_model(path)
        self.assertAlmostEqual(float(loaded[4096]), 0.01, places=5)
        self.assertLess(report["cross_weight_scale"], 0.001)

    def test_schema_two_keeps_novel_residual_on_its_own_scale(self) -> None:
        weights = np.zeros(NOVEL_FEATURE_COUNT, dtype=np.float32)
        weights[0] = 3.0
        weights[4096] = 0.25
        weights[8192] = 0.002
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "ranker-schema2.bin"
            report = save_int8_model(
                path, weights, feature_schema=NOVEL_FEATURE_SCHEMA
            )
            loaded, header = load_int8_model(path)
        self.assertEqual(header["feature_schema"], NOVEL_FEATURE_SCHEMA)
        self.assertEqual(len(loaded), NOVEL_FEATURE_COUNT)
        self.assertAlmostEqual(float(loaded[8192]), 0.002, places=5)
        self.assertLess(report["novel_weight_scale"], 0.0001)

    def test_schema_two_features_duplicate_domain_crosses_in_novel_partition(self) -> None:
        features = candidate_features(
            domain="conversation",
            context=["机器", "学习"],
            term="模型训练",
            sources={"direct_multi2_assoc": 3},
            feature_schema=NOVEL_FEATURE_SCHEMA,
        )
        self.assertTrue(any(4096 <= value < 8192 for value in features))
        self.assertTrue(any(8192 <= value < 65535 for value in features))
        self.assertEqual(
            features,
            [
                1978, 3145, 3723, 1468, 540, 2082, 3317, 1493, 1741, 1244,
                3105, 931, 7469, 4160, 7828, 6985, 6805, 62422, 37809, 52174,
                48921, 19001, 20011, 19157, 34217, 57810, 29323, 36050, 31022,
                62783,
            ],
        )


if __name__ == "__main__":
    unittest.main()
