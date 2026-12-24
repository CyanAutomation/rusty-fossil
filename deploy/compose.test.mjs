import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";

const repositoryRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

test("optional Senku overlay matches the consumer name and stays out of default Compose", () => {
  const consumer = readFileSync(join(repositoryRoot, "crates/rusty-fossil/src/config.rs"), "utf8");
  const overlay = readFileSync(join(repositoryRoot, "docker-compose.senku.yml"), "utf8");
  const defaultCompose = readFileSync(join(repositoryRoot, "docker-compose.yml"), "utf8");
  const hostExample = readFileSync(join(repositoryRoot, ".env.example"), "utf8");

  assert.match(consumer, /SENKU_CLIENT_TOKEN_FILE/);
  assert.match(overlay, /SENKU_CLIENT_TOKEN_FILE:/);
  assert.doesNotMatch(overlay, /SENKU_API_TOKEN_FILE:/);
  assert.match(hostExample, /^SENKU_API_TOKEN_HOST_FILE=/m);
  assert.doesNotMatch(defaultCompose, /SENKU_CLIENT_TOKEN_FILE|senku_api_token/);
});

test("Compose keeps Docker Engine access inside fossil-supervisord", () => {
  const temporaryDirectory = mkdtempSync(join(tmpdir(), "rusty-fossil-compose-"));
  const soyuzToken = join(temporaryDirectory, "soyuz-token");
  const cloudflareQueueToken = join(temporaryDirectory, "cloudflare-queue-token");
  const ipcToken = join(temporaryDirectory, "ipc-token");
  const senkuToken = join(temporaryDirectory, "senku-token");
  const gatewayToken = join(temporaryDirectory, "gateway-token");
  const gatewaySigningKey = join(temporaryDirectory, "gateway-signing-key");
  const gatewayTlsCertificate = join(temporaryDirectory, "gateway-tls-certificate");
  const gatewayTlsKey = join(temporaryDirectory, "gateway-tls-key");
  const envFile = join(temporaryDirectory, "compose.env");
  const dockerSocket = join(temporaryDirectory, "docker-engine.sock");

  try {
    writeFileSync(soyuzToken, "synthetic-soyuz-token\n", { mode: 0o400 });
    writeFileSync(cloudflareQueueToken, "synthetic-cloudflare-queue-token\n", { mode: 0o400 });
    writeFileSync(ipcToken, "synthetic-ipc-token-01234567890123456789\n", { mode: 0o400 });
    writeFileSync(senkuToken, "synthetic-senku-token\n", { mode: 0o400 });
    writeFileSync(gatewayToken, "synthetic-gateway-token-abcdefghijklmnopqrstuvwxyz\n", {
      mode: 0o400,
    });
    writeFileSync(gatewaySigningKey, "synthetic-gateway-signing-key-abcdefghijklmnopqrstuvwxyz\n", {
      mode: 0o400,
    });
    writeFileSync(gatewayTlsCertificate, "synthetic-tls-certificate\n", { mode: 0o400 });
    writeFileSync(gatewayTlsKey, "synthetic-tls-private-key\n", { mode: 0o400 });
    for (const path of [
      soyuzToken,
      cloudflareQueueToken,
      ipcToken,
      senkuToken,
      gatewayToken,
      gatewaySigningKey,
      gatewayTlsCertificate,
      gatewayTlsKey,
    ]) {
      chmodSync(path, 0o400);
    }
    writeFileSync(
      envFile,
      [
        // Synthetic IDs are test fixtures; they are not host account values.
        "RUSTY_FOSSIL_UID=64001",
        "RUSTY_FOSSIL_GID=64001",
        "FOSSIL_GATEWAY_UID=64002",
        "FOSSIL_GATEWAY_GID=64002",
        "DOCKER_GID=64003",
        `RUSTY_FOSSIL_HOST_STATE_DIR=${join(temporaryDirectory, "state")}`,
        `FOSSIL_GATEWAY_HOST_STATE_DIR=${join(temporaryDirectory, "gateway-state")}`,
        `FOSSIL_SUPERVISOR_WORKSPACES_HOST_DIR=${join(temporaryDirectory, "workspaces")}`,
        `RUSTY_FOSSIL_RUNTIME_DIR=${join(temporaryDirectory, "runtime")}`,
        "RUSTY_FOSSIL_HOST_PORT=0",
        "RUSTY_FOSSIL_IMAGE=",
        `DOCKER_SOCKET_PATH=${dockerSocket}`,
        "SOYUZ_API_ORIGIN=https://soyuz.example.test",
        "SOYUZ_WORKER_ID=compose-test-worker",
        "FOSSIL_SUPERVISOR_EXECUTION_MODE=disabled",
        `SOYUZ_WORKER_API_TOKEN_HOST_FILE=${soyuzToken}`,
        "RUSTY_FOSSIL_CONTROLLED_QUEUE_ID=isolated-test-queue",
        "CLOUDFLARE_ACCOUNT_ID=synthetic-account",
        `CLOUDFLARE_QUEUE_TOKEN_HOST_FILE=${cloudflareQueueToken}`,
        `FOSSIL_SUPERVISOR_IPC_TOKEN_HOST_FILE=${ipcToken}`,
        `FOSSIL_GATEWAY_AUTH_TOKEN_HOST_FILE=${gatewayToken}`,
        `FOSSIL_GATEWAY_SIGNING_KEY_HOST_FILE=${gatewaySigningKey}`,
        `FOSSIL_GATEWAY_TLS_CERT_HOST_FILE=${gatewayTlsCertificate}`,
        `FOSSIL_GATEWAY_TLS_KEY_HOST_FILE=${gatewayTlsKey}`,
        `PI_PILOT_SECRET_DIR=${join(temporaryDirectory, "pi-pilot-secrets")}`,
        "FOSSIL_GATEWAY_ENDPOINT=https://gateway.example.invalid/v1",
        "FOSSIL_GATEWAY_MODEL=compose-test-model",
        `SENKU_API_TOKEN_HOST_FILE=${senkuToken}`,
        "SENKU_API_ORIGIN=https://senku.example.test",
      ].join("\n") + "\n",
    );

    const rendered = execFileSync(
      "docker",
      [
        "compose",
        "--project-directory",
        repositoryRoot,
        "--env-file",
        envFile,
        "-f",
        join(repositoryRoot, "docker-compose.yml"),
        "config",
        "--format",
        "json",
      ],
      { cwd: repositoryRoot, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
    );
    const config = JSON.parse(rendered);
    const controller = config.services["rusty-fossil"];
    const supervisor = config.services["fossil-supervisord"];
    const hostStateDirectory = join(temporaryDirectory, "state");

    assert.ok(controller, "controller service is configured");
    assert.ok(supervisor, "supervisor service is configured");
    assert.equal(controller.image, "cyanautomation/rusty-fossil:latest");
    assert.equal(supervisor.image, "cyanautomation/rusty-fossil:latest");
    assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_EXECUTION_MODE, "disabled");
    assert.equal(supervisor.environment.FOSSIL_SUPERVISOR_IMAGE, "");
    assert.equal(controller.build, undefined, "host deployments do not require a source checkout");
    assert.equal(supervisor.build, undefined, "host deployments do not require a source checkout");
    assert.equal(controller.environment.RUSTY_FOSSIL_QUEUE_INTAKE, "paused");
    assert.equal(supervisor.depends_on["rusty-fossil"].condition, "service_started");
    assert.equal(controller.user, "64001:64001");
    assert.equal(supervisor.user, "64001:64001");
    assert.deepEqual(supervisor.group_add, ["64003"]);
    assert.equal(controller.group_add, undefined);
    assert.ok(
      controller.volumes.some(
        (volume) => volume.source === hostStateDirectory && volume.target === "/var/lib/rusty-fossil",
      ),
      "controller must use the durable shared state directory",
    );
    assert.ok(
      controller.volumes.some(
        (volume) => volume.source === join(temporaryDirectory, "runtime") && volume.target === "/run/rusty-fossil",
      ),
      "controller must mount the private IPC directory",
    );
    assert.ok(
      supervisor.volumes.some(
        (volume) => volume.source === hostStateDirectory && volume.target === "/var/lib/rusty-fossil",
      ),
      "supervisor must use the same durable state directory",
    );
    assert.equal(
      controller.volumes.some((volume) => volume.source === dockerSocket),
      false,
      "controller must not mount the Docker socket",
    );
    assert.equal(
      supervisor.volumes.filter((volume) => volume.source === dockerSocket).length,
      1,
      "supervisor must receive exactly one Docker socket mount",
    );
    assert.ok(controller.secrets.some((secret) => secret.source === "soyuz_worker_api_token"));
    assert.ok(controller.secrets.some((secret) => secret.source === "fossil_supervisor_ipc_token"));
    assert.ok(supervisor.secrets.some((secret) => secret.source === "soyuz_worker_api_token"));
    assert.ok(supervisor.secrets.some((secret) => secret.source === "fossil_supervisor_ipc_token"));
    assert.ok(Object.hasOwn(controller.networks, "controller_internal"));
    assert.equal(config.networks.controller_internal.internal, true);
    assert.ok(Object.hasOwn(controller.networks, "controller_egress"));
    assert.notEqual(config.networks.controller_egress.internal, true);
    assert.ok(Object.hasOwn(supervisor.networks, "supervisor_egress"));
    assert.notEqual(config.networks.supervisor_egress.internal, true);
    assert.equal(controller.ports[0].host_ip, "127.0.0.1");
    assert.equal(controller.ports[0].published, "0");
    assert.equal(supervisor.ports, undefined);
    assert.equal(controller.read_only, true);
    assert.equal(supervisor.read_only, true);
    assert.equal(controller.restart, "unless-stopped");
    assert.equal(supervisor.restart, "unless-stopped");

    const syntheticEnvFile = join(temporaryDirectory, "synthetic-compose.env");
    writeFileSync(
      syntheticEnvFile,
      readFileSync(envFile, "utf8").replace(
        "FOSSIL_SUPERVISOR_EXECUTION_MODE=disabled",
        `FOSSIL_SUPERVISOR_EXECUTION_MODE=synthetic\nFOSSIL_SUPERVISOR_IMAGE=ghcr.io/cyanautomation/rusty-fossil-synthetic-worker@sha256:${"a".repeat(64)}`,
      ),
    );
    const syntheticRendered = execFileSync(
      "docker",
      [
        "compose",
        "--project-directory",
        repositoryRoot,
        "--env-file",
        syntheticEnvFile,
        "-f",
        join(repositoryRoot, "docker-compose.yml"),
        "config",
        "--format",
        "json",
      ],
      { cwd: repositoryRoot, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
    );
    const syntheticConfig = JSON.parse(syntheticRendered);
    assert.equal(
      syntheticConfig.services["fossil-supervisord"].environment.FOSSIL_SUPERVISOR_EXECUTION_MODE,
      "synthetic",
    );
    assert.equal(
      syntheticConfig.services["fossil-supervisord"].environment.FOSSIL_SUPERVISOR_IMAGE,
      `ghcr.io/cyanautomation/rusty-fossil-synthetic-worker@sha256:${"a".repeat(64)}`,
    );

    const controlledRendered = execFileSync(
      "docker",
      [
        "compose",
        "--project-directory",
        repositoryRoot,
        "--env-file",
        envFile,
        "-f",
        join(repositoryRoot, "docker-compose.yml"),
        "-f",
        join(repositoryRoot, "docker-compose.controlled.yml"),
        "config",
        "--format",
        "json",
      ],
      { cwd: repositoryRoot, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
    );
    const controlledConfig = JSON.parse(controlledRendered);
    const controlledController = controlledConfig.services["rusty-fossil"];
    assert.equal(controlledController.environment.RUSTY_FOSSIL_QUEUE_INTAKE, "controlled");
    assert.equal(controlledController.environment.RUSTY_FOSSIL_CONTROLLED_QUEUE_ID, "isolated-test-queue");
    assert.ok(controlledController.secrets.some((secret) => secret.source === "cloudflare_queue_token"));
    assert.equal(controlledConfig.secrets.cloudflare_queue_token.file, cloudflareQueueToken);
    assert.equal(
      controlledConfig.services["fossil-supervisord"].secrets.some(
        (secret) => secret.source === "cloudflare_queue_token",
      ),
      false,
      "only the controller may receive the Queue credential",
    );

    const senkuOverlayRendered = execFileSync(
      "docker",
      [
        "compose",
        "--project-directory",
        repositoryRoot,
        "--env-file",
        envFile,
        "-f",
        join(repositoryRoot, "docker-compose.yml"),
        "-f",
        join(repositoryRoot, "docker-compose.senku.yml"),
        "config",
        "--format",
        "json",
      ],
      { cwd: repositoryRoot, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
    );
    const overlay = JSON.parse(senkuOverlayRendered);
    const advisoryController = overlay.services["rusty-fossil"];
    assert.ok(Object.hasOwn(advisoryController.networks, "controller_internal"));
    assert.ok(Object.hasOwn(advisoryController.networks, "senku_egress"));
    assert.ok(advisoryController.secrets.some((secret) => secret.source === "senku_api_token"));
    const senkuTokenFileEnvironmentName = readFileSync(
      join(repositoryRoot, "crates/rusty-fossil/src/config.rs"),
      "utf8",
    ).match(/let senku_api_token\s*=\s*read_secret\(\s*&values,\s*"([A-Z][A-Z0-9_]*)"/)?.[1];
    assert.ok(senkuTokenFileEnvironmentName, "the Rusty Fossil Senku token file name is declared");
    assert.equal(
      advisoryController.environment[senkuTokenFileEnvironmentName],
      "/run/secrets/senku_api_token",
      "the Senku overlay must expose the secret file under the name consumed by Rusty Fossil",
    );
    assert.notEqual(overlay.networks.senku_egress.internal, true);

    const piOverlayRendered = execFileSync(
      "docker",
      [
        "compose",
        "--profile",
        "pi-pilot",
        "--project-directory",
        repositoryRoot,
        "--env-file",
        envFile,
        "-f",
        join(repositoryRoot, "docker-compose.yml"),
        "-f",
        join(repositoryRoot, "docker-compose.pi.yml"),
        "config",
        "--format",
        "json",
      ],
      { cwd: repositoryRoot, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
    );
    const piOverlay = JSON.parse(piOverlayRendered);
    const broker = piOverlay.services["fossil-gateway-broker"];
    const piSupervisor = piOverlay.services["fossil-supervisord"];
    assert.equal(
      piSupervisor.environment.FOSSIL_SUPERVISOR_GATEWAY_CA_FILE,
      gatewayTlsCertificate,
      "supervisor must use the host CA path as the Docker worker bind source",
    );
    assert.ok(
      piSupervisor.volumes.some(
        (volume) =>
          volume.type === "bind" &&
          volume.source === gatewayTlsCertificate &&
          volume.target === gatewayTlsCertificate &&
          volume.read_only === true,
      ),
      "supervisor must mount the host CA read-only at the Docker-visible source path",
    );
    assert.deepEqual(broker.profiles, ["pi-pilot"]);
    assert.equal(broker.image, "cyanautomation/rusty-fossil:latest");
    assert.equal(broker.build, undefined, "the broker overlay uses the published runtime image");
    assert.equal(broker.user, "64002:64002", "broker uses a separate synthetic test identity");
    assert.equal(broker.environment.FOSSIL_GATEWAY_MAX_OUTPUT_TOKENS, undefined);
    assert.equal(broker.environment.FOSSIL_GATEWAY_MAX_COST_MICRO_USD, undefined);
    assert.equal(
      broker.environment.FOSSIL_GATEWAY_TLS_CERT_FILE,
      "/run/secrets/fossil_gateway_tls_certificate",
    );
    assert.equal(
      broker.environment.FOSSIL_GATEWAY_TLS_KEY_FILE,
      "/run/secrets/fossil_gateway_tls_private_key",
    );
    assert.equal(broker.ports, undefined, "broker must not publish a host port");
    assert.equal(
      broker.volumes.some((volume) => volume.source === dockerSocket),
      false,
      "broker must not receive Docker Engine access",
    );
    assert.deepEqual(
      broker.secrets.map((secret) => secret.source).sort(),
      [
        "fossil_gateway_auth_token",
        "fossil_gateway_signing_key",
        "fossil_gateway_tls_certificate",
        "fossil_gateway_tls_private_key",
      ],
      "broker receives only its dedicated upstream, signing, and TLS credentials",
    );
    assert.ok(Object.hasOwn(broker.networks, "pi_worker_internal"));
    assert.ok(Object.hasOwn(broker.networks, "supervisor_egress"));
    assert.equal(piOverlay.networks.pi_worker_internal.internal, true);
    assert.deepEqual(piOverlay.networks.pi_worker_internal.driver_opts, {
      "com.docker.network.bridge.gateway_mode_ipv4": "isolated",
      "com.docker.network.bridge.gateway_mode_ipv6": "isolated",
    });
    assert.equal(piOverlay.networks.supervisor_egress.internal, undefined);
    assert.equal(broker.read_only, true);
    assert.deepEqual(broker.cap_drop, ["ALL"]);
    assert.ok(broker.security_opt.includes("no-new-privileges:true"));

    const mockOverlayRendered = execFileSync(
      "docker",
      [
        "compose",
        "--project-directory",
        repositoryRoot,
        "--env-file",
        envFile,
        "-f",
        join(repositoryRoot, "docker-compose.yml"),
        "-f",
        join(repositoryRoot, "docker-compose.pi-pilot-test.yml"),
        "config",
        "--format",
        "json",
      ],
      { cwd: repositoryRoot, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
    );
    const mockOverlay = JSON.parse(mockOverlayRendered);
    const mockBroker = mockOverlay.services["fossil-gateway-broker"];
    assert.equal(mockOverlay.networks.pi_worker_internal.internal, true);
    assert.deepEqual(mockOverlay.networks.pi_worker_internal.driver_opts, {
      "com.docker.network.bridge.gateway_mode_ipv4": "isolated",
      "com.docker.network.bridge.gateway_mode_ipv6": "isolated",
    });
    assert.equal(mockBroker.ports, undefined, "test broker must not publish a host port");
    assert.equal(
      mockBroker.volumes.some((volume) => volume.source === dockerSocket),
      false,
      "test broker must not receive Docker Engine access",
    );
  } finally {
    rmSync(temporaryDirectory, { recursive: true, force: true });
  }
});
