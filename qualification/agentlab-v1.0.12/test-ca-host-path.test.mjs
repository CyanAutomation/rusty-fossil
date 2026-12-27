import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import test from "node:test";

// Docker resolves the worker's bind sources on the host, even though the
// supervisor validates the files inside its own container.
test("supervisor validates the same CA path that Docker mounts for workers", () => {
  const root = "/tmp/rf-ca-host-path-test/pi";
  const env = {
    ...process.env,
    RUSTY_FOSSIL_UID: "1000", RUSTY_FOSSIL_GID: "1000", DOCKER_GID: "999",
    RUSTY_FOSSIL_HOST_STATE_DIR: "/tmp/rf-ca-host-path-test/state",
    RUSTY_FOSSIL_RUNTIME_DIR: "/tmp/rf-ca-host-path-test/run",
    SOYUZ_API_ORIGIN: "https://example.invalid", SOYUZ_WORKER_ID: "fixture",
    SOYUZ_WORKER_API_TOKEN_HOST_FILE: "/tmp/soyuz-token",
    FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE: "/tmp/ipc-token",
    FOSSIL_GATEWAY_UID: "1000", FOSSIL_GATEWAY_GID: "1000",
    FOSSIL_GATEWAY_ENDPOINT: "https://example.invalid", FOSSIL_GATEWAY_MODEL: "fixture",
    FOSSIL_GATEWAY_HOST_STATE_DIR: "/tmp/gateway-state",
    FOSSIL_GATEWAY_AUTH_TOKEN_HOST_FILE: "/tmp/gateway-token",
    FOSSIL_GATEWAY_SIGNING_KEY_HOST_FILE: "/tmp/signing-key",
    FOSSIL_SUPERVISOR_SIGNING_KEY_HOST_FILE: "/tmp/supervisor-key",
    FOSSIL_GATEWAY_TLS_KEY_HOST_FILE: "/tmp/tls-key",
    FOSSIL_PI_HOST_ROOT: root, FOSSIL_SUPERVISOR_PI_WORKER_NETWORK: "rf-ca-host-test-worker",
    RUSTY_FOSSIL_CONTROLLER_INTERNAL_SUBNET: "10.252.240.0/28",
    RUSTY_FOSSIL_CONTROLLER_EGRESS_SUBNET: "10.252.240.16/28",
    RUSTY_FOSSIL_SUPERVISOR_EGRESS_SUBNET: "10.252.240.32/28",
    RUSTY_FOSSIL_PI_WORKER_SUBNET: "10.252.240.48/28",
  };
  const bundle = "deploy/compose/v1.0.12";
  const config = JSON.parse(execFileSync("docker", [
    "compose", "-p", "rf-ca-host-path-test", "--profile", "pi-pilot",
    "-f", bundle + "/compose.yaml", "-f", bundle + "/compose.networks.yaml",
    "-f", bundle + "/compose.pi.yaml",
    "-f", "qualification/agentlab-v1.0.12/compose.ca-host-path.yaml",
    "config", "--format", "json"
  ], { env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }));
  const supervisor = config.services["fossil-supervisord"];
  const ca = root + "/gateway-ca.pem";
  assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_GATEWAY_CA_FILE, ca);
  assert.ok(supervisor.volumes.some(v => v.type === "bind" && v.source === ca && v.target === ca && v.read_only));
  const broker = config.services["fossil-gateway-broker"];
  const signingPath = broker.environment.FOSSIL_GATEWAY_SIGNING_KEY_FILE;
  assert.ok(broker.secrets.some(s => signingPath === (s.target || "/run/secrets/" + s.source)),
    "broker signing key path must match its mounted secret");
});
