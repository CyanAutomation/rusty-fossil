import shlex
import unittest
from pathlib import Path


class CanaryImageTests(unittest.TestCase):
    def test_probe_copy_is_readable_by_unprivileged_services(self):
        dockerfile = Path(__file__).with_name("Dockerfile").read_text(encoding="utf-8")
        copies = [shlex.split(line) for line in dockerfile.splitlines() if line.startswith("COPY ")]
        self.assertIn(
            ["COPY", "--chmod=0644", "probe.py", "/opt/rf-network-qualification/probe.py"], copies,
        )

    def test_image_checks_probe_access_as_service_uid(self):
        dockerfile = Path(__file__).with_name("Dockerfile").read_text(encoding="utf-8")
        self.assertIn("chmod 0755 /opt/rf-network-qualification", dockerfile)
        self.assertIn("os.setgid(65532); os.setuid(65532)", dockerfile)
        self.assertIn("open('/opt/rf-network-qualification/probe.py', 'rb')", dockerfile)


if __name__ == "__main__":
    unittest.main()
