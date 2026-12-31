import re
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parent
WORKFLOW = ROOT.parents[1] / ".github" / "workflows" / "pi-worker-network-qualification.yml"


class WorkflowContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.workflow = WORKFLOW.read_text(encoding="utf-8")

    def test_ci_checks_harness_and_compose_profiles_without_a_network_daemon(self):
        self.assertIn("harness-regressions:", self.workflow)
        self.assertIn("python3 -m unittest discover", self.workflow)
        self.assertIn("docker compose", self.workflow)
        self.assertIn("2.26.1", self.workflow)
        self.assertIn("2.40.3", self.workflow)
        self.assertIn("config --format json", self.workflow)
        self.assertNotIn("network-probes:", self.workflow)
        self.assertNotIn("dind", self.workflow.lower())
        self.assertNotIn("--privileged", self.workflow)

    def test_compose_check_uses_the_installed_plugin_in_the_same_step(self):
        export = 'export DOCKER_CONFIG="$RUNNER_TEMP/docker-config"'
        version_check = 'test "$(docker compose version --short)" = "$COMPOSE_VERSION"'
        self.assertIn(export, self.workflow)
        self.assertIn(version_check, self.workflow)
        self.assertLess(self.workflow.index(export), self.workflow.index(version_check))

    def test_render_checks_same_link_comparator_is_worker_net_only_and_unprivileged(self):
        self.assertIn('bridge_control = document["services"]["worker-bridge-control"]', self.workflow)
        self.assertIn('list(bridge_control["networks"]) != ["worker_net"]', self.workflow)
        self.assertIn('bridge_control.get("privileged") is True', self.workflow)
        self.assertIn('bridge_control.get("cap_add")', self.workflow)
        self.assertIn('bridge_control.get("volumes")', self.workflow)
        self.assertIn('bridge_control.get("ports")', self.workflow)

    def test_ci_renders_ipv4_only_overlay_with_explicit_ipv6_disable(self):
        self.assertIn("compose.native-ipv4-only.yaml", self.workflow)
        self.assertIn('worker.get("enable_ipv6") is not False', self.workflow)
        self.assertIn('document["services"]["probe"].get("sysctls")', self.workflow)
        self.assertIn('net.ipv6.conf.all.disable_ipv6', self.workflow)
        self.assertIn('document["services"]["host-canary"]["environment"].get("RF_IPV4_ONLY")', self.workflow)

    def test_agentlab_runbook_requires_operator_supplied_merged_main_sha(self):
        readme = (ROOT / "README.md").read_text(encoding="utf-8")
        self.assertIn("exact reviewed and approved commit already merged to `origin/main`", readme)
        self.assertIn("REVIEWED_MAIN_SHA='<full SHA supplied by the approving operator>'", readme)
        self.assertIn('git merge-base --is-ancestor "$REVIEWED_MAIN_SHA" FETCH_HEAD', readme)
        self.assertIn('test "$(git rev-parse HEAD)" = "$REVIEWED_MAIN_SHA"', readme)
        agentlab = readme.split("### Agentlab ARM64 Pi procedure", 1)[1]
        self.assertNotRegex(agentlab, r"(?<![0-9a-f])[0-9a-f]{40}(?![0-9a-f])")

if __name__ == "__main__":
    unittest.main()
