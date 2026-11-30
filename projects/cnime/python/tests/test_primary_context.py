import unittest
from cnime_train.primary_context import features, interval


class ContextFeaturesTest(unittest.TestCase):
    def test_ascii_and_last_content_word(self):
        self.assertEqual(features(['API','提供','了','数据'],{'提供':1,'了':3,'数据':2},{1,2}),
                         {'w:api','w:提供','w:数据','n:数据'})

    def test_sentence_boundary_and_duplicates(self):
        tags={'程序':1,'数据':1}
        self.assertEqual(features(['程序','。','数据','数据'],tags,{1}),{'w:数据','n:数据'})

    def test_unknown_features_do_not_become_evidence(self):
        self.assertEqual(features(['未登录词','的'],{},set()),set())
        self.assertGreater(interval(0,32)[1],0)
        self.assertLess(interval(8,100)[0],0.08)

    def test_nearest_does_not_jump_over_prepositions_or_pronouns(self):
        tags={'人':1,'给':2,'你':3,'数据':1,'的':4}
        self.assertNotIn('n:人',features(['人','给','你'],tags,{1},{4}))
        self.assertEqual(features(['数据','的'],tags,{1},{4}),{'w:数据','n:数据'})


if __name__=='__main__':unittest.main()
