import unittest
from cnime_train.source_frequency import reconcile_source_floors


class SourceFrequencyTests(unittest.TestCase):
    def test_only_corroborated_trusted_floor_can_challenge_external_winner(self):
        trusted = {("甲乙", "jia yi"): 1.0}
        external = {("甲乙", "jia yi"): 400.0, ("甲已", "jia yi"): 100.0}
        changes = reconcile_source_floors(trusted, external)
        self.assertEqual(len(changes), 1)
        self.assertEqual(changes[0]["reconciled_weight"], 200.0)
        self.assertEqual(trusted[("甲乙", "jia yi")], 1.0)

    def test_rejects_ties_disagreement_and_already_trusted_winner(self):
        key = ("甲乙", "jia yi")
        other = ("甲已", "jia yi")
        self.assertEqual(reconcile_source_floors({key: 1}, {key: 100, other: 100}), [])
        self.assertEqual(reconcile_source_floors({key: 1}, {key: 50, other: 100}), [])
        self.assertEqual(reconcile_source_floors({key: 2}, {key: 400, other: 100}), [])
        self.assertEqual(reconcile_source_floors({key: 1, other: 2}, {key: 400, other: 100}), [])

    def test_existing_common_and_specialty_frequency_protection_is_preserved(self):
        trusted = {("凭啥", "ping sha"): 3820.0, ("平沙", "ping sha"): 2.0}
        external = {("凭啥", "ping sha"): 7126.0, ("平沙", "ping sha"): 7513.0}
        self.assertEqual(reconcile_source_floors(trusted, external), [])

    def test_no_single_character_or_cross_reading_evidence(self):
        trusted = {("甲", "jia"): 1.0, ("甲乙", "jia yi"): 1.0}
        external = {("甲", "jia"): 400.0, ("假", "jia"): 100.0,
                    ("甲乙", "jia yi"): 400.0, ("甲已", "jia yi"): 100.0,
                    ("甲乙", "jia ai"): 9000.0}
        changes = reconcile_source_floors(trusted, external)
        self.assertEqual(len(changes), 1)
        self.assertEqual(changes[0]["pinyin"], "jia yi")
        self.assertEqual(changes[0]["external_weight"], 400.0)


if __name__ == "__main__":
    unittest.main()
