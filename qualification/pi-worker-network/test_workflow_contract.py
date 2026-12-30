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
        self.assertIn("earthly/dind:alpine-3.20-docker-26.1.5-r0-20240729090226@sha256:d5e41b181f38e04078c7b57e4ceae16465931ecd8f55092332a80f53f68a81d9", self.workflow)
        self.assertIn("docker:29.9.2-dind@sha256:9e79b879b177fbd72c34376a3dd3d91747da5db49e1f560f76aea59561471977", self.workflow)
        self.assertIn('pull "$image"', self.workflow)
        self.assertIn("run_args=(--privileged", self.workflow)
        self.assertIn('run "${run_args[@]}"', self.workflow)
        self.assertIn("--entrypoint dockerd", self.workflow)
        self.assertIn("docker --host=unix:///var/run/docker.sock", self.workflow)
        self.assertIn("127.0.0.1:2375:2375", self.workflow)
        self.assertIn("--label=rf.network-qualification=dedicated", self.workflow)
        self.assertIn("--storage-driver=vfs", self.workflow)
        self.assertIn("--feature=containerd-snapshotter=false", self.workflow)
        self.assertIn("DOCKER_IMAGE", self.workflow)
        self.assertNotIn("download.docker.com", self.workflow)


if __name__ == "__main__":
    unittest.main()
