#![cfg(feature = "test-support")]

#[allow(dead_code)]
mod support;

use async_trait::async_trait;
use base64::Engine;
use bollard::errors::Error as BollardError;
use bollard::query_parameters::InspectContainerOptions;
use bollard::{API_DEFAULT_VERSION, Docker};
use fossil_core::contract::SoyuzRunStatus;
use fossil_core::ids::{ClaimCallbackId, EventId, QueueLeaseId, QueueMessageId, RunId, WorkerId};
use fossil_core::lifecycle::LocalLifecycleState;
use fossil_core::queue::{
    CloudflarePullResponse, CloudflareQueueMessage, PublishMode, SoyuzRunRequest,
};
use fossil_gateway::GatewayTokenSigner;
use fossil_queue::QueueDisposition;
use fossil_soyuz::{
    FleetAssignment, FleetAssignmentScope, ManagedFleetAssignmentApi, ManagedFleetClaimResponse,
    OperationalEvent, OperationalEventType, PublicationIntentRequest, PublicationMode, SoyuzApi,
    SoyuzClient, SoyuzClientConfig, SoyuzClientError, StartedRequest, WorkerClaimRequest,
};
use fossil_storage::{ContainerLaunchState, SqliteStore};
use fossil_supervisor::publication_handoff::handoff_validated_testacoda_pr;
use fossil_supervisor::{
    DockerRuntimeConfig, DockerSupervisor, PiFixtureRuntime, SupervisorIpcClient,
    SupervisorIpcServer, SupervisorLimits, SyntheticScenario,
};
use fossil_workspace::{
    RepositoryPolicy, TEST_PI_FIXTURE_REPOSITORY_URL, TESTACODA_TASK_PROMPT, WorkspaceChange,
    WorkspaceIdentity, testacoda_pr_request_matches,
};
use ring::digest::{SHA256, digest};
use rusty_fossil::coordinator::{AuthorizationCoordinator, RecoveryManager, RecoveryOutcome};
use rusty_fossil::managed_fleet::ManagedFleetRuntime;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::fmt::MakeWriter;
use url::Url;

const WORKER_ID: &str = "pi-pilot-test-worker";
const SOYUZ_TOKEN: &str = "fixture-soyuz-token-only";
const IPC_TOKEN: &str = "fixture-supervisor-ipc-token-0123456789";
const FIXTURE_COMMIT: &str = "13af0760607eb9a898ea4951515df3c10b93d138";
const TASK_PROMPT: &str = "Read README.md and use the write tool once to replace its entire contents with exactly: # Pi fixture\n\nChanged by the real Pi tool call.\n . Do not change any other file.";
const FIXTURE_CONTENT: &[u8] = b"# Pi fixture\n\nChanged by the real Pi tool call.\n";
const BASE_CONTENT: &[u8] = b"# Pi fixture\n\nOriginal text.\n";
const TESTACODA_REPOSITORY_URL: &str = "https://github.com/CyanAutomation/testacoda";
const TESTACODA_BASE_COMMIT: &str = "f08cd57ae0fb3a92bc7c539ede83e8babd750504";
const TESTACODA_README_BASE_BLOB: &str = "98b66347ab5b709095e62e5d827e3ae9b901f7ac";
const TESTACODA_DIFF_SHA256: &str =
    "0a1d68de3ae5a97f67bcfe5d45877cd27934fe09daf001358038789295ff2bfc";
const TESTACODA_README_OLD_LINE: &str =
    "These source counts are estimates. See docs/metrics.md for the scan limits and methodology.";
const TESTACODA_README_NEW_LINE: &str = "These source counts are estimates. See [docs/metrics.md](docs/metrics.md) for the scan limits and methodology.";
const TESTACODA_VALIDATION: &str = "testacoda:metrics-link-v1";

#[derive(Clone)]
struct CaptureWriter(Arc<StdMutex<Vec<u8>>>);

impl<'a> MakeWriter<'a> for CaptureWriter {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl Write for CaptureWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("test log capture mutex poisoned"))?
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PilotScenario {
    RustyFossilFixture,
    Testacoda,
}

impl PilotScenario {
    fn repository_url(self) -> &'static str {
        match self {
            Self::RustyFossilFixture => TEST_PI_FIXTURE_REPOSITORY_URL,
            Self::Testacoda => TESTACODA_REPOSITORY_URL,
        }
    }

    fn git_ref(self) -> &'static str {
        "main"
    }

    fn commit(self) -> &'static str {
        match self {
            Self::RustyFossilFixture => FIXTURE_COMMIT,
            Self::Testacoda => TESTACODA_BASE_COMMIT,
        }
    }

    fn task_prompt(self) -> &'static str {
        match self {
            Self::RustyFossilFixture => TASK_PROMPT,
            Self::Testacoda => TESTACODA_TASK_PROMPT,
        }
    }

    fn validation(self) -> &'static str {
        match self {
            Self::RustyFossilFixture => "fixture:readme-exact-v1",
            Self::Testacoda => TESTACODA_VALIDATION,
        }
    }

    fn max_diff_bytes(self) -> u64 {
        match self {
            Self::RustyFossilFixture => 4_096,
            Self::Testacoda => 8_192,
        }
    }
}
const NETWORK_PROBE_SCRIPT: &str = r#"
const health = await fetch('https://fossil-gateway:8787/healthz');
if (health.status !== 204) throw new Error('broker health check failed');
let providerBlocked = false;
try {
  await fetch('http://pi-mock-inference:8788/healthz', { signal: AbortSignal.timeout(750) });
} catch {
  providerBlocked = true;
}
if (!providerBlocked) throw new Error('worker network reached the mock provider directly');
console.log(JSON.stringify({ brokerHealth: health.status, providerBlocked }));
"#;
const TOKEN_SCOPE_PROBE_SCRIPT: &str = r#"
const token = (await import('node:fs')).readFileSync('/run/pilot/token', 'utf8').trim();
const auth = { authorization: `Bearer ${token}` };
const cost = await fetch('https://fossil-gateway:8787/v1/cost', { headers: auth });
if (cost.status !== 200) throw new Error('run-scoped broker token was rejected');
const report = await cost.json();
const parts = token.split('.');
const claims = JSON.parse(Buffer.from(parts[0], 'base64url').toString('utf8'));
claims.runId = '018f6f7b-3a1c-7cc1-8df2-2f16a7a66d02';
const changedPayload = Buffer.from(JSON.stringify(claims)).toString('base64url');
const changedToken = `${changedPayload}.${parts[1]}`;
const changed = await fetch('https://fossil-gateway:8787/v1/cost', {
  headers: { authorization: `Bearer ${changedToken}` },
});
if (changed.status !== 401) throw new Error('modified run fence was accepted');
console.log(JSON.stringify({ alteredFence: changed.status, requestCount: report.requestCount }));
"#;
const REVOKE_PROBE_SCRIPT: &str = r#"
const token = (await import('node:fs')).readFileSync('/run/pilot/token', 'utf8').trim();
const auth = { authorization: `Bearer ${token}` };
const revoked = await fetch('https://fossil-gateway:8787/__test/revoke', { method: 'POST', headers: auth });
if (revoked.status !== 204) throw new Error('fixture token revocation failed');
const replay = await fetch('https://fossil-gateway:8787/v1/cost', { headers: auth });
if (replay.status !== 401) throw new Error('revoked token remained valid');
console.log(JSON.stringify({ revoked: revoked.status, replay: replay.status }));
"#;
const BUDGET_PROBE_SCRIPT: &str = r#"
const token = (await import('node:fs')).readFileSync('/run/pilot/token', 'utf8').trim();
const auth = { authorization: `Bearer ${token}`, 'content-type': 'application/json' };
const request = await fetch('https://fossil-gateway:8787/v1/chat/completions', {
  method: 'POST',
  headers: auth,
  body: JSON.stringify({ model: 'gateway/disposable-test-model', messages: [{ role: 'user', content: 'fixture probe' }], stream: true }),
});
if (request.status !== 429) throw new Error('exhausted fixture budget did not fail closed');
const report = await fetch('https://fossil-gateway:8787/v1/cost', { headers: auth });
if (report.status !== 200) throw new Error('budget report could not be read');
const cost = await report.json();
console.log(JSON.stringify({ exhausted: request.status, recordedRequests: cost.requestCount }));
"#;

struct IpcService {
    shutdown: watch::Sender<bool>,
    task: JoinHandle<Result<(), fossil_supervisor::SupervisorIpcError>>,
}

struct ManagedPiFixtureApi {
    simulator: support::soyuz_simulator::SoyuzSimulator,
    soyuz: SoyuzClient,
    envelope: fossil_core::queue::QueueEnvelope,
    worker_id: WorkerId,
    assignment: tokio::sync::Mutex<Option<FleetAssignment>>,
    calls: AtomicUsize,
    request_ids: StdMutex<Vec<uuid::Uuid>>,
}

#[async_trait]
impl ManagedFleetAssignmentApi for ManagedPiFixtureApi {
    async fn claim_assignment(
        &self,
        request_id: uuid::Uuid,
    ) -> Result<ManagedFleetClaimResponse, SoyuzClientError> {
        self.request_ids.lock().unwrap().push(request_id);
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
        let mut assignment = self.assignment.lock().await;
        if assignment.is_none() {
            let claim_callback_id = ClaimCallbackId::new();
            self.soyuz
                .claim(WorkerClaimRequest {
                    run_id: self.envelope.run_id,
                    callback_id: claim_callback_id,
                    worker_id: self.worker_id.clone(),
                    lease_seconds: Some(120),
                })
                .await?;
            let canonical = self
                .simulator
                .snapshot(self.envelope.run_id)
                .await
                .map_err(|_| SoyuzClientError::Protocol)?;
            let claim_callback_id = canonical
                .claim_callback_id
                .as_deref()
                .map(ClaimCallbackId::parse)
                .transpose()
                .map_err(|_| SoyuzClientError::Protocol)?
                .ok_or(SoyuzClientError::Protocol)?;
            let claim_expires_at = canonical
                .claim_expires_at
                .as_deref()
                .ok_or(SoyuzClientError::Protocol)?
                .to_owned();
            *assignment = Some(FleetAssignment {
                run_id: self.envelope.run_id,
                contract_version: fossil_core::contract::ContractVersion::V1,
                created_at: self.envelope.created_at.clone(),
                correlation_id: self.envelope.correlation_id.clone(),
                request_id: self.envelope.request_id.clone(),
                request_hash: FleetAssignment::canonical_request_hash(&self.envelope.request)?,
                claim_callback_id,
                claim_expires_at,
                scope: FleetAssignmentScope {
                    repo_url: self.envelope.request.repo_url.clone(),
                    git_ref: self.envelope.request.git_ref.clone(),
                    task_mode: self.envelope.request.task_mode.clone(),
                    publish_mode: self.envelope.request.publish_mode.clone(),
                },
                request: self.envelope.request.clone(),
            });
            // The local lifecycle fake records the reservation but drops the first
            // response. The durable runtime must retry the same logical request ID.
            return Err(SoyuzClientError::Timeout);
        }
        if attempt > 1 {
            return Ok(ManagedFleetClaimResponse {
                assignment: None,
                retry_after: Some(Duration::from_secs(300)),
            });
        }
        Ok(ManagedFleetClaimResponse {
            assignment: assignment.clone(),
            retry_after: None,
        })
    }

    async fn managed_heartbeat(&self, _active: u16) -> Result<String, SoyuzClientError> {
        Ok("enabled".to_owned())
    }
}

impl IpcService {
    async fn stop(self) {
        let _ = self.shutdown.send(true);
        let result = self.task.await.expect("supervisor IPC task joins");
        assert!(result.is_ok(), "supervisor IPC shutdown succeeds");
    }
}

struct Harness {
    _directory: TempDir,
    scenario: PilotScenario,
    simulator: support::soyuz_simulator::SoyuzSimulator,
    store: SqliteStore,
    coordinator: Arc<AuthorizationCoordinator>,
    soyuz_client: SoyuzClient,
    gateway_signing_key: SecretString,
    config: DockerRuntimeConfig,
    worker_id: WorkerId,
    run_id: RunId,
    message: CloudflareQueueMessage,
    socket_path: PathBuf,
    workspace_root: PathBuf,
    source_repository: PathBuf,
    docker_socket: PathBuf,
    publication_barrier_marker: Option<PathBuf>,
    ipc: Option<IpcService>,
}

impl Harness {
    async fn new() -> Self {
        Self::build(false, PublishMode::Pr, PilotScenario::RustyFossilFixture).await
    }

    async fn new_with_publication_barrier() -> Self {
        Self::build(true, PublishMode::Pr, PilotScenario::RustyFossilFixture).await
    }

    async fn new_without_publication() -> Self {
        Self::build(false, PublishMode::None, PilotScenario::RustyFossilFixture).await
    }

    async fn new_without_publication_with_barrier() -> Self {
        Self::build(true, PublishMode::None, PilotScenario::RustyFossilFixture).await
    }

    async fn new_testacoda_without_publication() -> Self {
        Self::build(true, PublishMode::None, PilotScenario::Testacoda).await
    }

    async fn build(
        with_publication_barrier: bool,
        publish_mode: PublishMode,
        scenario: PilotScenario,
    ) -> Self {
        let run_id = RunId::parse(&uuid::Uuid::now_v7().to_string()).unwrap();
        let message = queue_message_with_scenario(run_id, publish_mode.clone(), scenario);
        let request = message.decode_envelope().unwrap().request;
        let directory = tempfile::tempdir().unwrap();
        let source_repository = directory.path().join("trusted-fixture-source");
        match scenario {
            PilotScenario::RustyFossilFixture => {
                create_pinned_source_repository(&source_repository)
            }
            PilotScenario::Testacoda => create_testacoda_source_repository(&source_repository),
        }
        let expected_contents = match scenario {
            PilotScenario::RustyFossilFixture => FIXTURE_CONTENT.to_vec(),
            PilotScenario::Testacoda => {
                std::fs::read(required_path("FOSSIL_PI_PILOT_EXPECTED_README_FILE"))
                    .expect("runner stages the exact pinned Testacoda README result")
            }
        };
        let workspace_root = directory.path().join("workspaces");
        std::fs::create_dir(&workspace_root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&workspace_root, std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let store = SqliteStore::open(directory.path().join("state/fossil.sqlite3")).unwrap();
        let simulator = support::soyuz_simulator::SoyuzSimulator::start(SOYUZ_TOKEN)
            .await
            .unwrap();
        simulator
            .seed_queued_run_with_request(run_id, "pi-fixture-run", request)
            .await;
        if publish_mode == PublishMode::Pr || scenario == PilotScenario::Testacoda {
            // Testacoda validates a trusted artifact with publish mode disabled.
            // A repository policy permits manifest evidence, but the run's `none`
            // mode still prevents publication intent registration.
            simulator
                .configure_publication_policy_for_test(
                    run_id,
                    scenario.repository_url(),
                    scenario.git_ref(),
                    scenario.commit(),
                    &["pr"],
                )
                .await;
        }
        let worker_id = WorkerId::parse(WORKER_ID).unwrap();
        let soyuz_client = SoyuzClient::new(
            SoyuzClientConfig::new(
                Url::parse(&simulator.uri()).unwrap(),
                SecretString::from(simulator.token().to_owned()),
                Duration::from_secs(3),
            )
            .unwrap(),
        )
        .unwrap();
        let docker_socket = required_path("DOCKER_SOCKET_PATH");
        let gateway_signing_key = required_secret_file("FOSSIL_PI_PILOT_SIGNING_KEY_FILE");
        let gateway_auth_token = required_secret_file("FOSSIL_PI_PILOT_AUTH_TOKEN_FILE");
        let publication_barrier_marker = with_publication_barrier.then(|| {
            directory
                .path()
                .join("after-pi-exit-before-terminal-persist")
        });
        let fixture = PiFixtureRuntime {
            workspace_root: workspace_root.clone(),
            fixture_repository: source_repository.clone(),
            repository_url: scenario.repository_url().to_owned(),
            git_ref: scenario.git_ref().to_owned(),
            fixture_commit: scenario.commit().to_owned(),
            worker_network: required("FOSSIL_PI_PILOT_NETWORK"),
            gateway_ca_certificate: required_path("FOSSIL_PI_PILOT_GATEWAY_CA"),
            gateway_signing_key: gateway_signing_key.clone(),
            gateway_auth_token,
            model: "gateway/disposable-test-model".to_owned(),
            task_prompt: scenario.task_prompt().to_owned(),
            expected_file: "README.md".to_owned(),
            expected_contents,
            preserve_workspace_after_terminal: true,
            test_instance_id: required("FOSSIL_PI_PILOT_INSTANCE_ID"),
        };
        let image_id = required("FOSSIL_PI_PILOT_WORKER_IMAGE_ID");
        let mut config = DockerRuntimeConfig::with_pi_fixture_for_test(
            image_id,
            &docker_socket,
            SupervisorLimits::default(),
            fixture,
        )
        .unwrap();
        if let Some(marker) = &publication_barrier_marker {
            config = config
                .with_test_barrier_for_test("after_docker_exit_before_terminal_persist", marker)
                .unwrap();
        }
        let socket_path = directory.path().join("runtime/supervisor.sock");
        let client = SupervisorIpcClient::new(&socket_path, IPC_TOKEN).unwrap();
        let coordinator = AuthorizationCoordinator::new(
            Arc::new(soyuz_client.clone()),
            store.clone(),
            worker_id.clone(),
        );
        let coordinator = if publish_mode == PublishMode::None {
            coordinator.with_pi_fixture_pilot_without_publication_for_test(
                scenario.repository_url(),
                scenario.task_prompt(),
            )
        } else {
            let coordinator = coordinator
                .with_pi_fixture_pilot_for_test(scenario.repository_url(), scenario.task_prompt());
            if scenario == PilotScenario::Testacoda {
                coordinator.with_testacoda_pr()
            } else {
                coordinator
            }
        }
        .with_supervisor_client(client);
        let coordinator = Arc::new(coordinator);
        let mut harness = Self {
            _directory: directory,
            scenario,
            simulator,
            store,
            coordinator,
            soyuz_client,
            gateway_signing_key,
            config,
            worker_id,
            run_id,
            message,
            socket_path,
            workspace_root,
            source_repository,
            docker_socket,
            publication_barrier_marker,
            ipc: None,
        };
        harness.start_ipc().await;
        harness
    }

    async fn start_ipc(&mut self) {
        let supervisor = DockerSupervisor::connect(
            self.config.clone(),
            self.store.clone(),
            Arc::new(self.soyuz_client.clone()),
            self.worker_id.clone(),
        )
        .await
        .expect("Docker Engine is available with required controls");
        let server = SupervisorIpcServer::new(
            &self.socket_path,
            IPC_TOKEN,
            SyntheticScenario::Success,
            self.store.clone(),
            supervisor.clone(),
        )
        .unwrap();
        let (shutdown, receiver) = watch::channel(false);
        let task = tokio::spawn(server.serve_until(async move {
            let mut receiver = receiver;
            if !*receiver.borrow() {
                let _ = receiver.changed().await;
            }
        }));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !self.socket_path.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("supervisor IPC socket is ready");
        self.ipc = Some(IpcService { shutdown, task });
    }

    async fn stop_ipc(&mut self) {
        if let Some(ipc) = self.ipc.take() {
            ipc.stop().await;
        }
    }

    async fn deliver(&self) -> QueueDisposition {
        self.coordinator.process(self.message.clone()).await
    }

    async fn wait_for_state(
        &self,
        state: ContainerLaunchState,
    ) -> fossil_storage::ContainerLaunchRecord {
        tokio::time::timeout(Duration::from_secs(180), async {
            loop {
                if let Some(launch) = self.store.container_launch(self.run_id).unwrap()
                    && launch.state == state
                {
                    return launch;
                } else if let Some(launch) = self.store.container_launch(self.run_id).unwrap()
                    && launch.state == ContainerLaunchState::ManualReviewRequired
                {
                    let logs = Command::new("docker")
                        .args(["logs", &launch.container_name])
                        .output()
                        .map(|output| {
                            format!(
                                "{}{}",
                                String::from_utf8_lossy(&output.stdout),
                                String::from_utf8_lossy(&output.stderr)
                            )
                        })
                        .unwrap_or_else(|error| format!("docker logs unavailable: {error}"));
                    panic!("supervisor failed closed for manual review: {launch:?}; logs={logs}");
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("supervisor did not reach {state:?}"))
    }

    async fn wait_for_publication_barrier(&self) {
        let marker = self
            .publication_barrier_marker
            .as_ref()
            .expect("publication barrier is configured")
            .as_path();
        // The fixture worker's default hard runtime limit is 15 minutes. Give
        // the supervisor 60 seconds to observe exit and write the barrier.
        tokio::time::timeout(Duration::from_secs(16 * 60), async {
            while !marker.exists() {
                if let Some(launch) = self.store.container_launch(self.run_id).unwrap()
                    && launch.state == ContainerLaunchState::ManualReviewRequired
                {
                    panic!(
                        "supervisor entered manual review before the Pi exit barrier (container_id={:?}, outcome={:?})",
                        launch.container_id, launch.outcome_class
                    );
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("supervisor paused after Pi exit before terminal persistence");
        assert_eq!(
            std::fs::read_to_string(marker).unwrap(),
            "after_docker_exit_before_terminal_persist"
        );
    }

    fn release_publication_barrier(&self) {
        if let Some(marker) = &self.publication_barrier_marker {
            std::fs::remove_file(marker).unwrap();
        }
    }

    async fn cleanup_workspace(&self, launch: &fossil_storage::ContainerLaunchRecord) {
        let identity =
            WorkspaceIdentity::parse(launch.workspace_identity.as_deref().unwrap()).unwrap();
        let policy =
            RepositoryPolicy::new(&self.workspace_root, [self.scenario.repository_url()]).unwrap();
        policy.cleanup(&identity).unwrap();
        let token = self
            .workspace_root
            .join(format!("{}.gateway-token", identity.as_str()));
        if token.exists() {
            std::fs::remove_file(token).unwrap();
        }
        assert!(!policy.workspace_path(&identity).exists());
        assert!(!policy.prompt_path(&identity).exists());
        assert!(
            !self
                .workspace_root
                .join(format!("{}.gateway-token", identity.as_str()))
                .exists()
        );
        assert!(
            std::fs::read_dir(&self.workspace_root)
                .unwrap()
                .next()
                .is_none(),
            "the fixture workspace root contains no run data or credentials"
        );
    }
}

#[tokio::test]
async fn denied_authorisation_never_claims_or_launches() {
    let simulator = support::soyuz_simulator::SoyuzSimulator::start(SOYUZ_TOKEN)
        .await
        .unwrap();
    let run_id = RunId::parse(&uuid::Uuid::now_v7().to_string()).unwrap();
    simulator.seed_queued_run(run_id, "denied-run").await;
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(directory.path().join("state/fossil.sqlite3")).unwrap();
    let client = SoyuzClient::new(
        SoyuzClientConfig::new(
            Url::parse(&simulator.uri()).unwrap(),
            SecretString::from(simulator.token().to_owned()),
            Duration::from_secs(2),
        )
        .unwrap(),
    )
    .unwrap();
    let coordinator = AuthorizationCoordinator::new(
        Arc::new(client),
        store.clone(),
        WorkerId::parse(WORKER_ID).unwrap(),
    )
    .with_pi_fixture_pilot_for_test(TEST_PI_FIXTURE_REPOSITORY_URL, TASK_PROMPT);
    let message = queue_message_with_repository(run_id, "https://github.com/other/repository");

    assert_eq!(
        coordinator.process(message).await,
        QueueDisposition::Acknowledge
    );
    let canonical = simulator.snapshot(run_id).await.unwrap();
    assert_eq!(canonical.status, SoyuzRunStatus::Queued);
    assert_eq!(canonical.callback_count("claim"), 0);
    assert_eq!(canonical.callback_count("started"), 0);
    assert_eq!(canonical.eligible_publication_intent_count(), 0);
    assert!(store.get_run(run_id).is_err());
    assert!(store.container_launch(run_id).unwrap().is_none());
}

#[tokio::test]
async fn publication_intent_v1_accepts_bound_manifest_evidence_and_replays_once() {
    const RUN: &str = "019a6000-0000-7000-8000-000000000002";
    const ARTIFACT: &str = "019a6000-0000-7000-8000-000000000003";
    let run_id = RunId::parse(RUN).unwrap();
    let artifact_id = uuid::Uuid::parse_str(ARTIFACT).unwrap();
    let worker_id = WorkerId::parse("fixture-publication-worker").unwrap();
    let claim_id = ClaimCallbackId::parse("d744c5a2-1d8f-4a2e-bc4d-6813d6fc0133").unwrap();
    let simulator = support::soyuz_simulator::SoyuzSimulator::start(SOYUZ_TOKEN)
        .await
        .unwrap();
    let client = SoyuzClient::new(
        SoyuzClientConfig::new(
            Url::parse(&simulator.uri()).unwrap(),
            SecretString::from(simulator.token().to_owned()),
            Duration::from_secs(2),
        )
        .unwrap(),
    )
    .unwrap();

    let publication_request: Value = serde_json::from_slice(include_bytes!(
        "../../fossil-publication/tests/fixtures/kirisame-pr-publication-request.json"
    ))
    .unwrap();
    let artifact_value = publication_request["value"]["artifact"].clone();
    let kirisame_artifact: Value = serde_json::from_slice(include_bytes!(
        "../../fossil-publication/tests/fixtures/kirisame-artifact-add-modify-delete.json"
    ))
    .unwrap();
    assert_eq!(artifact_value, kirisame_artifact["value"]);
    let artifact_digest = publication_request["value"]["artifactDigest"]
        .as_str()
        .unwrap()
        .to_owned();
    let manifest = fossil_publication::canonicalize(&artifact_value).unwrap();
    assert_eq!(
        artifact_digest, "sha256:0431e0e1ee61b9b2c10cdced895c6c879f168b47a8527c4732ceccae2a94dd10",
        "Kirisame's v1 request pins its canonical artifact digest"
    );
    let repository_url = "https://github.com/cyanautomation/demo-app";
    let run_request: SoyuzRunRequest = serde_json::from_value(serde_json::json!({
        "repoUrl": repository_url,
        "ref": artifact_value["baseRef"],
        "taskPrompt": "Use the checked in Kirisame contract fixture.",
        "taskMode": "patch",
        "publishMode": "pr"
    }))
    .unwrap();
    simulator
        .seed_queued_run_with_request(run_id, "publication-v1-fixture", run_request)
        .await;
    simulator
        .configure_publication_policy_for_test(
            run_id,
            repository_url,
            artifact_value["baseRef"].as_str().unwrap(),
            artifact_value["baseSha"].as_str().unwrap(),
            &["pr"],
        )
        .await;
    client
        .claim(WorkerClaimRequest {
            run_id,
            callback_id: claim_id,
            worker_id: worker_id.clone(),
            lease_seconds: Some(120),
        })
        .await
        .unwrap();
    client
        .started(StartedRequest {
            run_id,
            callback_id: EventId::parse("15870068-6723-4b70-9e9f-53b8271e032d").unwrap(),
            worker_id: worker_id.clone(),
            claim_callback_id: Some(claim_id),
            started_at: None,
            stage: Some("execute".to_owned()),
        })
        .await
        .unwrap();
    let manifest_receipt = client
        .upload_publication_manifest(run_id, &worker_id, claim_id, artifact_id, manifest.clone())
        .await
        .unwrap();
    assert_eq!(manifest_receipt.artifact_digest, artifact_digest);
    assert_eq!(manifest_receipt.size, manifest.len());

    let evidence_event_id = EventId::parse("a3be4bf3-d14a-4e51-8cb5-c0b33d7e2afd").unwrap();
    client
        .event(OperationalEvent {
            run_id,
            event_id: evidence_event_id,
            worker_id: worker_id.clone(),
            claim_callback_id: Some(claim_id),
            event_type: OperationalEventType::ValidationCompleted,
            stage: Some("validation".to_owned()),
            step: Some("publication_manifest".to_owned()),
            timestamp: None,
            payload: Some(serde_json::json!({
                "publicationEvidence": {
                    "evidenceVersion": "1",
                    "outcome": "passed",
                    "artifactId": ARTIFACT,
                    "artifactDigest": artifact_digest,
                    "runId": RUN,
                    "repository": artifact_value["repository"],
                    "baseRef": artifact_value["baseRef"],
                    "baseSha": artifact_value["baseSha"]
                }
            })),
        })
        .await
        .unwrap();

    let intent = PublicationIntentRequest {
        artifact_id,
        artifact_digest: artifact_digest.clone(),
        mode: PublicationMode::Pr,
        title: Some(
            publication_request["value"]["title"]
                .as_str()
                .unwrap()
                .to_owned(),
        ),
        body: Some(
            publication_request["value"]["body"]
                .as_str()
                .unwrap()
                .to_owned(),
        ),
    };
    simulator
        .fail_after_commit_once(run_id, "publication-intents")
        .await;
    assert!(
        client
            .register_publication_intent(run_id, &worker_id, claim_id, intent.clone())
            .await
            .is_err()
    );
    let first = client
        .register_publication_intent(run_id, &worker_id, claim_id, intent.clone())
        .await
        .unwrap();
    let replay = client
        .register_publication_intent(run_id, &worker_id, claim_id, intent.clone())
        .await
        .unwrap();
    assert_eq!(first.publication_id, replay.publication_id);
    let mut changed_intent = intent;
    changed_intent.title = Some("A different immutable intent".to_owned());
    assert!(
        client
            .register_publication_intent(run_id, &worker_id, claim_id, changed_intent)
            .await
            .is_err(),
        "an existing eligible intent cannot be changed by replay"
    );
    let snapshot = simulator.snapshot(run_id).await.unwrap();
    assert_eq!(snapshot.eligible_publication_intent_count(), 1);
    assert_eq!(snapshot.request_count("publication-intents"), 4);
    let intent = snapshot.publication_intent.unwrap();
    assert_eq!(intent.state, "authorized");
    assert_eq!(intent.artifact_digest, artifact_digest);
    assert_eq!(intent.base_sha, artifact_value["baseSha"]);
}

#[tokio::test]
async fn trusted_manifest_evidence_is_accepted_when_publication_is_disabled() {
    let fixture = PublicationApiFixture::new_with_publish_mode("none").await;

    let receipt = fixture.upload_manifest().await.unwrap();
    assert_eq!(receipt.artifact_digest, fixture.artifact_digest);
    fixture
        .send_evidence(fixture.valid_evidence())
        .await
        .unwrap();

    let snapshot = fixture.simulator.snapshot(fixture.run_id).await.unwrap();
    assert_eq!(snapshot.publication_evidence_count, 1);
    assert_eq!(snapshot.request_count("publication-manifests"), 1);
    assert_eq!(snapshot.request_count("publication-intents"), 0);
    assert_eq!(snapshot.eligible_publication_intent_count(), 0);
}

#[tokio::test]
async fn publication_intent_fails_closed_for_claim_manifest_and_evidence_mismatches() {
    for case in [
        "wrong_claim",
        "extra_change_manifest",
        "changed_digest",
        "changed_base_manifest",
        "changed_base_evidence",
        "incomplete_evidence",
        "validation_failure",
        "cancelled",
    ] {
        let fixture = PublicationApiFixture::new().await;
        match case {
            "wrong_claim" => {
                fixture.upload_manifest().await.unwrap();
                fixture
                    .send_evidence(fixture.valid_evidence())
                    .await
                    .unwrap();
                let wrong_claim =
                    ClaimCallbackId::parse("b267af18-7536-48f9-9047-1e420f9b50d8").unwrap();
                assert!(
                    fixture
                        .client
                        .register_publication_intent(
                            fixture.run_id,
                            &fixture.worker_id,
                            wrong_claim,
                            fixture.intent(),
                        )
                        .await
                        .is_err()
                );
            }
            "extra_change_manifest" => {
                let mut changed_artifact = fixture.artifact_value.clone();
                changed_artifact["files"][0]["path"] = serde_json::json!("extra.txt");
                let changed_manifest = fossil_publication::canonicalize(&changed_artifact).unwrap();
                assert!(
                    fixture
                        .client
                        .upload_publication_manifest(
                            fixture.run_id,
                            &fixture.worker_id,
                            fixture.claim_id,
                            fixture.artifact_id,
                            changed_manifest,
                        )
                        .await
                        .is_err()
                );
                assert!(
                    fixture
                        .client
                        .register_publication_intent(
                            fixture.run_id,
                            &fixture.worker_id,
                            fixture.claim_id,
                            fixture.intent(),
                        )
                        .await
                        .is_err()
                );
            }
            "changed_digest" => {
                fixture.upload_manifest().await.unwrap();
                fixture
                    .send_evidence(fixture.valid_evidence())
                    .await
                    .unwrap();
                let mut intent = fixture.intent();
                intent.artifact_digest = format!("sha256:{}", "0".repeat(64));
                assert!(
                    fixture
                        .client
                        .register_publication_intent(
                            fixture.run_id,
                            &fixture.worker_id,
                            fixture.claim_id,
                            intent,
                        )
                        .await
                        .is_err()
                );
            }
            "changed_base_manifest" => {
                let mut changed_artifact = fixture.artifact_value.clone();
                changed_artifact["baseSha"] = serde_json::json!("a".repeat(40));
                let changed_manifest = fossil_publication::canonicalize(&changed_artifact).unwrap();
                assert!(
                    fixture
                        .client
                        .upload_publication_manifest(
                            fixture.run_id,
                            &fixture.worker_id,
                            fixture.claim_id,
                            fixture.artifact_id,
                            changed_manifest,
                        )
                        .await
                        .is_err()
                );
            }
            "changed_base_evidence" => {
                fixture.upload_manifest().await.unwrap();
                let mut evidence = fixture.valid_evidence();
                evidence["publicationEvidence"]["baseSha"] = serde_json::json!("a".repeat(40));
                fixture.send_evidence(evidence).await.unwrap();
                assert!(
                    fixture
                        .client
                        .register_publication_intent(
                            fixture.run_id,
                            &fixture.worker_id,
                            fixture.claim_id,
                            fixture.intent(),
                        )
                        .await
                        .is_err()
                );
            }
            "incomplete_evidence" | "validation_failure" => {
                fixture.upload_manifest().await.unwrap();
                let evidence = if case == "incomplete_evidence" {
                    serde_json::json!({
                        "publicationEvidence": {
                            "evidenceVersion": "1",
                            "outcome": "passed"
                        }
                    })
                } else {
                    serde_json::json!({
                        "publicationEvidence": {
                            "evidenceVersion": "1",
                            "outcome": "failed",
                            "artifactId": fixture.artifact_id,
                            "artifactDigest": fixture.artifact_digest,
                            "runId": fixture.run_id,
                            "repository": fixture.artifact_value["repository"],
                            "baseRef": fixture.artifact_value["baseRef"],
                            "baseSha": fixture.artifact_value["baseSha"]
                        }
                    })
                };
                fixture.send_evidence(evidence).await.unwrap();
                assert!(
                    fixture
                        .client
                        .register_publication_intent(
                            fixture.run_id,
                            &fixture.worker_id,
                            fixture.claim_id,
                            fixture.intent(),
                        )
                        .await
                        .is_err()
                );
            }
            "cancelled" => {
                fixture.upload_manifest().await.unwrap();
                fixture
                    .send_evidence(fixture.valid_evidence())
                    .await
                    .unwrap();
                fixture
                    .simulator
                    .request_cancel(fixture.run_id)
                    .await
                    .unwrap();
                assert!(
                    fixture
                        .client
                        .register_publication_intent(
                            fixture.run_id,
                            &fixture.worker_id,
                            fixture.claim_id,
                            fixture.intent(),
                        )
                        .await
                        .is_err()
                );
            }
            _ => unreachable!(),
        }
        assert_eq!(
            fixture
                .simulator
                .snapshot(fixture.run_id)
                .await
                .unwrap()
                .eligible_publication_intent_count(),
            0,
            "{case} must not leave an eligible publication intent"
        );
    }
}

#[test]
fn trusted_pi_diff_and_approved_validation_fail_closed() {
    let expected = fixture_workspace_change("README.md", 'M', "100644", "100644");
    assert!(verify_exact_fixture_changes(std::slice::from_ref(&expected), FIXTURE_CONTENT).is_ok());
    assert!(
        verify_exact_fixture_changes(
            &[
                expected.clone(),
                fixture_workspace_change("extra.txt", 'A', "000000", "100644")
            ],
            FIXTURE_CONTENT
        )
        .is_err()
    );
    assert!(
        verify_exact_fixture_changes(
            &[fixture_workspace_change(
                "README.md",
                'M',
                "100644",
                "100755"
            )],
            FIXTURE_CONTENT
        )
        .is_err()
    );
    assert!(verify_exact_fixture_changes(&[expected], b"unexpected content\n").is_err());

    assert!(
        verify_exact_fixture_changes(
            &[fixture_workspace_change(
                "README.md",
                'D',
                "100644",
                "000000"
            )],
            FIXTURE_CONTENT
        )
        .is_err()
    );

    let approved = vec!["fixture:readme-exact-v1".to_owned()];
    let results = run_approved_fixture_validations(Some(&approved), FIXTURE_CONTENT).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0], "fixture:readme-exact-v1:passed");
    assert!(run_approved_fixture_validations(Some(&approved), b"wrong\n").is_err());
    assert!(run_approved_fixture_validations(None, FIXTURE_CONTENT).is_err());
    assert!(
        run_approved_fixture_validations(Some(&["unknown command".to_owned()]), FIXTURE_CONTENT)
            .is_err()
    );
}

#[tokio::test]
#[ignore = "requires Docker and the local mock-inference broker stack"]
async fn approved_pi_fixture_edit_is_validated_and_cleaned_up_with_publication_off() {
    let mut harness = Harness::new_without_publication().await;
    let request = harness.message.decode_envelope().unwrap().request;
    assert_eq!(request.publish_mode, PublishMode::None);
    let disposition = harness.deliver().await;
    if disposition != QueueDisposition::Acknowledge {
        let local = harness.store.get_run(harness.run_id);
        let launch = harness.store.container_launch(harness.run_id);
        let workspace_entries = std::fs::read_dir(&harness.workspace_root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let canonical = harness.simulator.snapshot(harness.run_id).await.unwrap();
        panic!(
            "publication-off fixture delivery was not acknowledged: disposition={disposition:?}, local={local:?}, launch={launch:?}, workspace_entries={workspace_entries:?}, canonical_status={:?}, claims={}, starts={}",
            canonical.status,
            canonical.callback_count("claim"),
            canonical.callback_count("started")
        );
    }

    let launch = harness
        .wait_for_state(ContainerLaunchState::CleanupCompleted)
        .await;
    assert_eq!(launch.outcome_class.as_deref(), Some("pi_completed"));
    assert_eq!(launch.resolved_commit.as_deref(), Some(FIXTURE_COMMIT));
    assert_eq!(
        launch.repository_url.as_deref(),
        Some(TEST_PI_FIXTURE_REPOSITORY_URL)
    );

    let identity = WorkspaceIdentity::parse(launch.workspace_identity.as_deref().unwrap()).unwrap();
    let policy =
        RepositoryPolicy::new(&harness.workspace_root, [TEST_PI_FIXTURE_REPOSITORY_URL]).unwrap();
    let workspace = policy
        .restore_prepared_workspace(
            identity.clone(),
            TEST_PI_FIXTURE_REPOSITORY_URL,
            "main",
            FIXTURE_COMMIT,
        )
        .await
        .unwrap();
    let contents = std::fs::read(workspace.path().join("README.md")).unwrap();
    let changes = policy.inspect_changes(&workspace).await.unwrap();
    verify_exact_fixture_changes(&changes, &contents)
        .expect("trusted inspection accepts exactly the approved README edit");
    assert_eq!(
        run_approved_fixture_validations(request.validation_commands.as_deref(), &contents)
            .unwrap(),
        ["fixture:readme-exact-v1:passed"]
    );

    let callbacks = harness.coordinator.replay_pending_callbacks(100).await;
    assert_eq!(
        callbacks.delivered, 1,
        "completion is acknowledged by Soyuz"
    );
    let snapshot = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(snapshot.status, SoyuzRunStatus::Completed);
    assert_eq!(snapshot.callback_count("completed"), 1);
    assert_eq!(snapshot.publication_evidence_count, 0);
    assert_eq!(snapshot.eligible_publication_intent_count(), 0);
    assert_eq!(snapshot.request_count("publication-intents"), 0);
    assert_eq!(snapshot.request_count("publication-manifests"), 0);

    let docker = docker(&harness.docker_socket).await;
    assert_container_absent(&docker, &launch.container_name).await;
    harness.cleanup_workspace(&launch).await;
    harness.stop_ipc().await;
}

#[tokio::test]
#[ignore = "requires Docker, the pinned Pi image, and the local mock-inference broker stack"]
async fn managed_fleet_runtime_runs_the_bounded_fixture_once_after_a_lost_claim_reply() {
    let mut harness = Harness::new_without_publication().await;
    harness
        .simulator
        .fail_after_commit_once(harness.run_id, "completed")
        .await;
    let envelope = harness.message.decode_envelope().unwrap();
    let api = Arc::new(ManagedPiFixtureApi {
        simulator: harness.simulator.clone(),
        soyuz: harness.soyuz_client.clone(),
        envelope,
        worker_id: harness.worker_id.clone(),
        assignment: tokio::sync::Mutex::new(None),
        calls: AtomicUsize::new(0),
        request_ids: StdMutex::new(Vec::new()),
    });
    let coordinator = Arc::new(
        AuthorizationCoordinator::new(
            Arc::new(harness.soyuz_client.clone()),
            harness.store.clone(),
            harness.worker_id.clone(),
        )
        .with_managed_fleet_synthetic_fixture_for_test(),
    );
    harness.coordinator = Arc::clone(&coordinator);
    let runtime = ManagedFleetRuntime::new(
        harness.worker_id.clone(),
        api.clone(),
        Arc::clone(&coordinator),
        harness.store.clone(),
        Duration::from_secs(15),
    );
    let (shutdown, receiver) = watch::channel(false);
    let runtime_task = tokio::spawn(runtime.run(receiver));

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if harness.store.get_run(harness.run_id).is_ok_and(|record| {
                record.lifecycle_state == LocalLifecycleState::StartAuthorizationPersisted
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("managed assignment reached durable start authorization before controller restart");
    assert!(
        harness
            .store
            .container_launch(harness.run_id)
            .unwrap()
            .is_none()
    );
    let started_before_recovery = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(started_before_recovery.callback_count("started"), 1);
    assert_eq!(started_before_recovery.callback_count("completed"), 0);
    let _ = shutdown.send(true);
    runtime_task.await.unwrap();

    // Reopen the exact v10 database, then let recovery reconstruct the fixed
    // managed assignment from durable provenance and perform the one supervisor
    // handoff. This is the real controller -> supervisor -> worker route.
    let restarted_store =
        SqliteStore::open(harness._directory.path().join("state/fossil.sqlite3")).unwrap();
    harness.store = restarted_store.clone();
    let supervisor_client = SupervisorIpcClient::new(&harness.socket_path, IPC_TOKEN).unwrap();
    let coordinator = Arc::new(
        AuthorizationCoordinator::new(
            Arc::new(harness.soyuz_client.clone()),
            restarted_store,
            harness.worker_id.clone(),
        )
        .with_managed_fleet_synthetic_fixture_for_test()
        .with_supervisor_client(supervisor_client.clone()),
    );
    harness.coordinator = Arc::clone(&coordinator);
    assert_eq!(
        RecoveryManager::new(Arc::clone(&coordinator))
            .reconcile_run(harness.run_id)
            .await,
        RecoveryOutcome::Recovered
    );
    assert_eq!(supervisor_client.metrics().requests, 1);

    let launch = harness
        .wait_for_state(ContainerLaunchState::CleanupCompleted)
        .await;
    assert_eq!(launch.outcome_class.as_deref(), Some("pi_completed"));
    assert_eq!(launch.resolved_commit.as_deref(), Some(FIXTURE_COMMIT));
    assert_eq!(
        launch.repository_url.as_deref(),
        Some(TEST_PI_FIXTURE_REPOSITORY_URL)
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while harness.store.pending_callbacks().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("trusted worker completion reached the durable callback outbox");

    let first_replay = coordinator.replay_pending_callbacks(100).await;
    assert_eq!(
        first_replay.retried, 1,
        "lost completion reply stays durable"
    );
    let second_replay = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let replay = coordinator.replay_pending_callbacks(100).await;
            if replay.delivered > 0 {
                break replay;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the bounded retry eventually delivers the exact same completion");
    assert_eq!(second_replay.delivered, 1);
    let canonical = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(canonical.status, SoyuzRunStatus::Completed);
    assert_eq!(canonical.callback_count("completed"), 1);
    assert_eq!(canonical.publication_evidence_count, 0);
    assert_eq!(canonical.eligible_publication_intent_count(), 0);

    let request_ids = api.request_ids.lock().unwrap().clone();
    assert!(request_ids.len() >= 2, "claim reply was lost and retried");
    assert_eq!(
        request_ids[0], request_ids[1],
        "lost reply reuses the durable request ID"
    );
    assert_eq!(api.calls.load(Ordering::SeqCst), request_ids.len());
    assert_eq!(harness.store.run_count().unwrap(), 1);
    assert_eq!(
        harness
            .store
            .execution_descriptor(harness.run_id)
            .unwrap()
            .unwrap()
            .workload_kind,
        fossil_storage::WorkloadKind::PiCodingV1
    );

    harness.cleanup_workspace(&launch).await;
    harness.stop_ipc().await;
}

#[tokio::test]
#[ignore = "requires Docker, the pinned ARM64 Pi worker image, and the local mock-inference broker stack"]
async fn pi_fixture_coordinator_reconstruction_and_duplicate_complete_once_with_publication_off() {
    let mut harness = Harness::new_without_publication_with_barrier().await;
    let request = harness.message.decode_envelope().unwrap().request;
    assert_eq!(request.publish_mode, PublishMode::None);
    let captured_logs = Arc::new(StdMutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(CaptureWriter(Arc::clone(&captured_logs)))
        .finish();
    let dispatch = tracing::Dispatch::new(subscriber);
    assert_eq!(
        harness.deliver().with_subscriber(dispatch.clone()).await,
        QueueDisposition::Acknowledge
    );
    harness.wait_for_publication_barrier().await;

    let initial_launch = harness
        .store
        .container_launch(harness.run_id)
        .unwrap()
        .expect("Pi worker launch is durably recorded before terminal finalization");
    assert_eq!(
        initial_launch.workload_kind,
        fossil_storage::WorkloadKind::PiCodingV1
    );
    assert_eq!(initial_launch.state, ContainerLaunchState::ContainerRunning);
    let initial_container_id = initial_launch.container_id.clone();
    let identity =
        WorkspaceIdentity::parse(initial_launch.workspace_identity.as_deref().unwrap()).unwrap();
    let worker_token = std::fs::read_to_string(
        harness
            .workspace_root
            .join(format!("{}.gateway-token", identity.as_str())),
    )
    .unwrap();
    let gateway_signing_key = harness.gateway_signing_key.expose_secret().to_owned();

    // Reconstruct the controller coordinator over durable SQLite state before
    // redelivering the same envelope. The supervisor and worker remain active.
    let supervisor = SupervisorIpcClient::new(&harness.socket_path, IPC_TOKEN).unwrap();
    harness.coordinator = Arc::new(
        AuthorizationCoordinator::new(
            Arc::new(harness.soyuz_client.clone()),
            harness.store.clone(),
            harness.worker_id.clone(),
        )
        .with_pi_fixture_pilot_without_publication_for_test(
            harness.scenario.repository_url(),
            harness.scenario.task_prompt(),
        )
        .with_supervisor_client(supervisor),
    );
    assert_eq!(
        harness.deliver().with_subscriber(dispatch).await,
        QueueDisposition::Acknowledge
    );
    assert_eq!(harness.coordinator.metrics().duplicate_deliveries, 1);
    let captured_logs = String::from_utf8(captured_logs.lock().unwrap().clone()).unwrap();
    let disposition_events = captured_logs
        .lines()
        .filter(|line| line.contains("processing_disposition"))
        .collect::<Vec<_>>();
    assert_eq!(disposition_events.len(), 2);
    assert!(disposition_events[0].contains("supervisor_launch_accepted"));
    assert!(disposition_events[1].contains("supervisor_resume_accepted"));
    for event in disposition_events {
        assert!(event.contains(harness.message.id.as_str()));
        assert!(event.contains(&harness.run_id.to_string()));
        assert!(event.contains("Acknowledge"));
        assert!(!event.contains(&harness.message.body));
        assert!(!event.contains(harness.message.lease_id.as_str()));
        assert!(!event.contains(SOYUZ_TOKEN));
        assert!(!event.contains(IPC_TOKEN));
        assert!(!event.contains(worker_token.trim()));
        assert!(!event.contains(&gateway_signing_key));
        assert!(!event.contains(TASK_PROMPT));
    }
    let replayed_launch = harness
        .store
        .container_launch(harness.run_id)
        .unwrap()
        .expect("duplicate is correlated with the existing launch");
    assert_eq!(replayed_launch.container_id, initial_container_id);
    assert_eq!(
        replayed_launch.container_name,
        initial_launch.container_name
    );
    let run_containers = Command::new("docker")
        .args([
            "ps",
            "-aq",
            "--filter",
            &format!("label=io.rusty-fossil.run-id={}", harness.run_id),
        ])
        .output()
        .expect("Docker CLI can list the one fixture run");
    assert!(run_containers.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run_containers.stdout)
            .lines()
            .count(),
        1,
        "coordinator reconstruction and duplicate delivery must not create a second Pi worker"
    );

    harness.release_publication_barrier();
    let completed = harness
        .wait_for_state(ContainerLaunchState::CleanupCompleted)
        .await;
    assert_eq!(completed.outcome_class.as_deref(), Some("pi_completed"));
    let identity =
        WorkspaceIdentity::parse(completed.workspace_identity.as_deref().unwrap()).unwrap();
    let policy =
        RepositoryPolicy::new(&harness.workspace_root, [TEST_PI_FIXTURE_REPOSITORY_URL]).unwrap();
    let workspace = policy
        .restore_prepared_workspace(
            identity.clone(),
            TEST_PI_FIXTURE_REPOSITORY_URL,
            "main",
            FIXTURE_COMMIT,
        )
        .await
        .unwrap();
    let resulting_readme = std::fs::read(workspace.path().join("README.md")).unwrap();
    let changes = policy.inspect_changes(&workspace).await.unwrap();
    verify_exact_fixture_changes(&changes, &resulting_readme)
        .expect("trusted host validation accepts only the deterministic README edit");
    assert_eq!(
        run_approved_fixture_validations(request.validation_commands.as_deref(), &resulting_readme)
            .unwrap(),
        ["fixture:readme-exact-v1:passed"]
    );
    assert_eq!(
        harness
            .coordinator
            .replay_pending_callbacks(100)
            .await
            .delivered,
        1
    );
    let canonical = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(canonical.status, SoyuzRunStatus::Completed);
    assert_eq!(canonical.callback_count("completed"), 1);
    assert_eq!(canonical.request_count("claim"), 1);
    assert_eq!(canonical.request_count("started"), 1);
    assert_eq!(canonical.request_count("publication-intents"), 0);
    assert_eq!(canonical.request_count("publication-manifests"), 0);
    assert_eq!(canonical.publication_evidence_count, 0);

    let docker = docker(&harness.docker_socket).await;
    assert_container_absent(&docker, &completed.container_name).await;
    harness.cleanup_workspace(&completed).await;
    harness.stop_ipc().await;
}

fn mock_provider_accepted_requests() -> usize {
    let provider = required("FOSSIL_PI_PILOT_MOCK_PROVIDER_CONTAINER_ID");
    let output = Command::new("docker")
        .args(["logs", &provider])
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout)
        .matches("mock-provider: accepted")
        .count()
}

#[tokio::test]
#[ignore = "requires the isolated mock broker, pinned Pi image, and staged Testacoda source"]
async fn testacoda_pr_fixture_handoff_replays_without_another_launch() {
    // The fixture uses the real pinned worker and mock inference. The test
    // drives the production trusted handoff while the exit barrier is held.
    let mut harness = Harness::build(true, PublishMode::Pr, PilotScenario::Testacoda).await;
    let request = harness.message.decode_envelope().unwrap().request;
    assert!(testacoda_pr_request_matches(&request));
    let mut denied = request.clone();
    denied.changed_files_allowlist = Some(vec!["README.md".into(), "other".into()]);
    assert!(!testacoda_pr_request_matches(&denied));
    let mut denied_message = harness.message.clone();
    let mut denied_envelope = denied_message.decode_envelope().unwrap();
    denied_envelope.request = denied;
    denied_message.body = base64::engine::general_purpose::STANDARD
        .encode(serde_json::to_vec(&denied_envelope).unwrap());
    assert_eq!(
        harness.coordinator.process(denied_message).await,
        QueueDisposition::Acknowledge
    );
    assert!(harness.store.get_run(harness.run_id).is_err());
    let rejected_scope = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(rejected_scope.request_count("publication-intents"), 0);
    assert_eq!(harness.deliver().await, QueueDisposition::Acknowledge);
    harness.wait_for_publication_barrier().await;
    let launch = harness
        .store
        .container_launch(harness.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        launch.resolved_commit.as_deref(),
        Some(TESTACODA_BASE_COMMIT)
    );
    let identity = WorkspaceIdentity::parse(launch.workspace_identity.as_deref().unwrap()).unwrap();
    let policy =
        RepositoryPolicy::new(&harness.workspace_root, [TESTACODA_REPOSITORY_URL]).unwrap();
    let workspace = policy
        .restore_prepared_workspace(
            identity,
            TESTACODA_REPOSITORY_URL,
            "main",
            TESTACODA_BASE_COMMIT,
        )
        .await
        .unwrap();
    let run = harness.store.get_run(harness.run_id).unwrap();
    let started = harness
        .soyuz_client
        .reconcile_started(
            harness.run_id,
            run.start_callback_id.unwrap(),
            harness.worker_id.clone(),
            run.claim_callback_id.unwrap(),
        )
        .await
        .unwrap();
    let gate = harness
        .soyuz_client
        .verify_execution_gate(&started)
        .await
        .unwrap();
    let readme = workspace.path().join("README.md");
    let approved = std::fs::read(&readme).unwrap();
    assert_eq!(
        approved,
        std::fs::read(required_path("FOSSIL_PI_PILOT_EXPECTED_README_FILE")).unwrap()
    );
    assert!(mock_provider_accepted_requests() > 0);
    let inference_count = mock_provider_accepted_requests();

    // A corrupted result must leave no manifest, validation event or intent.
    std::fs::write(&readme, [approved.as_slice(), b"unexpected\n"].concat()).unwrap();
    assert!(
        handoff_validated_testacoda_pr(
            &harness.store,
            &harness.soyuz_client,
            &gate,
            &policy,
            &workspace
        )
        .await
        .is_err()
    );
    let rejected = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(rejected.request_count("publication-manifests"), 0);
    assert_eq!(rejected.publication_evidence_count, 0);
    assert_eq!(rejected.eligible_publication_intent_count(), 0);
    assert!(
        harness
            .store
            .publication_artifact(harness.run_id)
            .unwrap()
            .is_none()
    );
    std::fs::write(&readme, &approved).unwrap();

    harness
        .simulator
        .fail_after_commit_once(harness.run_id, "publication-manifests")
        .await;
    assert!(
        handoff_validated_testacoda_pr(
            &harness.store,
            &harness.soyuz_client,
            &gate,
            &policy,
            &workspace
        )
        .await
        .is_err()
    );
    let reserved = harness
        .store
        .publication_artifact(harness.run_id)
        .unwrap()
        .unwrap();
    harness
        .simulator
        .fail_after_commit_once(harness.run_id, "events")
        .await;
    assert!(
        handoff_validated_testacoda_pr(
            &harness.store,
            &harness.soyuz_client,
            &gate,
            &policy,
            &workspace
        )
        .await
        .is_err()
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    harness
        .simulator
        .fail_after_commit_once(harness.run_id, "publication-intents")
        .await;
    assert!(
        handoff_validated_testacoda_pr(
            &harness.store,
            &harness.soyuz_client,
            &gate,
            &policy,
            &workspace
        )
        .await
        .is_err()
    );
    let reopened =
        SqliteStore::open(harness._directory.path().join("state/fossil.sqlite3")).unwrap();
    handoff_validated_testacoda_pr(&reopened, &harness.soyuz_client, &gate, &policy, &workspace)
        .await
        .unwrap();
    let once = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(once.publication_evidence_count, 1);
    assert_eq!(once.eligible_publication_intent_count(), 1);
    assert_eq!(once.callback_count("events"), 1);
    let publication_id = once
        .publication_intent
        .as_ref()
        .unwrap()
        .publication_id
        .clone();
    let restored = reopened
        .publication_artifact(harness.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(restored.artifact_id, reserved.artifact_id);
    assert_eq!(restored.validation_event_id, reserved.validation_event_id);
    handoff_validated_testacoda_pr(&reopened, &harness.soyuz_client, &gate, &policy, &workspace)
        .await
        .unwrap();
    let repeated = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(
        repeated.publication_intent.as_ref().unwrap().publication_id,
        publication_id
    );
    assert_eq!(
        repeated.request_count("publication-intents"),
        once.request_count("publication-intents")
    );
    assert_eq!(repeated.callback_count("events"), 1);

    harness
        .simulator
        .fail_after_commit_once(harness.run_id, "completed")
        .await;
    harness.release_publication_barrier();
    let completed = harness
        .wait_for_state(ContainerLaunchState::CleanupCompleted)
        .await;
    assert_eq!(completed.outcome_class.as_deref(), Some("pi_completed"));
    let terminal_id = completed.terminal_callback_id.unwrap();
    let first_completion = harness.coordinator.replay_pending_callbacks(100).await;
    assert_eq!(first_completion.retried, 1);
    assert_eq!(
        harness
            .simulator
            .snapshot(harness.run_id)
            .await
            .unwrap()
            .status,
        SoyuzRunStatus::Completed
    );
    harness.stop_ipc().await;
    let ipc =
        SupervisorIpcClient::new(harness._directory.path().join("unused.sock"), IPC_TOKEN).unwrap();
    let controller = AuthorizationCoordinator::new(
        Arc::new(harness.soyuz_client.clone()),
        reopened,
        harness.worker_id.clone(),
    )
    .with_pi_fixture_pilot_for_test(
        TESTACODA_REPOSITORY_URL,
        fossil_workspace::TESTACODA_TASK_PROMPT,
    )
    .with_testacoda_pr()
    .with_supervisor_client(ipc.clone());
    let mut delivered = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if controller.replay_pending_callbacks(100).await.delivered == 1 {
            delivered = true;
            break;
        }
    }
    assert!(delivered);
    assert_eq!(
        harness
            .store
            .container_launch(harness.run_id)
            .unwrap()
            .unwrap()
            .terminal_callback_id,
        Some(terminal_id)
    );
    let mut duplicate = harness.message.clone();
    duplicate.id = QueueMessageId::parse(format!("duplicate-{}", uuid::Uuid::now_v7())).unwrap();
    duplicate.lease_id = QueueLeaseId::parse(format!("lease-{}", uuid::Uuid::now_v7())).unwrap();
    assert_eq!(
        controller.process(duplicate).await,
        QueueDisposition::Acknowledge
    );
    assert_eq!(ipc.metrics().requests, 0);
    assert_eq!(mock_provider_accepted_requests(), inference_count);
    let final_state = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(final_state.callback_count("completed"), 1);
    assert_eq!(final_state.request_count("completed"), 2);
    assert_eq!(final_state.publication_evidence_count, 1);
    assert_eq!(final_state.eligible_publication_intent_count(), 1);
    assert_eq!(
        final_state
            .publication_intent
            .as_ref()
            .unwrap()
            .publication_id,
        publication_id
    );
    harness.cleanup_workspace(&completed).await;
    println!(
        "Offline PR fixture: run={} artifact={} validation_event={} publication={} terminal_event={} completion=1 duplicate_launches=0",
        harness.run_id,
        reserved.artifact_id,
        reserved.validation_event_id,
        publication_id,
        terminal_id
    );
}

#[tokio::test]
#[ignore = "requires Docker, the exact Testacoda source checkout, and the local mock-inference broker stack"]
async fn approved_testacoda_readme_link_is_validated_with_publication_off() {
    let mut harness = Harness::new_testacoda_without_publication().await;
    let request = harness.message.decode_envelope().unwrap().request;
    assert_eq!(request.publish_mode, PublishMode::None);
    assert_eq!(request.repo_url.as_str(), TESTACODA_REPOSITORY_URL);
    assert_eq!(request.git_ref, "main");
    assert_eq!(
        request.changed_files_allowlist,
        Some(vec!["README.md".to_owned()])
    );

    let disposition = harness.deliver().await;
    assert_eq!(disposition, QueueDisposition::Acknowledge);
    let accepted_run = harness.store.get_run(harness.run_id).unwrap();
    assert!(
        accepted_run.start_authorized,
        "an acknowledged Testacoda request must have reached start authorization"
    );
    assert!(
        harness
            .store
            .container_launch(harness.run_id)
            .unwrap()
            .is_some(),
        "Testacoda must have a persisted worker launch before waiting for its exit barrier"
    );
    harness.wait_for_publication_barrier().await;

    let launch = harness
        .store
        .container_launch(harness.run_id)
        .unwrap()
        .expect("Testacoda Pi launch remains persisted before terminal completion");
    assert_eq!(
        launch.resolved_commit.as_deref(),
        Some(TESTACODA_BASE_COMMIT)
    );
    assert_eq!(
        launch.repository_url.as_deref(),
        Some(TESTACODA_REPOSITORY_URL)
    );
    assert_eq!(launch.state, ContainerLaunchState::ContainerRunning);
    assert!(
        launch.exit_code.is_none(),
        "Docker exit status is not persisted while the exit barrier is held"
    );
    assert!(
        launch.outcome_class.is_none(),
        "terminal outcome is not persisted while the exit barrier is held"
    );

    let identity = WorkspaceIdentity::parse(launch.workspace_identity.as_deref().unwrap()).unwrap();
    let policy =
        RepositoryPolicy::new(&harness.workspace_root, [TESTACODA_REPOSITORY_URL]).unwrap();
    let workspace = policy
        .restore_prepared_workspace(
            identity,
            TESTACODA_REPOSITORY_URL,
            "main",
            TESTACODA_BASE_COMMIT,
        )
        .await
        .unwrap();
    let base_readme = std::fs::read(harness.source_repository.join("README.md")).unwrap();
    let base_commit = git_output(&harness.source_repository, &["rev-parse", "HEAD"]);
    let base_readme_blob = git_output(&harness.source_repository, &["hash-object", "README.md"]);
    assert_eq!(base_commit, TESTACODA_BASE_COMMIT);
    assert_eq!(base_readme_blob, TESTACODA_README_BASE_BLOB);
    let resulting_readme = std::fs::read(workspace.path().join("README.md")).unwrap();
    let changes = policy.inspect_changes(&workspace).await.unwrap();
    verify_testacoda_changes(
        &base_commit,
        &base_readme_blob,
        &base_readme,
        &changes,
        &resulting_readme,
    )
    .expect("trusted inspection accepts the exact pinned Testacoda README edit");
    assert_eq!(
        trusted_testacoda_diff_sha256(&base_readme, &resulting_readme).unwrap(),
        format!("sha256:{TESTACODA_DIFF_SHA256}"),
        "the exact three-context diff matches the Soyuz #175 checklist digest"
    );
    assert_eq!(
        resulting_readme,
        std::fs::read(required_path("FOSSIL_PI_PILOT_EXPECTED_README_FILE")).unwrap(),
        "mock inference response matches independently computed trusted output"
    );
    assert_eq!(
        run_testacoda_validation(
            request.validation_commands.as_deref(),
            &base_commit,
            &base_readme_blob,
            &base_readme,
            &changes,
            &resulting_readme,
        )
        .unwrap(),
        [format!("{TESTACODA_VALIDATION}:passed")]
    );

    let local_run = harness.store.get_run(harness.run_id).unwrap();
    assert!(local_run.start_authorized);
    let claim_callback_id = local_run.claim_callback_id.unwrap();
    let artifact_id = uuid::Uuid::now_v7();
    let validation_event_id = EventId::parse(&uuid::Uuid::now_v7().to_string()).unwrap();
    let allowed_paths = request
        .changed_files_allowlist
        .clone()
        .expect("Testacoda request carries an explicit changed-file allowlist");
    let built = fossil_publication::build_artifact(
        &policy,
        &workspace,
        artifact_id,
        uuid::Uuid::parse_str(&harness.run_id.to_string()).unwrap(),
        Some(&allowed_paths),
        request.max_diff_bytes,
    )
    .await
    .unwrap();
    assert_eq!(built.artifact.repository.owner, "cyanautomation");
    assert_eq!(built.artifact.repository.name, "testacoda");
    assert_eq!(built.artifact.base_ref, "main");
    assert_eq!(built.artifact.base_sha, TESTACODA_BASE_COMMIT);
    assert_eq!(built.artifact.file_count, 1);
    assert_eq!(built.artifact.files[0].path, "README.md");
    assert_eq!(built.artifact.files[0].operation, "modify");
    assert_eq!(
        built.artifact.files[0].base_blob_sha.as_deref(),
        Some(TESTACODA_README_BASE_BLOB)
    );
    let content = built.artifact.files[0].content.as_ref().unwrap();
    assert_eq!(content.byte_length, resulting_readme.len());
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&content.data)
            .unwrap(),
        resulting_readme
    );

    let reserved = harness
        .store
        .reserve_publication_artifact(
            harness.run_id,
            harness.worker_id.clone(),
            claim_callback_id,
            artifact_id,
            validation_event_id,
            built.canonical_json.clone(),
        )
        .unwrap();
    assert_eq!(reserved.artifact_digest, built.digest);
    let manifest_receipt = harness
        .soyuz_client
        .upload_publication_manifest(
            harness.run_id,
            &harness.worker_id,
            claim_callback_id,
            artifact_id,
            reserved.canonical_manifest,
        )
        .await
        .unwrap();
    assert_eq!(manifest_receipt.artifact_digest, built.digest);
    harness
        .store
        .mark_publication_manifest_uploaded(harness.run_id, artifact_id, &built.digest)
        .unwrap();
    assert_eq!(
        harness
            .store
            .enqueue_publication_validation_evidence(
                harness.run_id,
                harness.worker_id.clone(),
                claim_callback_id,
            )
            .unwrap(),
        fossil_storage::CallbackEnqueueResult::Enqueued
    );
    assert_eq!(
        harness
            .coordinator
            .replay_pending_callbacks(100)
            .await
            .delivered,
        1,
        "the trusted validation evidence is delivered to the local simulator"
    );
    let evidence = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(evidence.publication_evidence_count, 1);
    assert_eq!(evidence.request_count("publication-manifests"), 1);
    assert_eq!(evidence.request_count("publication-intents"), 0);
    let evidence_payload = evidence.event_payloads.last().unwrap();
    assert_eq!(
        evidence_payload["publicationEvidence"]["artifactId"],
        artifact_id.to_string()
    );
    assert_eq!(
        evidence_payload["publicationEvidence"]["artifactDigest"],
        built.digest
    );
    assert_eq!(
        evidence_payload["publicationEvidence"]["baseSha"],
        TESTACODA_BASE_COMMIT
    );
    assert_eq!(evidence.status, SoyuzRunStatus::Running);
    assert_eq!(evidence.eligible_publication_intent_count(), 0);

    harness.release_publication_barrier();
    let completed_launch = harness
        .wait_for_state(ContainerLaunchState::CleanupCompleted)
        .await;
    assert_eq!(
        completed_launch.outcome_class.as_deref(),
        Some("pi_completed")
    );
    harness.cleanup_workspace(&completed_launch).await;
    harness.stop_ipc().await;
    assert_eq!(
        harness
            .coordinator
            .replay_pending_callbacks(100)
            .await
            .delivered,
        1,
        "one terminal completion callback is delivered"
    );
    let terminal = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(terminal.status, SoyuzRunStatus::Completed);
    assert_eq!(terminal.callback_count("completed"), 1);
    assert_eq!(terminal.eligible_publication_intent_count(), 0);
    assert_eq!(terminal.publication_evidence_count, 1);
    assert_eq!(terminal.request_count("publication-manifests"), 1);
    assert_eq!(terminal.request_count("publication-intents"), 0);
    let terminal_callback_id = completed_launch
        .terminal_callback_id
        .expect("terminal callback ID is durably recorded");
    println!(
        "Testacoda evidence: run={} host=Agentlab-linux-arm64 worker_index=sha256:830ff8c9b552c953d852ca428eab5cc00c124e6d2d2ad95ce2b65dde603ccb86 base={} README_blob={} diff_sha256=sha256:{} artifact_id={} artifact_digest={} validation_event_id={} terminal_callback_id={} artifact_manifest_transfers=1 validation_evidence_events=1 completion_count=1 publication_attempts=0 publication_intents=0 live_queue_deliveries=0 live_provider_inference=0 github_writes=0",
        harness.run_id,
        TESTACODA_BASE_COMMIT,
        TESTACODA_README_BASE_BLOB,
        TESTACODA_DIFF_SHA256,
        artifact_id,
        built.digest,
        validation_event_id,
        terminal_callback_id,
    );
}

#[tokio::test]
#[ignore = "requires Docker, pinned Pi image build, and the local test broker Compose stack"]
async fn real_pi_run_is_authorised_diffed_and_replayed_once() {
    let mut harness = Harness::new_with_publication_barrier().await;
    harness
        .simulator
        .fail_after_commit_once(harness.run_id, "completed")
        .await;
    assert_eq!(harness.deliver().await, QueueDisposition::Acknowledge);
    let running = harness
        .wait_for_state(ContainerLaunchState::ContainerRunning)
        .await;
    assert_broker_only_network(
        running
            .container_id
            .as_deref()
            .expect("running Pi fixture has a container ID"),
    );
    let token_path = run_token_path(&harness, &running);
    let signer = GatewayTokenSigner::new(harness.gateway_signing_key.clone()).unwrap();
    let token = std::fs::read_to_string(&token_path).unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let claims = signer.verify(token.trim(), now_ms).unwrap();
    assert_eq!(claims.run_id, running.run_id);
    assert_eq!(claims.worker_id, running.worker_id);
    assert_eq!(claims.claim_callback_id, running.claim_callback_id);
    assert_eq!(claims.start_callback_id, running.start_callback_id);
    let network_probe = run_node_probe(&token_path, NETWORK_PROBE_SCRIPT);
    assert_eq!(network_probe["brokerHealth"], 204);
    assert_eq!(network_probe["providerBlocked"], true);

    harness.wait_for_publication_barrier().await;
    let active_launch = harness
        .store
        .container_launch(harness.run_id)
        .unwrap()
        .expect("Pi launch remains persisted at the pre-terminal barrier");
    assert_eq!(active_launch.state, ContainerLaunchState::ContainerRunning);
    assert_eq!(
        active_launch.resolved_commit.as_deref(),
        Some(FIXTURE_COMMIT)
    );
    let local_run = harness.store.get_run(harness.run_id).unwrap();
    assert_eq!(
        local_run.lifecycle_state,
        LocalLifecycleState::ExecutionActive
    );
    assert!(local_run.start_authorized);
    let claim_callback_id = local_run.claim_callback_id.unwrap();
    assert_eq!(claim_callback_id, running.claim_callback_id);
    let active_canonical = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(active_canonical.status, SoyuzRunStatus::Running);
    assert_eq!(active_canonical.worker_id.as_deref(), Some(WORKER_ID));
    assert_eq!(
        active_canonical.claim_callback_id.as_deref(),
        Some(claim_callback_id.to_string().as_str())
    );

    let identity =
        WorkspaceIdentity::parse(active_launch.workspace_identity.as_deref().unwrap()).unwrap();
    let policy =
        RepositoryPolicy::new(&harness.workspace_root, [TEST_PI_FIXTURE_REPOSITORY_URL]).unwrap();
    let workspace = policy
        .restore_prepared_workspace(
            identity.clone(),
            TEST_PI_FIXTURE_REPOSITORY_URL,
            "main",
            FIXTURE_COMMIT,
        )
        .await
        .unwrap();
    let changes = policy.inspect_changes(&workspace).await.unwrap();
    let resulting_readme = std::fs::read(workspace.path().join("README.md")).unwrap();
    verify_exact_fixture_changes(&changes, &resulting_readme)
        .expect("trusted controller independently verifies the exact intended diff");
    assert_eq!(
        std::fs::read(harness.source_repository.join("README.md")).unwrap(),
        BASE_CONTENT,
        "trusted source fixture remained unchanged"
    );

    let request = harness.message.decode_envelope().unwrap().request;
    let validation_results =
        run_approved_fixture_validations(request.validation_commands.as_deref(), &resulting_readme)
            .expect("every approved fixture validation passed in trusted code");
    assert_eq!(validation_results, ["fixture:readme-exact-v1:passed"]);

    let artifact_id = uuid::Uuid::now_v7();
    let validation_event_id = EventId::parse(&uuid::Uuid::now_v7().to_string()).unwrap();
    let allowed_paths = request
        .changed_files_allowlist
        .clone()
        .expect("fixture run carries an explicit changed-file allowlist");
    let built = fossil_publication::build_artifact(
        &policy,
        &workspace,
        artifact_id,
        uuid::Uuid::parse_str(&harness.run_id.to_string()).unwrap(),
        Some(&allowed_paths),
        request.max_diff_bytes,
    )
    .await
    .unwrap();
    assert_eq!(built.artifact.base_ref, "main");
    assert_eq!(built.artifact.base_sha, FIXTURE_COMMIT);
    assert_eq!(built.artifact.file_count, 1);
    assert_eq!(built.artifact.files[0].path, "README.md");
    assert_eq!(built.artifact.files[0].operation, "modify");
    let artifact_content = built.artifact.files[0].content.as_ref().unwrap();
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&artifact_content.data)
            .unwrap(),
        resulting_readme,
        "canonical v1 content is the exact content that trusted validation checked"
    );
    assert_eq!(
        built.canonical_json,
        fossil_publication::canonicalize(&serde_json::to_value(&built.artifact).unwrap()).unwrap()
    );

    let reserved = harness
        .store
        .reserve_publication_artifact(
            harness.run_id,
            harness.worker_id.clone(),
            claim_callback_id,
            artifact_id,
            validation_event_id,
            built.canonical_json.clone(),
        )
        .unwrap();
    assert_eq!(reserved.artifact_digest, built.digest);
    assert_eq!(reserved.worker_id, harness.worker_id);
    assert_eq!(reserved.claim_callback_id, claim_callback_id);
    let uploaded = harness
        .soyuz_client
        .upload_publication_manifest(
            harness.run_id,
            &harness.worker_id,
            claim_callback_id,
            artifact_id,
            reserved.canonical_manifest.clone(),
        )
        .await
        .unwrap();
    assert_eq!(uploaded.artifact_digest, built.digest);
    assert_eq!(uploaded.size, built.canonical_json.len());
    harness
        .store
        .mark_publication_manifest_uploaded(harness.run_id, artifact_id, &built.digest)
        .unwrap();

    harness
        .simulator
        .fail_after_commit_once(harness.run_id, "events")
        .await;
    assert_eq!(
        harness
            .store
            .enqueue_publication_validation_evidence(
                harness.run_id,
                harness.worker_id.clone(),
                claim_callback_id,
            )
            .unwrap(),
        fossil_storage::CallbackEnqueueResult::Enqueued
    );
    let first_evidence = harness.coordinator.replay_pending_callbacks(100).await;
    assert_eq!(
        first_evidence.retried, 1,
        "validation evidence acknowledgement was lost"
    );
    let mut evidence_delivered = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if harness
            .coordinator
            .replay_pending_callbacks(100)
            .await
            .delivered
            == 1
        {
            evidence_delivered = true;
            break;
        }
    }
    assert!(
        evidence_delivered,
        "the same evidence callback is safely replayed"
    );
    let evidenced = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(evidenced.publication_evidence_count, 1);
    assert_eq!(evidenced.callback_count("events"), 1);
    let evidence_payload = evidenced.event_payloads.last().unwrap();
    assert_eq!(
        evidence_payload["publicationEvidence"]["artifactDigest"],
        built.digest
    );
    assert_eq!(
        evidence_payload["publicationEvidence"]["baseSha"],
        FIXTURE_COMMIT
    );
    assert_eq!(evidenced.status, SoyuzRunStatus::Running);
    assert_eq!(
        evidenced.claim_callback_id.as_deref(),
        Some(claim_callback_id.to_string().as_str())
    );

    let intent = PublicationIntentRequest {
        artifact_id,
        artifact_digest: built.digest.clone(),
        mode: PublicationMode::Pr,
        title: Some("Verify the isolated Pi fixture manifest".to_owned()),
        body: Some(
            "The trusted host verified the exact README change and fixture validation.".to_owned(),
        ),
    };
    harness
        .simulator
        .fail_after_commit_once(harness.run_id, "publication-intents")
        .await;
    assert!(
        harness
            .soyuz_client
            .register_publication_intent(
                harness.run_id,
                &harness.worker_id,
                claim_callback_id,
                intent.clone(),
            )
            .await
            .is_err()
    );
    let publication = harness
        .soyuz_client
        .register_publication_intent(
            harness.run_id,
            &harness.worker_id,
            claim_callback_id,
            intent.clone(),
        )
        .await
        .unwrap();
    let duplicate = harness
        .soyuz_client
        .register_publication_intent(
            harness.run_id,
            &harness.worker_id,
            claim_callback_id,
            intent,
        )
        .await
        .unwrap();
    assert_eq!(publication.publication_id, duplicate.publication_id);
    let intent_snapshot = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(intent_snapshot.eligible_publication_intent_count(), 1);
    assert_eq!(intent_snapshot.status, SoyuzRunStatus::Running);
    assert_eq!(intent_snapshot.worker_id.as_deref(), Some(WORKER_ID));
    assert_eq!(
        intent_snapshot.claim_callback_id.as_deref(),
        Some(claim_callback_id.to_string().as_str())
    );
    let intent_snapshot = intent_snapshot.publication_intent.unwrap();
    assert_eq!(intent_snapshot.state, "authorized");
    assert_eq!(intent_snapshot.artifact_digest, built.digest);
    assert_eq!(intent_snapshot.base_sha, FIXTURE_COMMIT);
    harness
        .store
        .mark_publication_intent_registered(harness.run_id, artifact_id, publication.publication_id)
        .unwrap();
    let stored = harness
        .store
        .publication_artifact(harness.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.publication_id, Some(publication.publication_id));

    harness.release_publication_barrier();

    let launch = harness
        .wait_for_state(ContainerLaunchState::CleanupCompleted)
        .await;
    assert_eq!(launch.container_id, running.container_id);
    assert_eq!(
        launch.workload_kind,
        fossil_storage::WorkloadKind::PiCodingV1
    );
    assert_eq!(launch.resolved_commit.as_deref(), Some(FIXTURE_COMMIT));
    assert_eq!(
        launch.repository_url.as_deref(),
        Some(TEST_PI_FIXTURE_REPOSITORY_URL)
    );
    assert_eq!(launch.authorized_git_ref.as_deref(), Some("main"));
    assert_eq!(
        launch.outcome_class.as_deref(),
        Some("pi_completed"),
        "worker must complete via the expected Pi tool call; launch={launch:?}"
    );
    assert_eq!(harness.store.execution_slot_owner().unwrap(), None);

    let docker = docker(&harness.docker_socket).await;
    assert_container_absent(&docker, &launch.container_name).await;
    harness.stop_ipc().await;
    harness.start_ipc().await;

    let first = harness.coordinator.replay_pending_callbacks(100).await;
    assert_eq!(
        first.retried, 1,
        "simulator accepted then lost the response"
    );
    assert_eq!(
        harness
            .simulator
            .snapshot(harness.run_id)
            .await
            .unwrap()
            .status,
        SoyuzRunStatus::Completed
    );
    let mut delivered = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let replay = harness.coordinator.replay_pending_callbacks(100).await;
        if replay.delivered == 1 {
            delivered = true;
            break;
        }
    }
    assert!(delivered, "callback outbox retried the same durable result");
    let canonical = harness.simulator.snapshot(harness.run_id).await.unwrap();
    assert_eq!(canonical.status, SoyuzRunStatus::Completed);
    assert_eq!(canonical.callback_count("completed"), 1);
    assert_eq!(canonical.request_count("completed"), 2);
    assert_eq!(canonical.eligible_publication_intent_count(), 1);
    assert_eq!(harness.store.pending_callbacks().unwrap().len(), 0);
    let scoped_token_probe = run_node_probe(&token_path, TOKEN_SCOPE_PROBE_SCRIPT);
    assert_eq!(scoped_token_probe["alteredFence"], 401);
    let requests_before_replay = scoped_token_probe["requestCount"].as_u64().unwrap();

    assert_eq!(harness.deliver().await, QueueDisposition::Acknowledge);
    let replayed_launch = harness
        .store
        .container_launch(harness.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(replayed_launch.container_id, launch.container_id);
    assert_eq!(
        replayed_launch.state,
        ContainerLaunchState::CleanupCompleted
    );
    assert_container_absent(&docker, &launch.container_name).await;
    let requests_after_replay =
        run_node_probe(&token_path, TOKEN_SCOPE_PROBE_SCRIPT)["requestCount"]
            .as_u64()
            .unwrap();
    assert_eq!(requests_after_replay, requests_before_replay);
    let revoked = run_node_probe(&token_path, REVOKE_PROBE_SCRIPT);
    assert_eq!(revoked["revoked"], 204);
    assert_eq!(revoked["replay"], 401);
    harness.cleanup_workspace(&launch).await;
    harness.stop_ipc().await;
    let _ = std::fs::metadata(harness._directory.path());
}

#[tokio::test]
#[ignore = "requires Docker and the local test broker Compose stack running in no-tool mode"]
async fn incomplete_pi_result_fails_closed_and_cleans_up() {
    let mut harness = Harness::new().await;
    assert_eq!(harness.deliver().await, QueueDisposition::Acknowledge);
    let launch = harness
        .wait_for_state(ContainerLaunchState::CleanupCompleted)
        .await;
    assert_ne!(launch.outcome_class.as_deref(), Some("pi_completed"));
    assert_eq!(launch.outcome_class.as_deref(), Some("execution_uncertain"));
    assert_eq!(
        harness
            .coordinator
            .replay_pending_callbacks(100)
            .await
            .delivered,
        1,
        "the durable failed outcome is delivered through the callback outbox"
    );
    assert_eq!(
        harness
            .simulator
            .snapshot(harness.run_id)
            .await
            .unwrap()
            .status,
        SoyuzRunStatus::Failed
    );
    assert_eq!(
        harness
            .simulator
            .snapshot(harness.run_id)
            .await
            .unwrap()
            .eligible_publication_intent_count(),
        0
    );
    let docker = docker(&harness.docker_socket).await;
    assert_container_absent(&docker, &launch.container_name).await;
    harness.cleanup_workspace(&launch).await;
    harness.stop_ipc().await;
}

#[tokio::test]
#[ignore = "requires Docker and the local fixture stack with the broker stopped for this case"]
async fn broker_outage_fails_closed_and_cleans_up() {
    let mut harness = Harness::new().await;
    stop_fixture_broker();
    assert_eq!(harness.deliver().await, QueueDisposition::Acknowledge);
    let launch = harness
        .wait_for_state(ContainerLaunchState::CleanupCompleted)
        .await;
    assert_ne!(launch.outcome_class.as_deref(), Some("pi_completed"));
    assert_eq!(
        harness
            .coordinator
            .replay_pending_callbacks(100)
            .await
            .delivered,
        1,
        "the broker outage is recorded through the durable callback path"
    );
    assert_eq!(
        harness
            .simulator
            .snapshot(harness.run_id)
            .await
            .unwrap()
            .status,
        SoyuzRunStatus::Failed
    );
    assert_eq!(
        harness
            .simulator
            .snapshot(harness.run_id)
            .await
            .unwrap()
            .eligible_publication_intent_count(),
        0
    );
    let docker = docker(&harness.docker_socket).await;
    assert_container_absent(&docker, &launch.container_name).await;
    harness.cleanup_workspace(&launch).await;
    harness.stop_ipc().await;
}

#[tokio::test]
#[ignore = "requires Docker and the local test broker Compose stack with a one-request fixture budget"]
async fn fixture_budget_exhaustion_fails_closed_and_cleans_up() {
    let mut harness = Harness::new().await;
    assert_eq!(harness.deliver().await, QueueDisposition::Acknowledge);
    let launch = harness
        .wait_for_state(ContainerLaunchState::CleanupCompleted)
        .await;
    assert_ne!(launch.outcome_class.as_deref(), Some("pi_completed"));
    assert_eq!(
        harness
            .coordinator
            .replay_pending_callbacks(100)
            .await
            .delivered,
        1,
        "budget exhaustion is delivered through the durable failure callback"
    );
    assert_eq!(
        harness
            .simulator
            .snapshot(harness.run_id)
            .await
            .unwrap()
            .status,
        SoyuzRunStatus::Failed
    );
    assert_eq!(
        harness
            .simulator
            .snapshot(harness.run_id)
            .await
            .unwrap()
            .eligible_publication_intent_count(),
        0
    );
    let token_path = run_token_path(&harness, &launch);
    let budget_report = run_node_probe(&token_path, BUDGET_PROBE_SCRIPT);
    assert_eq!(budget_report["exhausted"], 429);
    assert_eq!(budget_report["recordedRequests"], 1);
    let docker = docker(&harness.docker_socket).await;
    assert_container_absent(&docker, &launch.container_name).await;
    harness.cleanup_workspace(&launch).await;
    harness.stop_ipc().await;
}

#[tokio::test]
#[ignore = "requires Docker and the local test broker Compose stack in hold mode"]
async fn cancellation_stops_the_real_pi_worker_and_cleans_up() {
    let mut harness = Harness::new().await;
    assert_eq!(harness.deliver().await, QueueDisposition::Acknowledge);
    let _running = harness
        .wait_for_state(ContainerLaunchState::ContainerRunning)
        .await;
    assert_eq!(
        harness.store.execution_slot_owner().unwrap(),
        Some(harness.run_id)
    );
    let second_run = RunId::parse(&uuid::Uuid::now_v7().to_string()).unwrap();
    harness
        .simulator
        .seed_queued_run(second_run, "one-slot-denied-run")
        .await;
    let second = queue_message(second_run);
    let _ = harness.coordinator.process(second).await;
    let second_snapshot = harness.simulator.snapshot(second_run).await.unwrap();
    assert_eq!(second_snapshot.status, SoyuzRunStatus::Queued);
    assert_eq!(second_snapshot.callback_count("claim"), 0);
    harness
        .simulator
        .request_cancel(harness.run_id)
        .await
        .unwrap();
    let launch = harness
        .wait_for_state(ContainerLaunchState::CleanupCompleted)
        .await;
    assert_eq!(launch.outcome_class.as_deref(), Some("cancelled"));
    assert_eq!(
        harness
            .coordinator
            .replay_pending_callbacks(100)
            .await
            .delivered,
        1,
        "the durable cancellation is delivered through the callback outbox"
    );
    assert_eq!(
        harness
            .simulator
            .snapshot(harness.run_id)
            .await
            .unwrap()
            .status,
        SoyuzRunStatus::Cancelled
    );
    assert_eq!(
        harness
            .simulator
            .snapshot(harness.run_id)
            .await
            .unwrap()
            .eligible_publication_intent_count(),
        0
    );
    let docker = docker(&harness.docker_socket).await;
    assert_container_absent(&docker, &launch.container_name).await;
    harness.cleanup_workspace(&launch).await;
    harness.stop_ipc().await;
}

struct PublicationApiFixture {
    simulator: support::soyuz_simulator::SoyuzSimulator,
    client: SoyuzClient,
    run_id: RunId,
    artifact_id: uuid::Uuid,
    worker_id: WorkerId,
    claim_id: ClaimCallbackId,
    artifact_value: Value,
    artifact_digest: String,
    manifest: Vec<u8>,
    title: String,
    body: String,
}

impl PublicationApiFixture {
    async fn new() -> Self {
        Self::new_with_publish_mode("pr").await
    }

    async fn new_with_publish_mode(publish_mode: &str) -> Self {
        const RUN: &str = "019a6000-0000-7000-8000-000000000002";
        const ARTIFACT: &str = "019a6000-0000-7000-8000-000000000003";
        let run_id = RunId::parse(RUN).unwrap();
        let artifact_id = uuid::Uuid::parse_str(ARTIFACT).unwrap();
        let worker_id = WorkerId::parse("fixture-publication-worker").unwrap();
        let claim_id = ClaimCallbackId::parse("d744c5a2-1d8f-4a2e-bc4d-6813d6fc0133").unwrap();
        let publication_request: Value = serde_json::from_slice(include_bytes!(
            "../../fossil-publication/tests/fixtures/kirisame-pr-publication-request.json"
        ))
        .unwrap();
        let artifact_value = publication_request["value"]["artifact"].clone();
        let artifact_digest = publication_request["value"]["artifactDigest"]
            .as_str()
            .unwrap()
            .to_owned();
        let manifest = fossil_publication::canonicalize(&artifact_value).unwrap();
        let repository_url = format!(
            "https://github.com/{}/{}",
            artifact_value["repository"]["owner"].as_str().unwrap(),
            artifact_value["repository"]["name"].as_str().unwrap()
        );
        let request: SoyuzRunRequest = serde_json::from_value(serde_json::json!({
            "repoUrl": repository_url,
            "ref": artifact_value["baseRef"],
            "taskPrompt": "Use the checked in Kirisame contract fixture.",
            "taskMode": "patch",
            "publishMode": publish_mode,
            "changedFilesAllowlist": ["README.md", "docs/guide.md", "obsolete.txt"]
        }))
        .unwrap();
        let simulator = support::soyuz_simulator::SoyuzSimulator::start(SOYUZ_TOKEN)
            .await
            .unwrap();
        simulator
            .seed_queued_run_with_request(run_id, "publication-v1-fixture", request)
            .await;
        simulator
            .configure_publication_policy_for_test(
                run_id,
                repository_url,
                artifact_value["baseRef"].as_str().unwrap(),
                artifact_value["baseSha"].as_str().unwrap(),
                &["pr"],
            )
            .await;
        let client = SoyuzClient::new(
            SoyuzClientConfig::new(
                Url::parse(&simulator.uri()).unwrap(),
                SecretString::from(simulator.token().to_owned()),
                Duration::from_secs(2),
            )
            .unwrap(),
        )
        .unwrap();
        client
            .claim(WorkerClaimRequest {
                run_id,
                callback_id: claim_id,
                worker_id: worker_id.clone(),
                lease_seconds: Some(120),
            })
            .await
            .unwrap();
        client
            .started(StartedRequest {
                run_id,
                callback_id: EventId::parse("15870068-6723-4b70-9e9f-53b8271e032d").unwrap(),
                worker_id: worker_id.clone(),
                claim_callback_id: Some(claim_id),
                started_at: None,
                stage: Some("execute".to_owned()),
            })
            .await
            .unwrap();
        Self {
            simulator,
            client,
            run_id,
            artifact_id,
            worker_id,
            claim_id,
            artifact_value,
            artifact_digest,
            manifest,
            title: publication_request["value"]["title"]
                .as_str()
                .unwrap()
                .to_owned(),
            body: publication_request["value"]["body"]
                .as_str()
                .unwrap()
                .to_owned(),
        }
    }

    async fn upload_manifest(
        &self,
    ) -> Result<fossil_soyuz::PublicationManifestReceipt, fossil_soyuz::SoyuzClientError> {
        self.client
            .upload_publication_manifest(
                self.run_id,
                &self.worker_id,
                self.claim_id,
                self.artifact_id,
                self.manifest.clone(),
            )
            .await
    }

    fn valid_evidence(&self) -> Value {
        serde_json::json!({
            "publicationEvidence": {
                "evidenceVersion": "1",
                "outcome": "passed",
                "artifactId": self.artifact_id,
                "artifactDigest": self.artifact_digest,
                "runId": self.run_id,
                "repository": self.artifact_value["repository"],
                "baseRef": self.artifact_value["baseRef"],
                "baseSha": self.artifact_value["baseSha"]
            }
        })
    }

    async fn send_evidence(&self, payload: Value) -> Result<(), fossil_soyuz::SoyuzClientError> {
        self.client
            .event(OperationalEvent {
                run_id: self.run_id,
                event_id: EventId::parse("a3be4bf3-d14a-4e51-8cb5-c0b33d7e2afd").unwrap(),
                worker_id: self.worker_id.clone(),
                claim_callback_id: Some(self.claim_id),
                event_type: OperationalEventType::ValidationCompleted,
                stage: Some("validation".to_owned()),
                step: Some("publication_manifest".to_owned()),
                timestamp: None,
                payload: Some(payload),
            })
            .await
            .map(|_| ())
    }

    fn intent(&self) -> PublicationIntentRequest {
        PublicationIntentRequest {
            artifact_id: self.artifact_id,
            artifact_digest: self.artifact_digest.clone(),
            mode: PublicationMode::Pr,
            title: Some(self.title.clone()),
            body: Some(self.body.clone()),
        }
    }
}

fn fixture_workspace_change(
    path: &str,
    status: char,
    old_mode: &str,
    new_mode: &str,
) -> WorkspaceChange {
    WorkspaceChange {
        path: path.to_owned(),
        status,
        old_mode: old_mode.to_owned(),
        new_mode: new_mode.to_owned(),
        old_blob_sha: "1".repeat(40),
        new_blob_sha: "2".repeat(40),
        old_size: BASE_CONTENT.len() as u64,
        new_size: FIXTURE_CONTENT.len() as u64,
    }
}

fn verify_exact_fixture_changes(
    changes: &[WorkspaceChange],
    resulting_readme: &[u8],
) -> Result<(), &'static str> {
    if changes.len() != 1
        || changes[0].path != "README.md"
        || changes[0].status != 'M'
        || changes[0].old_mode != "100644"
        || changes[0].new_mode != "100644"
        || resulting_readme != FIXTURE_CONTENT
    {
        return Err("trusted fixture diff did not match the approved exact change");
    }
    Ok(())
}

fn expected_testacoda_readme(base_readme: &[u8]) -> Result<Vec<u8>, &'static str> {
    let base = std::str::from_utf8(base_readme).map_err(|_| "Testacoda README is not UTF-8")?;
    if base.matches(TESTACODA_README_OLD_LINE).count() != 1 {
        return Err("pinned Testacoda README does not contain the exact target line once");
    }
    Ok(base
        .replacen(TESTACODA_README_OLD_LINE, TESTACODA_README_NEW_LINE, 1)
        .into_bytes())
}

fn verify_testacoda_changes(
    base_commit: &str,
    base_readme_blob: &str,
    base_readme: &[u8],
    changes: &[WorkspaceChange],
    resulting_readme: &[u8],
) -> Result<(), &'static str> {
    if base_commit != TESTACODA_BASE_COMMIT || base_readme_blob != TESTACODA_README_BASE_BLOB {
        return Err("Testacoda base commit or README blob does not match Soyuz #175");
    }
    if changes.len() != 1
        || changes[0].path != "README.md"
        || changes[0].status != 'M'
        || changes[0].old_mode != "100644"
        || changes[0].new_mode != "100644"
        || changes[0].old_blob_sha != TESTACODA_README_BASE_BLOB
        || changes[0].new_blob_sha != git_blob_sha(resulting_readme)?
        || resulting_readme != expected_testacoda_readme(base_readme)?
    {
        return Err(
            "trusted Testacoda inspection rejected the changed path, base blob, or README bytes",
        );
    }
    Ok(())
}

fn git_blob_sha(contents: &[u8]) -> Result<String, &'static str> {
    let mut child = Command::new("git")
        .args(["hash-object", "--stdin"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "trusted Git could not hash README bytes")?;
    child
        .stdin
        .take()
        .ok_or("trusted Git stdin is unavailable")?
        .write_all(contents)
        .map_err(|_| "trusted Git could not read README bytes")?;
    let output = child
        .wait_with_output()
        .map_err(|_| "trusted Git did not return a README blob hash")?;
    if !output.status.success() {
        return Err("trusted Git could not hash README bytes");
    }
    String::from_utf8(output.stdout)
        .map(|value| value.trim().to_owned())
        .map_err(|_| "trusted Git returned a non-UTF-8 blob hash")
}

fn trusted_testacoda_diff_sha256(
    base_readme: &[u8],
    resulting_readme: &[u8],
) -> Result<String, &'static str> {
    let directory =
        tempfile::tempdir().map_err(|_| "trusted diff workspace could not be created")?;
    std::fs::write(directory.path().join("README.md"), base_readme)
        .map_err(|_| "trusted diff base README could not be staged")?;
    git(
        directory.path(),
        &["init", "--quiet", "--initial-branch=main"],
    );
    git(
        directory.path(),
        &["config", "user.name", "Rusty Fossil Test"],
    );
    git(
        directory.path(),
        &["config", "user.email", "rusty-fossil-test@example.invalid"],
    );
    git(directory.path(), &["add", "README.md"]);
    git(
        directory.path(),
        &[
            "commit",
            "--quiet",
            "--no-gpg-sign",
            "-m",
            "pinned Testacoda base",
        ],
    );
    std::fs::write(directory.path().join("README.md"), resulting_readme)
        .map_err(|_| "trusted diff result README could not be staged")?;
    let output = Command::new("git")
        .args(["-C", directory.path().to_str().unwrap()])
        .args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "HEAD",
            "--",
            "README.md",
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|_| "trusted Git could not produce the pinned diff")?;
    if !output.status.success() {
        return Err("trusted Git could not produce the pinned diff");
    }
    let checksum = digest(&SHA256, &output.stdout);
    let checksum_hex = checksum
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(format!("sha256:{checksum_hex}"))
}

fn run_testacoda_validation(
    commands: Option<&[String]>,
    base_commit: &str,
    base_readme_blob: &str,
    base_readme: &[u8],
    changes: &[WorkspaceChange],
    resulting_readme: &[u8],
) -> Result<Vec<String>, &'static str> {
    let commands = commands
        .filter(|commands| commands.len() == 1)
        .ok_or("exactly one approved Testacoda validation is required")?;
    if commands[0] != TESTACODA_VALIDATION {
        return Err("Testacoda validation command is not allowlisted");
    }
    verify_testacoda_changes(
        base_commit,
        base_readme_blob,
        base_readme,
        changes,
        resulting_readme,
    )?;
    Ok(vec![format!("{TESTACODA_VALIDATION}:passed")])
}

#[test]
fn testacoda_validation_accepts_only_the_pinned_single_line_readme_edit() {
    let base = format!("# Testacoda\n\n{TESTACODA_README_OLD_LINE}\n").into_bytes();
    let expected = format!("# Testacoda\n\n{TESTACODA_README_NEW_LINE}\n").into_bytes();
    let change = WorkspaceChange {
        path: "README.md".to_owned(),
        status: 'M',
        old_mode: "100644".to_owned(),
        new_mode: "100644".to_owned(),
        old_blob_sha: TESTACODA_README_BASE_BLOB.to_owned(),
        new_blob_sha: git_blob_sha(&expected).unwrap(),
        old_size: base.len() as u64,
        new_size: expected.len() as u64,
    };

    assert_eq!(expected_testacoda_readme(&base).unwrap(), expected);
    assert_eq!(
        trusted_testacoda_diff_sha256(&base, &expected).unwrap(),
        "sha256:76e282bd2c08d0284f7287b09298713a615e42825e9acdf4cc2271a27219554a"
    );
    assert!(
        verify_testacoda_changes(
            TESTACODA_BASE_COMMIT,
            TESTACODA_README_BASE_BLOB,
            &base,
            std::slice::from_ref(&change),
            &expected,
        )
        .is_ok()
    );
    assert!(
        verify_testacoda_changes(
            "0000000000000000000000000000000000000000",
            TESTACODA_README_BASE_BLOB,
            &base,
            std::slice::from_ref(&change),
            &expected,
        )
        .is_err()
    );
    assert!(
        verify_testacoda_changes(
            TESTACODA_BASE_COMMIT,
            TESTACODA_README_BASE_BLOB,
            &base,
            &[
                change.clone(),
                WorkspaceChange {
                    path: "extra.txt".to_owned(),
                    ..change.clone()
                }
            ],
            &expected,
        )
        .is_err()
    );
    assert!(
        verify_testacoda_changes(
            TESTACODA_BASE_COMMIT,
            TESTACODA_README_BASE_BLOB,
            &base,
            std::slice::from_ref(&change),
            b"changed other bytes\n",
        )
        .is_err()
    );
    assert!(expected_testacoda_readme(b"no target line\n").is_err());
}

fn run_approved_fixture_validations(
    commands: Option<&[String]>,
    resulting_readme: &[u8],
) -> Result<Vec<String>, &'static str> {
    let commands = commands
        .filter(|commands| !commands.is_empty())
        .ok_or("no approved fixture validations were supplied")?;
    let mut results = Vec::with_capacity(commands.len());
    for command in commands {
        if command != "fixture:readme-exact-v1" || resulting_readme != FIXTURE_CONTENT {
            return Err("an approved fixture validation failed");
        }
        results.push(format!("{command}:passed"));
    }
    Ok(results)
}

fn queue_message(run_id: RunId) -> CloudflareQueueMessage {
    queue_message_with_repository(run_id, TEST_PI_FIXTURE_REPOSITORY_URL)
}

fn queue_message_with_repository(run_id: RunId, repository: &str) -> CloudflareQueueMessage {
    queue_message_with_publish_mode_for_repository(run_id, repository, PublishMode::Pr)
}

fn queue_message_with_publish_mode_for_repository(
    run_id: RunId,
    repository: &str,
    publish_mode: PublishMode,
) -> CloudflareQueueMessage {
    let mut message =
        queue_message_with_scenario(run_id, publish_mode, PilotScenario::RustyFossilFixture);
    let mut envelope = message.decode_envelope().unwrap();
    envelope.request.repo_url = Url::parse(repository).unwrap();
    message.body =
        base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&envelope).unwrap());
    message
}

#[test]
fn scenario_queue_messages_use_the_workload_size_bound() {
    let run_id = RunId::parse(&uuid::Uuid::now_v7().to_string()).unwrap();

    let fixture =
        queue_message_with_scenario(run_id, PublishMode::None, PilotScenario::RustyFossilFixture)
            .decode_envelope()
            .unwrap();
    assert_eq!(fixture.request.max_diff_bytes, Some(4_096));

    let testacoda =
        queue_message_with_scenario(run_id, PublishMode::None, PilotScenario::Testacoda)
            .decode_envelope()
            .unwrap();
    assert_eq!(testacoda.request.max_diff_bytes, Some(8_192));
}

fn queue_message_with_scenario(
    run_id: RunId,
    publish_mode: PublishMode,
    scenario: PilotScenario,
) -> CloudflareQueueMessage {
    let mut message = serde_json::from_slice::<CloudflarePullResponse>(include_bytes!(
        "../../fossil-core/tests/fixtures/cloudflare-pull-v1.json"
    ))
    .unwrap()
    .result
    .unwrap()
    .messages
    .into_iter()
    .next()
    .unwrap();
    let mut envelope = message.decode_envelope().unwrap();
    envelope.run_id = run_id;
    envelope.request.repo_url = Url::parse(scenario.repository_url()).unwrap();
    envelope.request.git_ref = scenario.git_ref().to_owned();
    envelope.request.task_mode = fossil_core::queue::TaskMode::Patch;
    envelope.request.publish_mode = publish_mode;
    envelope.request.task_prompt = Some(scenario.task_prompt().to_owned());
    envelope.request.changed_files_allowlist = Some(vec!["README.md".to_owned()]);
    envelope.request.max_diff_bytes = Some(scenario.max_diff_bytes());
    if matches!(scenario, PilotScenario::Testacoda)
        && envelope.request.publish_mode == PublishMode::Pr
    {
        envelope.request.allowlist = None;
        envelope.request.validation = None;
        envelope.request.auto_lint_cleanup = None;
    }
    envelope.request.validation_commands = if matches!(scenario, PilotScenario::Testacoda)
        && envelope.request.publish_mode == PublishMode::Pr
    {
        None
    } else {
        Some(vec![scenario.validation().to_owned()])
    };
    message.body =
        base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&envelope).unwrap());
    message
}

fn create_pinned_source_repository(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../worker/pi/test/fixture/README.md"),
        path.join("README.md"),
    )
    .unwrap();
    git(path, &["init", "--quiet", "--initial-branch=main"]);
    git(path, &["add", "README.md"]);
    let status = Command::new("git")
        .args([
            "-C",
            path.to_str().unwrap(),
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "Pi pilot fixture",
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Rusty Fossil Test")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Rusty Fossil Test")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .env("GIT_AUTHOR_DATE", "2001-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2001-01-01T00:00:00Z")
        .status()
        .expect("trusted preparation Git is installed");
    assert!(
        status.success(),
        "trusted Git creates deterministic fixture commit"
    );
    let actual = git_output(path, &["rev-parse", "HEAD"]);
    assert_eq!(
        actual, FIXTURE_COMMIT,
        "fixture tree and fixed metadata are pinned"
    );
}

fn create_testacoda_source_repository(path: &Path) {
    let source = required_path("FOSSIL_TESTACODA_SOURCE_REPOSITORY");
    let status = Command::new("git")
        .args([
            "clone",
            "--quiet",
            "--no-checkout",
            source.to_str().unwrap(),
            path.to_str().unwrap(),
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .status()
        .expect("trusted preparation Git is installed");
    assert!(
        status.success(),
        "trusted Git clones the staged Testacoda source"
    );
    git(
        path,
        &["checkout", "--quiet", "--detach", TESTACODA_BASE_COMMIT],
    );
    assert_eq!(
        git_output(path, &["rev-parse", "HEAD"]),
        TESTACODA_BASE_COMMIT,
        "Testacoda checkout is pinned to the approved base commit"
    );
    assert_eq!(
        git_output(path, &["hash-object", "README.md"]),
        TESTACODA_README_BASE_BLOB,
        "Testacoda README base blob matches Soyuz #175"
    );
    assert!(
        git_output(path, &["status", "--porcelain", "--untracked-files=all"]).is_empty(),
        "staged Testacoda source checkout is clean"
    );
}

fn git(path: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-C", path.to_str().unwrap()])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .status()
        .expect("trusted preparation Git is installed");
    assert!(status.success(), "git {args:?} succeeds");
}

fn git_output(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-C", path.to_str().unwrap()])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("trusted preparation Git is installed");
    assert!(output.status.success(), "git {args:?} succeeds");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

async fn docker(socket: &Path) -> Docker {
    Docker::connect_with_socket(&socket.to_string_lossy(), 30, API_DEFAULT_VERSION)
        .expect("Docker socket connects")
        .negotiate_version()
        .await
        .expect("Docker API version negotiates")
}

async fn assert_container_absent(docker: &Docker, name: &str) {
    match docker
        .inspect_container(name, None::<InspectContainerOptions>)
        .await
    {
        Err(BollardError::DockerResponseServerError {
            status_code: 404, ..
        }) => {}
        Err(error) => panic!("unexpected container inspection error: {error}"),
        Ok(_) => panic!("per-run worker container {name} was not removed"),
    }
}

fn run_token_path(harness: &Harness, launch: &fossil_storage::ContainerLaunchRecord) -> PathBuf {
    let identity = WorkspaceIdentity::parse(launch.workspace_identity.as_deref().unwrap()).unwrap();
    harness
        .workspace_root
        .join(format!("{}.gateway-token", identity.as_str()))
}

fn assert_broker_only_network(worker_container_id: &str) {
    let worker_network = required("FOSSIL_PI_PILOT_NETWORK");
    let gateway_network = required("FOSSIL_PI_PILOT_GATEWAY_NETWORK");
    let broker_id = required("FOSSIL_PI_PILOT_BROKER_CONTAINER_ID");
    let provider_id = required("FOSSIL_PI_PILOT_MOCK_PROVIDER_CONTAINER_ID");
    assert!(docker_network_is_internal(&worker_network));
    assert!(docker_network_is_internal(&gateway_network));
    assert_eq!(
        docker_container_networks(worker_container_id),
        HashSet::from([worker_network.clone()]),
        "the Pi worker is attached only to its internal broker network"
    );
    assert_eq!(
        docker_container_networks(&broker_id),
        HashSet::from([worker_network, gateway_network.clone()]),
        "only the broker bridges the two internal fixture networks"
    );
    assert_eq!(
        docker_container_networks(&provider_id),
        HashSet::from([gateway_network]),
        "the mock provider is reachable only from the broker network"
    );
}

fn docker_container_networks(container_id: &str) -> HashSet<String> {
    let output = Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{json .NetworkSettings.Networks}}",
            container_id,
        ])
        .output()
        .expect("Docker CLI inspects fixture network attachments");
    assert!(
        output.status.success(),
        "Docker CLI inspected a fixture container"
    );
    let networks: Value = serde_json::from_slice(&output.stdout).unwrap();
    networks.as_object().unwrap().keys().cloned().collect()
}

fn docker_network_is_internal(network: &str) -> bool {
    let output = Command::new("docker")
        .args(["network", "inspect", "--format", "{{.Internal}}", network])
        .output()
        .expect("Docker CLI inspects fixture network policy");
    assert!(
        output.status.success(),
        "Docker CLI inspected a fixture network"
    );
    String::from_utf8(output.stdout).unwrap().trim() == "true"
}

fn stop_fixture_broker() {
    let broker_id = required("FOSSIL_PI_PILOT_BROKER_CONTAINER_ID");
    let output = Command::new("docker")
        .args(["stop", &broker_id])
        .output()
        .expect("Docker CLI stops the fixture broker for the outage case");
    assert!(
        output.status.success(),
        "the fixture broker stopped for the outage case"
    );
}

fn run_node_probe(token_path: &Path, script: &str) -> Value {
    let network = required("FOSSIL_PI_PILOT_NETWORK");
    let ca = required_path("FOSSIL_PI_PILOT_GATEWAY_CA");
    let image = required("FOSSIL_PI_PILOT_NODE_IMAGE");
    let instance = required("FOSSIL_PI_PILOT_INSTANCE_ID");
    let label = format!("io.rusty-fossil.test-pilot-instance={instance}");
    let ca_mount = format!("{}:/run/pilot/ca.pem:ro", ca.display());
    let token_mount = format!("{}:/run/pilot/token:ro", token_path.display());
    let output = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--read-only",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges:true",
            "--user",
            "65532:65532",
            "--network",
            &network,
            "--label",
            &label,
            "--volume",
            &ca_mount,
            "--volume",
            &token_mount,
            "--env",
            "NODE_EXTRA_CA_CERTS=/run/pilot/ca.pem",
            "--entrypoint",
            "node",
            &image,
            "-e",
            script,
        ])
        .output()
        .expect("Docker CLI runs a disposable fixture network probe");
    let probe_error = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "the disposable fixture network probe succeeded (exit {}): {}",
        output.status.code().unwrap_or(-1),
        probe_error.trim()
    );
    let report: Value = serde_json::from_slice(&output.stdout)
        .expect("the fixture network probe returned a redacted JSON result");
    report
}

fn required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name} using the Docker pilot script"))
}

fn required_secret_file(name: &str) -> SecretString {
    let path = required_path(name);
    let value = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("read secret file configured by {name}"));
    let value = value.trim();
    assert!(
        !value.is_empty(),
        "secret file configured by {name} is empty"
    );
    SecretString::from(value.to_owned())
}

fn required_path(name: &str) -> PathBuf {
    PathBuf::from(required(name))
}
