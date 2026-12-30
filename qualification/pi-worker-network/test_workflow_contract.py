import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parent
WORKFLOW = ROOT.parents[1] / ".github" / "workflows" / "pi-worker-network-qualification.yml"


class WorkflowContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.workflow = WORKFLOW.read_text(encoding="utf-8")

    def test_compose_check_uses_the_installed_plugin_in_the_same_step(self):
        export = 'export DOCKER_CONFIG="$RUNNER_TEMP/docker-config"'
        version_check = 'test "$(docker compose version --short)" = "$COMPOSE_VERSION"'
        self.assertIn(export, self.workflow)
        self.assertIn(version_check, self.workflow)
        self.assertLess(self.workflow.index(export), self.workflow.index(version_check))

    def test_matrix_starts_a_pinned_dedicated_daemon(self):
        dockerfile = (ROOT / "Dockerfile.dind").read_text(encoding="utf-8")
        self.assertIn("Dockerfile.dind", self.workflow)
        self.assertIn("run --privileged", self.workflow)
        self.assertIn("docker --host=unix:///var/run/docker.sock", self.workflow)
        self.assertIn("127.0.0.1:2375:2375", self.workflow)
        self.assertNotIn("image: docker:${{ matrix.engine }}-dind", self.workflow)
        self.assertIn("--label=rf.network-qualification=dedicated", dockerfile)
        self.assertIn("https://download.docker.com/linux/static/stable", self.workflow)
        self.assertIn("DOCKER_ARCHIVE_SHA256", self.workflow)
        self.assertIn("COPY docker.tgz /tmp/docker.tgz", dockerfile)
        self.assertIn('case "$DOCKER_VERSION" in 26.1.5|29.9.2)', dockerfile)


if __name__ == "__main__":
    unittest.main()
