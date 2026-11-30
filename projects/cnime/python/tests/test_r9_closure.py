import unittest

from cnime_train.r9_closure import close_r9


def report():
    hit = {
        "raw": True,
        "selected": True,
        "selected_rank": 3,
        "source_families": ["context2_multi2_assoc"],
    }
    return {
        "schema": "cnime-nextword-r9-rust-batch-evaluation-v1",
        "split": "r9-frozen",
        "case_results": [
            {"case_id": "a", "two": hit, "three": None}
        ],
        "two": {"eligible": 1, "raw_hits": 1, "selected_hits": 1},
        "three": {"eligible": 0, "raw_hits": 0, "selected_hits": 0},
        "mapped_bytes": 155_349_204,
        "peak_working_set_bytes": 130_000_000,
        "maximum_selected_pool_size": 640,
        "cases_per_second": 30,
    }


class R9ClosureTest(unittest.TestCase):
    def test_promotes_bank_gain_with_exact_cross_domain_isolation(self) -> None:
        before = report()
        before["mapped_bytes"] = 155_255_952
        result = close_r9(
            seal={
                "different_source_family": True,
                "cross_domain_semantic_exclusion": True,
                "prior_frozen_exclusion": {"final_semantic_overlap": 0},
                "resource_gate": {
                    "maximum_index_bytes": 350 * 1024 * 1024,
                    "maximum_peak_working_set_bytes": 320 * 1024 * 1024,
                    "maximum_pool": 640,
                    "minimum_rust_cases_per_second": 20,
                },
            },
            gate={
                "source_family_independent": True,
                "bank_specific_retrieval_scoped": True,
            },
            receipt={
                "source_family_independent": True,
                "bank_specific_retrieval_scoped": True,
                "opened_once": True,
                "used_for_selection": False,
            },
            generation={
                "device": "cuda",
                "device_name": "fixture",
                "configuration_locked": True,
                "frozen_used_for_selection": False,
                "retrieval_domain_mapping": {},
                "validation_generation": {
                    "candidate_configuration_exact_match": True
                },
                "elapsed_seconds": 10,
                "cases_per_second": 5,
                "candidate_config": {},
            },
            selection={
                "status": "selected_for_untouched_frozen_confirmation",
                "configuration_locked": True,
                "frozen_used_for_selection": False,
                "retrieval_checks": {"all": True},
                "teacher_checks": {"all": True},
                "paired_bank_r8_vs_r9": {
                    "two": {
                        "delta_selected_hits": 810,
                        "delta_raw_hits": 781,
                    }
                },
            },
            teacher={
                "gpu_training_used": True,
                "shared_and_prior_domain_parameter_parity": True,
                "delta": {
                    "top1": 0.01,
                    "recall_at_3": 0.01,
                    "recall_at_64": 0.02,
                },
            },
            r8=before,
            r9=report(),
        )
        self.assertEqual(result["status"], "promoted")
        self.assertEqual(
            result["pollution_gate"]["bank_specific_source_activations"], 0
        )
        self.assertEqual(
            result["efficiency"]["bytes_per_incremental_selected_hit"],
            93_252 / 810,
        )


if __name__ == "__main__":
    unittest.main()
