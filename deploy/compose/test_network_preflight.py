import importlib.util
import os
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).parent / "v1.0.10/network-preflight.py"
SPEC = importlib.util.spec_from_file_location("network_preflight", SCRIPT)


class NetworkPreflightTests(unittest.TestCase):
    def setUp(self):
        self.module = importlib.util.module_from_spec(SPEC)
        SPEC.loader.exec_module(self.module)
        self.subnets = dict(zip(self.module.KEYS, (
            "10.231.0.0/28", "10.231.0.16/28", "10.231.0.32/28", "10.231.0.48/28",
        )))

    def test_disjoint_private_subnets_pass(self):
        self.assertEqual(self.module.validate(self.subnets, ["192.168.1.0/24"]), self.subnets)

    def test_overlap_public_host_bits_and_missing_keys_fail(self):
        for value, occupied in (("10.231.0.0/28", []), ("8.8.8.0/28", []),
                                ("10.231.0.17/28", []), ("10.231.0.16/28", ["10.231.0.0/24"])):
            with self.subTest(value=value, occupied=occupied), self.assertRaises(ValueError):
                self.module.validate(dict(self.subnets, controller_egress=value), occupied)
        with self.assertRaises(ValueError):
            self.module.validate({}, [])

    def test_signing_copies_are_private_distinct_and_equal(self):
        with tempfile.TemporaryDirectory() as directory:
            first, second = Path(directory) / "supervisor", Path(directory) / "broker"
            first.write_bytes(b"synthetic-key-material-" * 3)
            second.write_bytes(first.read_bytes())
            first.chmod(0o400)
            second.chmod(0o400)
            first_digest, first_id = self.module.private_key_digest(first)
            second_digest, second_id = self.module.private_key_digest(second)
            self.assertEqual(first_digest, second_digest)
            self.assertNotEqual(first_id, second_id)
            link = Path(directory) / "link"
            os.symlink(first, link)
            with self.assertRaises(OSError):
                self.module.private_key_digest(link)
            second.chmod(0o644)
            with self.assertRaises(ValueError):
                self.module.private_key_digest(second)


if __name__ == "__main__":
    unittest.main()
