from pathlib import Path
import math
import tempfile
import unittest

import numpy as np

from cnime_train import decision_ranker, pronoun_agreement
from cnime_train.character_language import build_order
from cnime_train.primary_language import (
    BOS, CODEBOOK_LEVELS, PrimaryLanguageModel, SubstringFilter, association_clause, attach_association,
    attach_pronoun, attach_ranker, code_tables, context_tail, dequantize, exclusion_key, minimax_codebook,
    nearest_levels, quantize, write_model,
)

BITS = 13


def key(*ids):
    value = 0
    for item in ids:
        value = (value << BITS) | item
    return value


class PrimaryLanguageTests(unittest.TestCase):
    def model(self, root, orders):
        vocabulary = ["<unk>", "<bos>", "<eos>", "甲", "乙", "丙"]
        unigram = np.array([0.01, 0.01, 0.08, 0.3, 0.3, 0.3])
        path = Path(root) / "model.bin"
        write_model(path, vocabulary, unigram, orders, BITS, radix_bits=16)
        return PrimaryLanguageModel(path)

    def test_exclusion_keeps_short_vocabulary_but_removes_the_evaluated_sentence(self):
        self.assertEqual(exclusion_key({"target": "候选字也丢失", "context": ""}, 4, 4), ("span", "候选字也丢失"))
        self.assertEqual(exclusion_key({"target": "线程", "context": "需要检查后台"}, 4, 4), ("span", "检查后台线程"))
        self.assertEqual(exclusion_key({"target": "线程", "context": "检查后台，"}, 4, 4), ("sentence", "线程"))
        self.assertEqual(exclusion_key({"target": "又坏了", "context": "刚修复的输入法"}, 4, 4), ("span", "的输入法又坏了"))
        self.assertEqual(exclusion_key({"target": "又坏了", "context": ""}, 4, 4), ("sentence", "又坏了"))
        self.assertIsNone(exclusion_key({"target": "坏", "context": "又"}, 4, 4))
        self.assertEqual(context_tail("他说：你好", 4), "你好")
        self.assertEqual(context_tail("你好。", 4), "")

    def test_substring_filter_matches_only_complete_spans(self):
        spans = SubstringFilter(["三列合并", "又坏了", "甲"])
        self.assertEqual(len(spans), 2)
        self.assertEqual(spans.search("把表格的三列合并起来"), "三列合并")
        self.assertIsNone(spans.search("三列不合并"))
        self.assertEqual(spans.search("昨天又坏了"), "又坏了")

    def test_quantization_round_trip_is_close_and_bounded(self):
        values = np.array([1.0, 0.5, 1e-6, 1e-29])
        restored = dequantize(quantize(values))
        np.testing.assert_allclose(np.log(restored[:3]), np.log(values[:3]), atol=1e-3)
        self.assertGreater(restored[3], 0.0)
        with self.assertRaises(ValueError):
            quantize([0.0])

    def test_binary_model_matches_interpolated_backoff_and_context(self):
        bigram = np.array([key(3, 4), key(4, 5)], dtype=np.uint64)
        trigram = np.array([key(3, 4, 5)], dtype=np.uint64)
        orders = [
            build_order(bigram, [6, 2], 1, BITS),
            build_order(trigram, [3], 1, BITS),
        ]
        with tempfile.TemporaryDirectory() as root:
            model = self.model(root, orders)
            (lone,), (pair,) = model.score(["甲"]), model.score(["乙"], "甲")
            together = model.score(["甲乙"])[0][0]
            self.assertAlmostEqual(together, lone[0] + pair[0], places=9)
            # P(乙|甲) = observed + backoff * P(乙) with the bigram interpolation of build_order.
            expected = 6 / 7 + (1 / 7) * 0.3
            self.assertAlmostEqual(math.exp(pair[0]), expected, places=3)
            self.assertTrue(model.score(["丁"])[0][1])
            # Punctuation ends the usable context, exactly as at sentence start.
            self.assertEqual(model.score(["乙"], "甲，"), model.score(["乙"], ""))
            self.assertEqual(model.history("")[-1], BOS)

    def test_association_section_round_trips_and_reads_only_the_last_clause(self):
        with tempfile.TemporaryDirectory() as root:
            plain = self.model(root, [(np.zeros(0, np.uint64), np.zeros(0), np.zeros(0, np.uint64), np.zeros(0))])
            source = Path(root) / "model.bin"
            attached = Path(root) / "attached.bin"
            attached.write_bytes(attach_association(source.read_bytes(), {
                "线程": [("死锁", 3.5), ("程序", 2.25)], "县城": [("乡镇", 4.0)]}))
            model = PrimaryLanguageModel(attached)
            self.assertEqual(plain.score(["甲乙"]), model.score(["甲乙"]))
            self.assertAlmostEqual(model.association("线程", "程序发生了死锁，需要检查后台"), 5.75, places=2)
            self.assertEqual(model.association("线程", "程序发生了死锁。需要检查后台"), 0.0)
            self.assertEqual(model.association("县城", "程序发生了死锁"), 0.0)
            self.assertEqual(association_clause("甲。乙丙"), "乙丙")
            with self.assertRaises(ValueError):
                attach_association(attached.read_bytes(), {"线程": [("死锁", 1.0)]})

    def full_model(self, root):
        """Version 4: two orders with every section attached (empty association and pronoun tables)."""
        orders = [
            build_order(np.array([key(3, 4), key(4, 5)], dtype=np.uint64), [6, 2], 1, BITS),
            build_order(np.array([key(3, 4, 5)], dtype=np.uint64), [3], 1, BITS),
        ]
        self.model(root, orders)
        data = attach_association((Path(root) / "model.bin").read_bytes(), {})
        data = attach_pronoun(data, pronoun_agreement.encode_section([0.0, 0.0, 0.0], {}))
        ranker = {"mode": "base", "features": decision_ranker.FEATURES, "kind": "logit", "margin": 1.0,
                  "weights": [0.0] * len(decision_ranker.FEATURES), "bias": 0.0}
        return attach_ranker(data, decision_ranker.encode_section([ranker]))

    def test_coded_tables_read_back_their_levels_and_keep_the_sections(self):
        texts, context = ["甲乙丙", "乙", "丙甲", "甲"], "甲"
        with tempfile.TemporaryDirectory() as root:
            plain = self.full_model(root)
            reference = PrimaryLanguageModel(plain)
            # Other bucket bits with 16-bit values, and codebooks that hold every value (each small table has
            # fewer than 256 distinct values), read exactly the same probabilities.
            wide = code_tables(plain, {(2, "events"): (20, None), (3, "contexts"): (18, None)})
            self.assertEqual(PrimaryLanguageModel(wide).score(texts, context), reference.score(texts, context))
            codebooks = {}
            for level, (events, contexts) in enumerate(reference.tables, 2):
                for kind, table in (("events", events), ("contexts", contexts)):
                    key_bits = (level if kind == "events" else level - 1) * BITS
                    codebooks[(level, kind)] = (min(16, key_bits), minimax_codebook(table.codes))
            exact = code_tables(plain, codebooks)
            self.assertEqual(PrimaryLanguageModel(exact).score(texts, context), reference.score(texts, context))
            self.assertEqual(exact[-200:], plain[-200:])
            self.assertLess(len(exact), len(plain) + 6 * CODEBOOK_LEVELS * 2)
            # A coarse codebook moves each value to its nearest level.
            coarse = np.arange(CODEBOOK_LEVELS, dtype=np.int64) * 64
            rounded = PrimaryLanguageModel(code_tables(plain, {(2, "events"): (16, coarse)}))
            for (a, _), (b, _) in zip(rounded.score(texts, context), reference.score(texts, context)):
                self.assertAlmostEqual(a, b, delta=0.1)
            self.assertNotEqual(rounded.score(texts, context), reference.score(texts, context))
            for bad in ({(2, "events"): (16, coarse[::-1])}, {(2, "events"): (7, None)}, {(5, "events"): (16, None)}):
                with self.assertRaises(ValueError):
                    code_tables(plain, bad)
            # Coding needs every section attached, and is not applied twice.
            with self.assertRaises(ValueError):
                code_tables((Path(root) / "model.bin").read_bytes(), {})
            with self.assertRaises(ValueError):
                code_tables(exact, {})

    def test_minimax_codebook_bounds_the_error_of_every_value(self):
        rng = np.random.default_rng(7)
        # Many low-probability values, few frequent high-probability ones: the maximum error is what is bounded.
        values = np.concatenate([rng.integers(6000, 12000, 200000), rng.integers(0, 3000, 300)])
        levels = minimax_codebook(values)
        self.assertEqual(len(levels), CODEBOOK_LEVELS)
        self.assertTrue(np.all(levels[1:] > levels[:-1]))
        error = np.abs(levels.astype(np.int64)[nearest_levels(levels, values)] - values)
        uniform = np.linspace(values.min(), values.max(), CODEBOOK_LEVELS).round().astype(np.int64)
        uniform_error = np.abs(uniform[nearest_levels(uniform, values)] - values)
        self.assertLessEqual(error.max(), uniform_error.max())
        few = np.array([5, 9, 400])
        self.assertTrue(set(few) <= set(minimax_codebook(few).tolist()))

    def test_writer_rejects_unsorted_tables(self):
        orders = [(np.array([key(3, 5), key(3, 4)], np.uint64), np.array([0.5, 0.5]),
                   np.array([3], np.uint64), np.array([0.1]))]
        with tempfile.TemporaryDirectory() as root, self.assertRaises(ValueError):
            self.model(root, orders)


if __name__ == "__main__":
    unittest.main()
