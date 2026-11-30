import json
from pathlib import Path
import tempfile
import unittest

import numpy as np

from cnime_train.character_language import BITS, CharacterLanguageModel, build_order, exact_lookup


class CharacterLanguageTests(unittest.TestCase):
    def test_pruning_transfers_missing_mass_to_backoff(self):
        keys = np.array([(3 << BITS) | 4, (3 << BITS) | 5], dtype=np.uint64)
        retained, observed, contexts, backoff = build_order(keys, [4, 1], 2)
        self.assertEqual(retained.tolist(), [keys[0]])
        self.assertEqual(contexts.tolist(), [3])
        self.assertAlmostEqual(float(observed[0]), 4 / 7)
        self.assertAlmostEqual(float(backoff[0]), 3 / 7)
        self.assertAlmostEqual(float(observed.sum() + backoff[0]), 1.0)

    def test_lookup_does_not_accept_neighboring_or_out_of_range_keys(self):
        actual = exact_lookup(np.array([2, 4], np.uint64), np.array([0.2, 0.4]), np.array([1, 2, 3, 4, 5], np.uint64), 1.0)
        np.testing.assert_allclose(actual, [1, 0.2, 1, 0.4, 1])

    def test_model_scores_prefixes_consistently_without_forcing_sentence_end(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "vocab.json").write_text(json.dumps(["<unk>", "<bos>", "<eos>", "甲", "乙"], ensure_ascii=False), encoding="utf-8")
            np.save(root / "unigram.npy", np.array([0.01, 0.01, 0.08, 0.4, 0.5], np.float32))
            for order in range(2, 6):
                for field, dtype in (("keys", np.uint64), ("observed", np.float32), ("contexts", np.uint64), ("backoff", np.float32)):
                    np.save(root / f"order-{order}-{field}.npy", np.zeros(0, dtype))
            model = CharacterLanguageModel(root)
            together = model.score_batch(["甲乙"])[0][0]
            separated = model.score_batch(["甲"])[0][0] + model.score_batch(["乙"], "甲")[0][0]
            self.assertAlmostEqual(together, separated)
            self.assertEqual(model.score_batch(["甲", "丙"])[1][1], True)
            forward = model.score_batch(["甲", "乙"])
            self.assertEqual(forward, list(reversed(model.score_batch(["乙", "甲"]))))
            model.close()

    def test_reverse_initial_character_does_not_assume_an_end_boundary(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "vocab.json").write_text(json.dumps(["<unk>", "<bos>", "<eos>", "甲", "乙"], ensure_ascii=False), encoding="utf-8")
            np.save(root / "unigram.npy", np.array([0.01, 0.01, 0.08, 0.4, 0.5], np.float32))
            for order in range(2, 6):
                arrays = ([np.array([(1 << BITS) | 4], np.uint64), np.array([0.8], np.float32),
                           np.array([1], np.uint64), np.array([0.2], np.float32)] if order == 2 else
                          [np.zeros(0, np.uint64), np.zeros(0, np.float32), np.zeros(0, np.uint64), np.zeros(0, np.float32)])
                for field, values in zip(("keys", "observed", "contexts", "backoff"), arrays):
                    np.save(root / f"order-{order}-{field}.npy", values)
            model = CharacterLanguageModel(root)
            self.assertAlmostEqual(model.score_batch(["乙"], boundary=False)[0][0], float(np.log(0.5)))
            self.assertGreater(model.score_batch(["乙"])[0][0], model.score_batch(["乙"], boundary=False)[0][0])
            model.close()


if __name__ == "__main__":
    unittest.main()
