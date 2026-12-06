#![cfg(feature = "test-support")]

#[allow(dead_code)]
mod support;

use base64::Engine;
use bollard::errors::Error as BollardError;
use bollard::query_parameters::InspectContainerOptions;
use bollard::{API_DEFAULT_VERSION, Docker};
use fossil_core::contract::SoyuzRunStatus;
use fossil_core::ids::{RunId, WorkerId};
use fossil_core::queue::{CloudflarePullResponse, CloudflareQueueMessage};
use fossil_queue::QueueDisposition;
use fossil_soyuz::{SoyuzClient, SoyuzClientConfig};
use fossil_storage::{ContainerLaunchState, SqliteStore};
use fossil_supervisor::{
    DockerRuntimeConfig, DockerSupervisor, PiFixtureRuntime, SupervisorIpcClient,
    SupervisorIpcServer, SupervisorLimits, SyntheticScenario,
};
use fossil_workspace::{RepositoryPolicy, TEST_PI_FIXTURE_REPOSITORY_URL, WorkspaceIdentity};
use rusty_fossil::coordinator::AuthorizationCoordinator;
use secrecy::SecretString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use url::Url;

const WORKER_ID: &str = "pi-pilot-test-worker";
const SOYUZ_TOKEN: &str = "fixture-soyuz-token-only";
const IPC_TOKEN: &str = "fixture-supervisor-ipc-token-0123456789";
const FIXTURE_COMMIT: &str = "13af0760607eb9a898ea4951515df3c10b93d138";
const TASK_PROMPT: &str = "Read README.md and use the write tool once to replace its entire contents with exactly: # Pi fixture\n\nChanged by the real Pi tool call.\n . Do not change any other file.";
const FIXTURE_CONTENT: &[u8] = b"# Pi fixture\n\nChanged by the real Pi tool call.\n";
const BASE_CONTENT: &[u8] = b"# Pi fixture\n\nOriginal text.\n";

struct IpcService {
    shutdown: watch::Sender<bool>,
    task: JoinHandle<Result<(), fossil_supervisor::SupervisorIpcError>>,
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
    simulator: support::soyuz_simulator::SoyuzSimulator,
    store: SqliteStore,
    coordinator: Arc<AuthorizationCoordinator>,
    soyuz_client: SoyuzClient,
    config: DockerRuntimeConfig,
    worker_id: WorkerId,
    run_id: RunId,
    message: CloudflareQueueMessage,
    socket_path: PathBuf,
    workspace_root: PathBuf,
    source_repository: PathBuf,
    docker_socket: PathBuf,
    ipc: Option<IpcService>,
}

impl Harness {
    async fn new() -> Self {
        let run_id = RunId::parse(&uuid::Uuid::now_v7().to_string()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let source_repository = directory.path().join("trusted-fixture-source");
        create_pinned_source_repository(&source_repository);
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
        simulator.seed_queued_run(run_id, "pi-fixture-run").await;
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
        let fixture = PiFixtureRuntime {
            workspace_root: workspace_root.clone(),
            fixture_repository: source_repository.clone(),
            fixture_commit: FIXTURE_COMMIT.to_owned(),
            worker_network: required("FOSSIL_PI_PILOT_NETWORK"),
            gateway_ca_certificate: required_path("FOSSIL_PI_PILOT_GATEWAY_CA"),
            gateway_signing_key: required_secret_file("FOSSIL_PI_PILOT_SIGNING_KEY_FILE"),
            gateway_auth_token: required_secret_file("FOSSIL_PI_PILOT_AUTH_TOKEN_FILE"),
            model: "gateway/disposable-test-model".to_owned(),
            task_prompt: TASK_PROMPT.to_owned(),
            expected_file: "README.md".to_owned(),
            expected_contents: FIXTURE_CONTENT.to_vec(),
            preserve_workspace_after_terminal: true,
            test_instance_id: required("FOSSIL_PI_PILOT_INSTANCE_ID"),
        };
        let image_id = required("FOSSIL_PI_PILOT_WORKER_IMAGE_ID");
        let config = DockerRuntimeConfig::with_pi_fixture_for_test(
            image_id,
            &docker_socket,
            SupervisorLimits::default(),
            fixture,
        )
        .unwrap();
        let socket_path = directory.path().join("runtime/supervisor.sock");
        let message = queue_message(run_id);
        let client = SupervisorIpcClient::new(&socket_path, IPC_TOKEN).unwrap();
        let coordinator = Arc::new(
            AuthorizationCoordinator::new(
                Arc::new(soyuz_client.clone()),
                store.clone(),
                worker_id.clone(),
            )
            .with_pi_fixture_pilot_for_test(TASK_PROMPT)
            .with_supervisor_client(client),
        );
        let mut harness = Self {
            _directory: directory,
            simulator,
            store,
            coordinator,
            soyuz_client,
            config,
            worker_id,
            run_id,
            message,
            socket_path,
            workspace_root,
            source_repository,
            docker_socket,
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
            supervisor,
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
                    panic!("supervisor failed closed for manual review: {launch:?}");
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("supervisor did not reach {state:?}"))
    }

    async fn cleanup_workspace(&self, launch: &fossil_storage::ContainerLaunchRecord) {
        let identity =
            WorkspaceIdentity::parse(launch.workspace_identity.as_deref().unwrap()).unwrap();
        let policy =
            RepositoryPolicy::new(&self.workspace_root, [TEST_PI_FIXTURE_REPOSITORY_URL]).unwrap();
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
    .with_pi_fixture_pilot_for_test(TASK_PROMPT);
    let message = queue_message_with_repository(run_id, "https://github.com/other/repository");

    assert_eq!(
        coordinator.process(message).await,
        QueueDisposition::Acknowledge
    );
    let canonical = simulator.snapshot(run_id).await.unwrap();
    assert_eq!(canonical.status, SoyuzRunStatus::Queued);
    assert_eq!(canonical.callback_count("claim"), 0);
    assert_eq!(canonical.callback_count("started"), 0);
    assert!(store.get_run(run_id).is_err());
    assert!(store.container_launch(run_id).unwrap().is_none());
}

#[tokio::test]
#[ignore = "requires Docker, pinned Pi image build, and the local test broker Compose stack"]
async fn real_pi_run_is_authorised_diffed_and_replayed_once() {
    let mut harness = Harness::new().await;
    harness
        .simulator
        .fail_after_commit_once(harness.run_id, "completed")
        .await;
    assert_eq!(harness.deliver().await, QueueDisposition::Acknowledge);
    let launch = harness
        .wait_for_state(ContainerLaunchState::CleanupCompleted)
        .await;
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
    let changes = policy.inspect_changes(&workspace).await.unwrap();
    assert_eq!(changes.len(), 1, "no extra files changed");
    assert_eq!(changes[0].path, "README.md");
    assert_eq!(changes[0].status, 'M');
    assert_eq!(
        std::fs::read(workspace.path().join("README.md")).unwrap(),
        FIXTURE_CONTENT
    );
    assert_eq!(
        std::fs::read(&harness.source_repository.join("README.md")).unwrap(),
        BASE_CONTENT,
        "trusted source fixture remained unchanged"
    );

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
    assert_eq!(harness.store.pending_callbacks().unwrap().len(), 0);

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
    let docker = docker(&harness.docker_socket).await;
    assert_container_absent(&docker, &launch.container_name).await;
    harness.cleanup_workspace(&launch).await;
    harness.stop_ipc().await;
}

fn queue_message(run_id: RunId) -> CloudflareQueueMessage {
    queue_message_with_repository(run_id, TEST_PI_FIXTURE_REPOSITORY_URL)
}

fn queue_message_with_repository(run_id: RunId, repository: &str) -> CloudflareQueueMessage {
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
    envelope.request.repo_url = Url::parse(repository).unwrap();
    envelope.request.git_ref = "main".to_owned();
    envelope.request.task_mode = fossil_core::queue::TaskMode::Patch;
    envelope.request.publish_mode = fossil_core::queue::PublishMode::None;
    envelope.request.task_prompt = Some(TASK_PROMPT.to_owned());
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
    let docker = Docker::connect_with_socket(&socket.to_string_lossy(), 30, API_DEFAULT_VERSION)
        .expect("Docker socket connects")
        .negotiate_version()
        .await
        .expect("Docker API version negotiates");
    docker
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
