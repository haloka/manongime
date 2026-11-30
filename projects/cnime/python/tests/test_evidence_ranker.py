import unittest
from types import SimpleNamespace
import numpy as np
from cnime_train.lexical_syntax import LexicalSyntaxModel
from cnime_train.evidence_ranker import select_candidate


class EvidenceRankerTests(unittest.TestCase):
    def model(self):
        empty=np.zeros(0,np.uint64); empty_values=np.zeros(0,np.float32)
        def segment(text):
            tags={'甲':3,'乙':4,'丙':3,'丁':3}
            return list(text),[tags[char] for char in text]
        model=LexicalSyntaxModel.__new__(LexicalSyntaxModel)
        model.words={'甲':0}; model.counts=np.array([[0,0,0,190,10]],np.uint32)
        model.totals=model.counts.sum(1)
        model.classes=SimpleNamespace(segment=segment,orders=[(empty,empty_values,empty,empty_values)],unigram=np.ones(5)/5)
        return model

    def test_observed_compatibility_and_unknown_word_neutrality(self):
        model=self.model()
        scores=model.score_batch(['甲乙','甲丙','丁乙'])
        self.assertLess(scores[0],0)
        self.assertGreater(scores[1],0)
        self.assertEqual(scores[2],0)
        self.assertGreater(model.score_batch(['甲乙'],strength=100000)[0],scores[0])

    def test_candidate_changes_do_not_pollute_the_other_scores(self):
        model=self.model()
        scores=model.score_batch(['甲乙','甲丙'])
        np.testing.assert_array_equal(scores,model.score_batch(['甲丙','甲乙'])[::-1])

    def test_protected_unknown_and_partial_baselines_cannot_be_overridden(self):
        scores=np.array([0.0,10.0]); eligible=np.array([True,True])
        self.assertEqual(select_candidate(scores,0,eligible,True,1),0)
        self.assertEqual(select_candidate(scores,-1,eligible,False,1),-1)
        self.assertEqual(select_candidate(scores,0,np.array([False,True]),False,1),0)
        self.assertEqual(select_candidate(scores,0,eligible,False,1),1)
        self.assertEqual(select_candidate(scores,0,eligible,False,11),0)


if __name__=='__main__': unittest.main()
