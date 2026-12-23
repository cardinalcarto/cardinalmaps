"""Small offline checks. No model or network access required."""

import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

import numpy as np
from transformers import BertConfig, BertModel, BertTokenizer

import classifier as clf


class ClassifierTest(unittest.TestCase):
    def test_holdouts(self):
        train = clf.training([clf.HERE / "train.tsv", clf.HERE / "indirect.tsv"])
        self.assertFalse(any("boulder" in q or "water polo" in q for q in train))
        self.assertIn("climbing & sports_center", train.values())
        seen = {tuple(clf.words(q)) for q in train}
        for file in ("dev.tsv", "test.tsv"):
            for text, label in clf.rows(clf.HERE / file):
                key = tuple(clf.words(text))
                self.assertNotIn(key, seen)
                self.assertIn(label, train.values())
                seen.add(key)

    def test_calibration_recovers_observed_frequency(self):
        scores = np.tile([1.0, 0.0], (4, 1))
        scale = clf.inverse_temperature(scores, [0, 0, 0, 1])
        self.assertAlmostEqual(scale, np.log(3))

    def test_head_learns_directions_with_unequal_label_counts(self):
        x = np.array([[1, 0], [0.9, 0.1], [0, 1]], dtype=np.float32)
        labels, center, weights = clf.fit(x, ["b", "b", "a"])
        scores = clf.unit(x - center) @ weights.T
        self.assertEqual(labels[scores.argmax(axis=1)].tolist(), ["b", "b", "a"])
        np.testing.assert_allclose(np.linalg.norm(weights, axis=1), 1, atol=1e-6)

    def test_train_and_query_export_in_isolation(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            base, out = root / "tiny", root / "classifier"
            vocab = "[PAD] [UNK] [CLS] [SEP] [MASK] indoor gym workout".split()
            BertTokenizer(vocab={v: i for i, v in enumerate(vocab)}).save_pretrained(
                base
            )
            BertModel(
                BertConfig(
                    vocab_size=len(vocab),
                    hidden_size=16,
                    num_hidden_layers=1,
                    num_attention_heads=2,
                    intermediate_size=32,
                )
            ).save_pretrained(base)
            data = root / "examples.tsv"
            data.write_text("indoor workout\tgym\n")
            args = SimpleNamespace(
                encoder=base, data=[data], output=out, epochs=1, seed=7
            )
            clf.train_model(args)
            data.rename(root / "unused.tsv")
            labels, predict = clf.load(out)
            self.assertEqual(len(labels), len(clf.terms()))
            scores = predict(["workout", "indoor gym"])
            self.assertTrue(np.isfinite(scores).all())
            np.testing.assert_allclose(predict(["workout"])[0], scores[0], atol=1e-4)


if __name__ == "__main__":
    unittest.main()
