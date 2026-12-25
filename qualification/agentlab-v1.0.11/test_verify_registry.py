import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location("registry_v1011", Path(__file__).with_name("verify-registry.py"))
registry = importlib.util.module_from_spec(spec)
spec.loader.exec_module(registry)


class StatementTests(unittest.TestCase):
    def test_provenance_requires_subject_source_and_workflow(self):
        child = "sha256:" + "a" * 64
        statement = {
            "subject": [{"digest": {"sha256": "a" * 64}}],
            "predicateType": "https://slsa.dev/provenance/v1",
            "predicate": {"runDetails": {
                "builder": {"id": registry.SOURCE_URL + "/actions/runs/123/attempts/1"},
                "metadata": {"buildkit_metadata": {"vcs": {
                    "revision": registry.MERGE, "source": registry.SOURCE_URL}}}}},
        }
        self.assertEqual(registry.verify_statement(statement, child, registry.MERGE, "123"),
                         statement["predicateType"])
        for digest, revision, run in (("sha256:" + "b" * 64, registry.MERGE, "123"),
                                      (child, "wrong", "123"), (child, registry.MERGE, "456")):
            with self.assertRaises(ValueError):
                registry.verify_statement(statement, digest, revision, run)

    def test_spdx_requires_matching_subject_and_version(self):
        statement = {"subject": [{"digest": {"sha256": "a" * 64}}],
                     "predicateType": "https://spdx.dev/Document", "predicate": {"spdxVersion": "SPDX-2.3"}}
        self.assertEqual(registry.verify_statement(statement, "sha256:" + "a" * 64, "", ""),
                         statement["predicateType"])
        statement["predicate"]["spdxVersion"] = ""
        with self.assertRaises(ValueError):
            registry.verify_statement(statement, "sha256:" + "a" * 64, "", "")


if __name__ == "__main__":
    unittest.main()
