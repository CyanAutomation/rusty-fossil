#![cfg(unix)]

#[allow(dead_code)]
mod support;

#[cfg(feature = "offline-queue-fixture")]
use axum::extract::State;
#[cfg(feature = "offline-queue-fixture")]
use axum::http::{HeaderMap, StatusCode};
#[cfg(feature = "offline-queue-fixture")]
use axum::routing::post;
#[cfg(feature = "offline-queue-fixture")]
use axum::{Json, Router};
use base64::Engine as _;
use fossil_core::contract::SoyuzRunStatus;
#[cfg(feature = "offline-queue-fixture")]
use fossil_core::ids::{QueueLeaseId, QueueMessageId};
use fossil_core::ids::{RunId, WorkerId};
use fossil_core::lifecycle::LocalLifecycleState;
#[cfg(feature = "offline-queue-fixture")]
use fossil_core::queue::{CloudflareAckRequest, CloudflarePullRequest, CloudflarePullResult};
use fossil_core::queue::{CloudflarePullResponse, CloudflareQueueMessage, PublishMode, TaskMode};
use fossil_queue::QueueDisposition;
use fossil_soyuz::{SoyuzClient, SoyuzClientConfig};
use fossil_storage::{ContainerLaunchRecord, ContainerLaunchState, SqliteStore, WorkloadKind};
use fossil_supervisor::SupervisorIpcClient;
use fossil_workspace::{
    RepositoryPolicy, TESTACODA_README_NEW_LINE, TESTACODA_REPOSITORY_URL, TESTACODA_TASK_PROMPT,
    WorkspaceIdentity,
};
use rusty_fossil::coordinator::AuthorizationCoordinator;
use secrecy::SecretString;
#[cfg(feature = "offline-queue-fixture")]
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
#[cfg(feature = "offline-queue-fixture")]
use std::sync::Mutex as StdMutex;
use std::time::Duration;
use support::soyuz_simulator::{SoyuzSimulator, SoyuzSimulatorSnapshot};
use tempfile::TempDir;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
#[cfg(feature = "offline-queue-fixture")]
use tokio::net::TcpListener;
use tokio::process::{Child, Command as TokioCommand};
#[cfg(feature = "offline-queue-fixture")]
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use url::Url;
use uuid::Uuid;

const WORKER_ID: &str = "testacoda-normal-runtime-worker";
const IPC_TOKEN: &str = "normal-runtime-supervisor-ipc-test-token-32bytes";
const PILOT_MODEL: &str = "gateway/disposable-test-model";

struct Harness {
    _directory: TempDir,
    _socket_directory: TempDir,
    simulator: SoyuzSimulator,
    store: SqliteStore,
    coordinator: Arc<AuthorizationCoordinator>,
    message: CloudflareQueueMessage,
    run_id: RunId,
    worker_id: WorkerId,
    socket_path: PathBuf,
    docker_socket: String,
}

impl Harness {
    async fn new(message: CloudflareQueueMessage, pilot_enabled: bool) -> Self {
        let run_id = message.decode_envelope().unwrap().run_id;
        let directory = private_tempdir();
        let state_path = directory.path().join("fossil.sqlite3");
        // Keep Unix socket paths short enough for macOS AF_UNIX limits even
        // when the test runner's private TMPDIR is nested under the checkout.
        let socket_directory = tempfile::Builder::new()
            .prefix("rf-")
            .tempdir_in("/tmp")
            .unwrap();
        set_private_dir(socket_directory.path());
        let socket_path = socket_directory.path().join("s.sock");
        let token_path = directory.path().join("soyuz-token");
        write_private_file(&token_path, "normal-runtime-fake-soyuz-token");

        let store = SqliteStore::open(&state_path).unwrap();
        let simulator = SoyuzSimulator::start("normal-runtime-fake-soyuz-token")
            .await
            .unwrap();
        simulator
            .seed_queued_run(run_id, "normal-runtime-testacoda-pilot")
            .await;
        let soyuz = Arc::new(
            SoyuzClient::new(
                SoyuzClientConfig::new(
                    Url::parse(&simulator.uri()).unwrap(),
                    SecretString::from(simulator.token().to_owned()),
                    Duration::from_secs(2),
                )
                .unwrap(),
            )
            .unwrap(),
        );
        let worker_id = WorkerId::parse(WORKER_ID).unwrap();
        let mut coordinator =
            AuthorizationCoordinator::new(soyuz, store.clone(), worker_id.clone())
                .with_supervisor_client(SupervisorIpcClient::new(&socket_path, IPC_TOKEN).unwrap());
        if pilot_enabled {
            coordinator = coordinator.with_testacoda_pilot();
        }
        let docker_socket = std::env::var("DOCKER_SOCKET_PATH")
            .unwrap_or_else(|_| "/var/run/docker.sock".to_owned());

        Self {
            _directory: directory,
            _socket_directory: socket_directory,
            simulator,
            store,
            coordinator: Arc::new(coordinator),
            message,
            run_id,
            worker_id,
            socket_path,
            docker_socket,
        }
    }

    async fn start_supervisor(&self, mode: &str, image: Option<&str>) -> Child {
        let directory = self._directory.path();
        let workspaces = directory.join("workspaces");
        fs::create_dir(&workspaces).unwrap();
        set_private_dir(&workspaces);
        let soyuz_token = directory.join("supervisor-soyuz-token");
        let ipc_token = directory.join("supervisor-ipc-token");
        write_private_file(&soyuz_token, self.simulator.token());
        write_private_file(&ipc_token, IPC_TOKEN);
        let binary = std::env::var_os("FOSSIL_SUPERVISORD_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .join("target/debug/fossil-supervisord")
            });
        let stderr_path = directory.join("fossil-supervisord.stderr.log");
        let stderr_file = fs::File::create(&stderr_path).unwrap();
        let stdout_path = directory.join("fossil-supervisord.stdout.log");
        let stdout_file = fs::File::create(&stdout_path).unwrap();
        let mut command = TokioCommand::new(binary);
        command
            .env("FOSSIL_SUPERVISOR_SOCKET", &self.socket_path)
            .env(
                "FOSSIL_SUPERVISOR_STATE_DB",
                directory.join("fossil.sqlite3"),
            )
            .env("FOSSIL_SUPERVISOR_EXECUTION_MODE", mode)
            .env("FOSSIL_SUPERVISOR_IPC_TOKEN_FILE", &ipc_token)
            .env("FOSSIL_SUPERVISOR_DOCKER_SOCKET", &self.docker_socket)
            .env("FOSSIL_SUPERVISOR_MONITOR_CADENCE_MILLIS", "100")
            .env("RUST_LOG", "error")
            .env("SOYUZ_API_ORIGIN", self.simulator.uri())
            .env("SOYUZ_WORKER_ID", self.worker_id.as_str())
            .env("SOYUZ_WORKER_API_TOKEN_FILE", &soyuz_token)
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file))
            .kill_on_drop(true);
        if let Some(image) = image {
            command.env("FOSSIL_SUPERVISOR_IMAGE", image);
        }
        if mode == "testacoda_pilot" {
            command
                .env("FOSSIL_SUPERVISOR_PI_WORKSPACE_ROOT", &workspaces)
                .env(
                    "FOSSIL_SUPERVISOR_PI_WORKER_NETWORK",
                    required_env("FOSSIL_SUPERVISOR_PI_WORKER_NETWORK"),
                )
                .env(
                    "FOSSIL_SUPERVISOR_GATEWAY_CA_FILE",
                    required_env("FOSSIL_SUPERVISOR_GATEWAY_CA_FILE"),
                )
                .env(
                    "FOSSIL_SUPERVISOR_GATEWAY_SIGNING_KEY_FILE",
                    required_env("FOSSIL_SUPERVISOR_GATEWAY_SIGNING_KEY_FILE"),
                )
                .env("FOSSIL_SUPERVISOR_PI_MODEL", PILOT_MODEL)
                .env("FOSSIL_SUPERVISOR_MAX_RUNTIME_SECONDS", "900");
        }
        let mut child = command
            .spawn()
            .expect("start normal fossil-supervisord binary");
        self.wait_for_socket(&mut child).await;
        child
    }

    async fn wait_for_socket(&self, child: &mut Child) {
        timeout(Duration::from_secs(30), async {
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    let stderr = fs::read_to_string(
                        self._directory.path().join("fossil-supervisord.stderr.log"),
                    )
                    .unwrap_or_else(|error| format!("could not read supervisor stderr: {error}"));
                    let stdout = fs::read_to_string(
                        self._directory.path().join("fossil-supervisord.stdout.log"),
                    )
                    .unwrap_or_else(|error| format!("could not read supervisor stdout: {error}"));
                    panic!(
                        "fossil-supervisord exited before binding IPC: {status}\nstdout:\n{stdout}\nstderr:\n{stderr}"
                    );
                }
                use std::os::unix::fs::FileTypeExt;
                if fs::symlink_metadata(&self.socket_path)
                    .is_ok_and(|metadata| metadata.file_type().is_socket())
                {
                    return;
                }
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("normal fossil-supervisord did not bind its socket");
    }

    async fn wait_for_launch_state(&self, expected: ContainerLaunchState) -> ContainerLaunchRecord {
        timeout(Duration::from_secs(900), async {
            loop {
                if let Some(launch) = self.store.container_launch(self.run_id).unwrap() {
                    if launch.state == expected {
                        return launch;
                    }
                    assert_ne!(
                        launch.state,
                        ContainerLaunchState::ManualReviewRequired,
                        "normal supervisor fenced the run for manual review"
                    );
                }
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("normal supervisor did not reach the expected launch state")
    }

    async fn stop_supervisor(&self, child: &mut Child) {
        let pid = child.id().expect("supervisor process has a pid");
        assert!(
            Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status()
                .unwrap()
                .success()
        );
        let status = timeout(Duration::from_secs(70), child.wait())
            .await
            .expect("normal supervisor shutdown timed out")
            .unwrap();
        assert!(status.success(), "normal supervisor did not stop cleanly");
    }

    #[cfg(feature = "offline-queue-fixture")]
    async fn start_controller(&self, queue_origin: &str, queue_token_path: &Path) -> Child {
        let directory = self._directory.path();
        let binary = std::env::var_os("FOSSIL_CONTROLLER_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .join("target/debug/rusty-fossil")
            });
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("rusty-fossil-controller.log"))
            .unwrap();
        let mut command = TokioCommand::new(binary);
        command
            .env_clear()
            .env("RUSTY_FOSSIL_ENV", "development")
            .env("RUSTY_FOSSIL_BIND", "127.0.0.1:0")
            .env("RUSTY_FOSSIL_STATE_DIR", directory)
            .env("RUSTY_FOSSIL_LOG_LEVEL", "info")
            .env("RUSTY_FOSSIL_QUEUE_INTAKE", "controlled")
            .env("RUSTY_FOSSIL_CONTROLLED_QUEUE_ID", "offline-queue")
            .env("RUSTY_FOSSIL_TESTACODA_PILOT", "true")
            .env("RUSTY_FOSSIL_POLL_INTERVAL_SECONDS", "1")
            .env("RUSTY_FOSSIL_REQUEST_TIMEOUT_SECONDS", "5")
            .env("RUSTY_FOSSIL_SUPERVISOR_SOCKET", &self.socket_path)
            .env(
                "RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE",
                directory.join("supervisor-ipc-token"),
            )
            .env("RUSTY_FOSSIL_OFFLINE_QUEUE_FIXTURE_ORIGIN", queue_origin)
            .env("CLOUDFLARE_ACCOUNT_ID", "offline-account")
            .env("CLOUDFLARE_QUEUE_TOKEN_FILE", queue_token_path)
            .env("CLOUDFLARE_QUEUE_VISIBILITY_TIMEOUT_MS", "10000")
            .env("SOYUZ_API_ORIGIN", self.simulator.uri())
            .env("SOYUZ_WORKER_ID", self.worker_id.as_str())
            .env("SOYUZ_WORKER_API_TOKEN_FILE", directory.join("soyuz-token"))
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .kill_on_drop(true);
        command
            .spawn()
            .expect("start feature-enabled controller process")
    }
}

#[cfg(feature = "offline-queue-fixture")]
#[derive(Default)]
struct QueueFixtureState {
    token: String,
    messages: VecDeque<CloudflareQueueMessage>,
    pulls: usize,
    pulled_message_ids: Vec<String>,
    acknowledged_lease_ids: Vec<String>,
    invalid_requests: usize,
}

#[cfg(feature = "offline-queue-fixture")]
#[derive(Debug, Clone)]
struct QueueFixtureSnapshot {
    pulls: usize,
    pending_messages: usize,
    pulled_message_ids: Vec<String>,
    acknowledged_lease_ids: Vec<String>,
    invalid_requests: usize,
}

#[cfg(feature = "offline-queue-fixture")]
struct OfflineQueueFixture {
    origin: String,
    state: Arc<StdMutex<QueueFixtureState>>,
    server: JoinHandle<()>,
}

#[cfg(feature = "offline-queue-fixture")]
impl OfflineQueueFixture {
    async fn start(token: impl Into<String>, message: CloudflareQueueMessage) -> Self {
        let state = Arc::new(StdMutex::new(QueueFixtureState {
            token: token.into(),
            messages: VecDeque::from([message]),
            ..QueueFixtureState::default()
        }));
        let app = Router::new()
            .route(
                "/client/v4/accounts/offline-account/queues/offline-queue/messages/pull",
                post(offline_queue_pull),
            )
            .route(
                "/client/v4/accounts/offline-account/queues/offline-queue/messages/ack",
                post(offline_queue_ack),
            )
            .with_state(Arc::clone(&state));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            origin: format!("http://{address}/client/v4"),
            state,
            server,
        }
    }

    fn origin(&self) -> &str {
        &self.origin
    }

    fn enqueue(&self, message: CloudflareQueueMessage) {
        self.state.lock().unwrap().messages.push_back(message);
    }

    fn snapshot(&self) -> QueueFixtureSnapshot {
        let state = self.state.lock().unwrap();
        QueueFixtureSnapshot {
            pulls: state.pulls,
            pending_messages: state.messages.len(),
            pulled_message_ids: state.pulled_message_ids.clone(),
            acknowledged_lease_ids: state.acknowledged_lease_ids.clone(),
            invalid_requests: state.invalid_requests,
        }
    }
}

#[cfg(feature = "offline-queue-fixture")]
impl Drop for OfflineQueueFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[cfg(feature = "offline-queue-fixture")]
async fn offline_queue_pull(
    State(state): State<Arc<StdMutex<QueueFixtureState>>>,
    headers: HeaderMap,
    Json(request): Json<CloudflarePullRequest>,
) -> (StatusCode, Json<CloudflarePullResponse>) {
    let mut state = state.lock().unwrap();
    if !offline_queue_authorized(&headers, &state.token)
        || request.batch_size != 1
        || request.visibility_timeout_ms != 10_000
    {
        state.invalid_requests += 1;
        return (
            StatusCode::BAD_REQUEST,
            Json(CloudflarePullResponse {
                success: false,
                result: None,
            }),
        );
    }
    state.pulls += 1;
    let message = state.messages.pop_front();
    if let Some(message) = message.as_ref() {
        state.pulled_message_ids.push(message.id.to_string());
    }
    let backlog_count = state.messages.len() as u64;
    (
        StatusCode::OK,
        Json(CloudflarePullResponse {
            success: true,
            result: Some(CloudflarePullResult {
                message_backlog_count: Some(backlog_count),
                messages: message.into_iter().collect(),
            }),
        }),
    )
}

#[cfg(feature = "offline-queue-fixture")]
async fn offline_queue_ack(
    State(state): State<Arc<StdMutex<QueueFixtureState>>>,
    headers: HeaderMap,
    Json(request): Json<CloudflareAckRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    let mut state = state.lock().unwrap();
    if !offline_queue_authorized(&headers, &state.token) {
        state.invalid_requests += 1;
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"success": false})),
        );
    }
    let ack_count = request.acks.len() as u64;
    let retry_count = request.retries.len() as u64;
    state
        .acknowledged_lease_ids
        .extend(request.acks.iter().map(|item| item.lease_id.to_string()));
    if ack_count + retry_count == 0 {
        state.invalid_requests += 1;
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "success": true,
            "result": {"ackCount": ack_count, "retryCount": retry_count}
        })),
    )
}

#[cfg(feature = "offline-queue-fixture")]
fn offline_queue_authorized(headers: &HeaderMap, token: &str) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == format!("Bearer {token}"))
}

fn queue_message(repository: &str) -> CloudflareQueueMessage {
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
    envelope.run_id = std::env::var("FOSSIL_TESTACODA_RUN_ID")
        .ok()
        .and_then(|value| RunId::parse(&value).ok())
        .unwrap_or_else(|| RunId::parse(&Uuid::now_v7().to_string()).unwrap());
    envelope.created_at = OffsetDateTime::now_utc().format(&Rfc3339).unwrap();
    envelope.request.repo_url = Url::parse(repository).unwrap();
    envelope.request.git_ref = "main".to_owned();
    envelope.request.task_mode = TaskMode::Patch;
    envelope.request.publish_mode = PublishMode::None;
    envelope.request.task_prompt = Some(TESTACODA_TASK_PROMPT.to_owned());
    envelope.request.changed_files_allowlist = Some(vec!["README.md".to_owned()]);
    envelope.request.max_diff_bytes = Some(8_192);
    message.body =
        base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&envelope).unwrap());
    message
}

fn private_tempdir() -> TempDir {
    let directory = tempfile::tempdir().unwrap();
    set_private_dir(directory.path());
    directory
}

fn set_private_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn write_private_file(path: &Path, value: &str) {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    std::io::Write::write_all(&mut file, value.as_bytes()).unwrap();
}

fn required_env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("integration runner must set {name}"))
}

async fn snapshot(harness: &Harness) -> SoyuzSimulatorSnapshot {
    harness.simulator.snapshot(harness.run_id).await.unwrap()
}

#[tokio::test]
async fn disabled_pilot_retries_without_observing_or_claiming_the_run() {
    let harness = Harness::new(queue_message(TESTACODA_REPOSITORY_URL), false).await;

    assert!(matches!(
        harness.coordinator.process(harness.message.clone()).await,
        QueueDisposition::Retry { .. }
    ));
    let canonical = snapshot(&harness).await;
    assert_eq!(canonical.request_count("read"), 0);
    assert_eq!(canonical.request_count("claim"), 0);
    assert_eq!(canonical.request_count("started"), 0);
    assert!(
        harness
            .store
            .container_launch(harness.run_id)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn other_repository_is_acknowledged_without_claim_or_launch() {
    let harness = Harness::new(
        queue_message("https://github.com/example/not-testacoda"),
        true,
    )
    .await;

    assert_eq!(
        harness.coordinator.process(harness.message.clone()).await,
        QueueDisposition::Acknowledge
    );
    let canonical = snapshot(&harness).await;
    assert_eq!(canonical.request_count("read"), 0);
    assert_eq!(canonical.request_count("claim"), 0);
    assert_eq!(canonical.request_count("started"), 0);
    assert!(
        harness
            .store
            .container_launch(harness.run_id)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn stale_and_denied_claims_never_start_or_launch() {
    for (owner, claim_id, lease_seconds) in [
        ("another-worker", Uuid::new_v4().to_string(), 120),
        (WORKER_ID, Uuid::new_v4().to_string(), 0),
    ] {
        let harness = Harness::new(queue_message(TESTACODA_REPOSITORY_URL), true).await;
        harness
            .simulator
            .seed_claimed_run(
                harness.run_id,
                "normal-runtime-claim-fence-test",
                owner,
                claim_id,
                lease_seconds,
            )
            .await;

        assert_eq!(
            harness.coordinator.process(harness.message.clone()).await,
            QueueDisposition::Acknowledge
        );
        let canonical = snapshot(&harness).await;
        assert_eq!(canonical.status, SoyuzRunStatus::Claimed);
        assert_eq!(canonical.request_count("claim"), 0);
        assert_eq!(canonical.request_count("started"), 0);
        assert!(
            harness
                .store
                .container_launch(harness.run_id)
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
#[ignore = "requires Docker Engine, the pinned Pi worker image, and the isolated mock broker stack"]
async fn normal_runtime_completes_one_exact_testacoda_edit_and_replay_cannot_duplicate_work() {
    let harness = Harness::new(queue_message(TESTACODA_REPOSITORY_URL), true).await;
    let mut supervisor = harness
        .start_supervisor(
            "testacoda_pilot",
            Some(fossil_storage::trusted_pi_worker_image()),
        )
        .await;

    assert_eq!(
        harness.coordinator.process(harness.message.clone()).await,
        QueueDisposition::Acknowledge
    );
    let launch = harness
        .wait_for_launch_state(ContainerLaunchState::ContainerRunning)
        .await;
    assert_eq!(launch.workload_kind, WorkloadKind::PiCodingV1);
    assert_eq!(
        launch.image_identity.as_deref(),
        Some(fossil_storage::trusted_pi_worker_image())
    );
    assert_eq!(
        launch.repository_url.as_deref(),
        Some(TESTACODA_REPOSITORY_URL)
    );
    assert_eq!(launch.authorized_git_ref.as_deref(), Some("main"));
    // The supervisor resolves main independently. Keep the README fixture
    // pinned while verifying the immutable commit recorded for this launch.
    let resolved_commit = launch
        .resolved_commit
        .as_deref()
        .expect("the supervisor records the resolved Testacoda commit");
    if std::env::var_os("FOSSIL_TESTACODA_PINNED_FIXTURE").is_some() {
        assert_eq!(
            resolved_commit, "f08cd57ae0fb3a92bc7c539ede83e8babd750504",
            "the offline fixture must use the pinned Testacoda commit"
        );
    }
    assert!(
        resolved_commit.len() == 40 && resolved_commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    );

    let descriptor = harness
        .store
        .execution_descriptor(harness.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(descriptor.request.publish_mode, PublishMode::None);
    assert_eq!(
        descriptor.request.task_prompt.as_deref(),
        Some(TESTACODA_TASK_PROMPT)
    );

    let workspace_root = harness._directory.path().join("workspaces");
    let identity = WorkspaceIdentity::parse(launch.workspace_identity.as_deref().unwrap()).unwrap();
    let policy = RepositoryPolicy::new(&workspace_root, [TESTACODA_REPOSITORY_URL]).unwrap();
    let expected_readme = fs::read(required_env("FOSSIL_PI_PILOT_EXPECTED_README_FILE")).unwrap();
    assert!(
        std::str::from_utf8(&expected_readme)
            .unwrap()
            .contains(TESTACODA_README_NEW_LINE)
    );
    wait_for_exact_readme(
        &policy,
        &identity,
        resolved_commit,
        ExpectedReadme {
            base_blob: &required_env("FOSSIL_PI_PILOT_BASE_README_BLOB"),
            contents: &expected_readme,
        },
        &harness.store,
        harness.run_id,
        launch.container_id.as_deref().unwrap(),
    )
    .await;
    wait_for_mock_provider_requests(2).await;

    // Redeliver while the mock provider is deliberately holding the worker's
    // second response. IPC recovery must attach to the durable launch row.
    assert_eq!(
        harness.coordinator.process(harness.message.clone()).await,
        QueueDisposition::Acknowledge
    );
    assert_eq!(harness.coordinator.metrics().duplicate_deliveries, 1);
    assert_eq!(
        harness
            .store
            .container_launch(harness.run_id)
            .unwrap()
            .unwrap()
            .container_name,
        launch.container_name
    );
    let in_flight = snapshot(&harness).await;
    assert_eq!(in_flight.request_count("claim"), 1);
    assert_eq!(in_flight.request_count("started"), 1);
    assert_eq!(in_flight.callback_count("claim"), 1);
    assert_eq!(in_flight.callback_count("started"), 1);

    let completed = harness
        .wait_for_launch_state(ContainerLaunchState::CleanupCompleted)
        .await;
    assert_eq!(completed.container_id, launch.container_id);
    assert_eq!(harness.store.execution_slot_owner().unwrap(), None);
    assert_eq!(
        harness
            .store
            .get_run(harness.run_id)
            .unwrap()
            .lifecycle_state,
        LocalLifecycleState::ExecutionTerminal
    );
    assert!(
        harness
            .store
            .pending_callbacks()
            .unwrap()
            .iter()
            .any(|callback| {
                matches!(
                    callback.payload,
                    fossil_storage::CallbackPayload::Completed { .. }
                )
            })
    );
    let replay = harness.coordinator.replay_pending_callbacks(10).await;
    assert_eq!(replay.delivered, 1);
    let canonical = snapshot(&harness).await;
    assert_eq!(canonical.status, SoyuzRunStatus::Completed);
    assert_eq!(canonical.callback_count("completed"), 1);
    assert_eq!(canonical.callback_count("failed"), 0);
    assert_eq!(canonical.callback_count("cancelled"), 0);
    assert_eq!(canonical.request_count("publication-manifests"), 0);
    assert_eq!(canonical.request_count("publication-intents"), 0);
    assert_eq!(canonical.publication_evidence_count, 0);
    assert_eq!(canonical.eligible_publication_intent_count(), 0);

    let token_path = workspace_root.join(format!("{}.gateway-token", identity.as_str()));
    assert!(!workspace_root.join(identity.as_str()).exists());
    assert!(!policy.prompt_path(&identity).exists());
    assert!(!token_path.exists());
    assert!(
        Command::new("docker")
            .args([
                "logs",
                &required_env("FOSSIL_PI_PILOT_MOCK_PROVIDER_CONTAINER_ID")
            ])
            .output()
            .is_ok_and(|output| {
                let logs = String::from_utf8_lossy(&output.stdout);
                output.status.success() && logs.matches("mock-provider: accepted").count() == 2
            }),
        "one task should produce the write call and its final inference response only"
    );

    harness.stop_supervisor(&mut supervisor).await;
}

#[cfg(feature = "offline-queue-fixture")]
#[tokio::test]
#[ignore = "requires a feature-enabled controller, Docker Engine, the published supervisor binary and pinned Pi worker image"]
async fn offline_controller_restart_replay_acks_without_a_second_worker_launch() {
    let message = queue_message(TESTACODA_REPOSITORY_URL);
    let harness = Harness::new(message.clone(), true).await;
    let published_worker_image = std::env::var("FOSSIL_PUBLISHED_SUPERVISOR_WORKER_IMAGE")
        .unwrap_or_else(|_| fossil_storage::trusted_pi_worker_image().to_owned());
    let mut supervisor = harness
        .start_supervisor("testacoda_pilot", Some(&published_worker_image))
        .await;
    let queue_token = format!("offline-queue-fixture-{}", Uuid::now_v7());
    let queue_token_path = harness._directory.path().join("queue-token");
    write_private_file(&queue_token_path, &queue_token);
    let queue = OfflineQueueFixture::start(queue_token.clone(), message.clone()).await;
    let mut controller = harness
        .start_controller(queue.origin(), &queue_token_path)
        .await;

    wait_for_queue_fixture_pulls(&queue, 1).await;
    let launch = harness
        .wait_for_launch_state(ContainerLaunchState::ContainerRunning)
        .await;
    assert_eq!(launch.workload_kind, WorkloadKind::PiCodingV1);
    assert_eq!(
        launch.image_identity.as_deref(),
        Some(published_worker_image.as_str())
    );
    assert_eq!(
        launch.repository_url.as_deref(),
        Some(TESTACODA_REPOSITORY_URL)
    );
    assert_eq!(launch.authorized_git_ref.as_deref(), Some("main"));
    let resolved_commit = launch
        .resolved_commit
        .as_deref()
        .expect("the published supervisor records the resolved Testacoda commit");
    if std::env::var_os("FOSSIL_TESTACODA_PINNED_FIXTURE").is_some() {
        assert_eq!(resolved_commit, "f08cd57ae0fb3a92bc7c539ede83e8babd750504");
    }
    assert!(
        resolved_commit.len() == 40 && resolved_commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    );

    let descriptor = harness
        .store
        .execution_descriptor(harness.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(descriptor.request.publish_mode, PublishMode::None);
    assert_eq!(
        descriptor.request.task_prompt.as_deref(),
        Some(TESTACODA_TASK_PROMPT)
    );

    let workspace_root = harness._directory.path().join("workspaces");
    let identity = WorkspaceIdentity::parse(launch.workspace_identity.as_deref().unwrap()).unwrap();
    let policy = RepositoryPolicy::new(&workspace_root, [TESTACODA_REPOSITORY_URL]).unwrap();
    let expected_readme = fs::read(required_env("FOSSIL_PI_PILOT_EXPECTED_README_FILE")).unwrap();
    assert!(
        std::str::from_utf8(&expected_readme)
            .unwrap()
            .contains(TESTACODA_README_NEW_LINE)
    );
    wait_for_exact_readme(
        &policy,
        &identity,
        resolved_commit,
        ExpectedReadme {
            base_blob: &required_env("FOSSIL_PI_PILOT_BASE_README_BLOB"),
            contents: &expected_readme,
        },
        &harness.store,
        harness.run_id,
        launch.container_id.as_deref().unwrap(),
    )
    .await;
    let completed = harness
        .wait_for_launch_state(ContainerLaunchState::CleanupCompleted)
        .await;
    let inference_requests_after_first_run = mock_provider_accepted_requests();
    assert!(
        inference_requests_after_first_run > 0,
        "the isolated task must use the mock inference service"
    );
    assert_eq!(completed.container_id, launch.container_id);
    assert_eq!(harness.store.execution_slot_owner().unwrap(), None);
    assert_eq!(
        harness
            .store
            .get_run(harness.run_id)
            .unwrap()
            .lifecycle_state,
        LocalLifecycleState::ExecutionTerminal
    );
    let first_queue_snapshot = wait_for_queue_fixture_acks(&queue, 1).await;
    assert_eq!(first_queue_snapshot.acknowledged_lease_ids.len(), 1);
    let first_canonical = wait_for_completed_callback(&harness).await;
    assert_eq!(first_canonical.callback_count("claim"), 1);
    assert_eq!(first_canonical.callback_count("started"), 1);
    assert_eq!(first_canonical.callback_count("completed"), 1);
    assert_eq!(first_canonical.callback_count("failed"), 0);
    assert_eq!(first_canonical.callback_count("cancelled"), 0);
    assert_eq!(first_canonical.request_count("publication-manifests"), 0);
    assert_eq!(first_canonical.request_count("publication-intents"), 0);
    assert_eq!(first_canonical.publication_evidence_count, 0);

    stop_controller(&mut controller).await;
    let mut duplicate = message;
    duplicate.id = QueueMessageId::parse(format!("offline-duplicate-{}", Uuid::now_v7())).unwrap();
    duplicate.lease_id = QueueLeaseId::parse(format!("offline-lease-{}", Uuid::now_v7())).unwrap();
    queue.enqueue(duplicate);

    let mut restarted_controller = harness
        .start_controller(queue.origin(), &queue_token_path)
        .await;
    let final_queue_snapshot = wait_for_queue_fixture_acks(&queue, 2).await;
    stop_controller(&mut restarted_controller).await;
    assert!(final_queue_snapshot.pulls >= 2);
    assert_eq!(final_queue_snapshot.pulled_message_ids.len(), 2);
    assert_ne!(
        final_queue_snapshot.pulled_message_ids[0],
        final_queue_snapshot.pulled_message_ids[1]
    );
    assert_eq!(final_queue_snapshot.acknowledged_lease_ids.len(), 2);
    assert_eq!(final_queue_snapshot.pending_messages, 0);
    assert_eq!(final_queue_snapshot.invalid_requests, 0);

    let replay_launch = harness
        .store
        .container_launch(harness.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(replay_launch.container_id, launch.container_id);
    assert_eq!(replay_launch.container_name, launch.container_name);
    assert_eq!(replay_launch.state, ContainerLaunchState::CleanupCompleted);
    let final_canonical = snapshot(&harness).await;
    assert_eq!(final_canonical.callback_count("claim"), 1);
    assert_eq!(final_canonical.callback_count("started"), 1);
    assert_eq!(final_canonical.callback_count("completed"), 1);
    assert_eq!(final_canonical.callback_count("failed"), 0);
    assert_eq!(final_canonical.callback_count("cancelled"), 0);
    assert_eq!(final_canonical.request_count("publication-manifests"), 0);
    assert_eq!(final_canonical.request_count("publication-intents"), 0);
    assert_eq!(final_canonical.publication_evidence_count, 0);
    assert_eq!(final_canonical.eligible_publication_intent_count(), 0);
    assert_eq!(
        mock_provider_accepted_requests(),
        inference_requests_after_first_run,
        "replaying the completed run must not make more inference requests"
    );

    let controller_logs = fs::read_to_string(
        harness
            ._directory
            .path()
            .join("rusty-fossil-controller.log"),
    )
    .unwrap();
    assert_eq!(controller_logs.matches("message_pulled").count(), 2);
    assert_eq!(controller_logs.matches("processing_disposition").count(), 2);
    assert_eq!(controller_logs.matches("message_acknowledged").count(), 2);
    assert!(!controller_logs.contains(&queue_token));
    assert!(!controller_logs.contains(TESTACODA_TASK_PROMPT));

    let token_path = workspace_root.join(format!("{}.gateway-token", identity.as_str()));
    assert!(!workspace_root.join(identity.as_str()).exists());
    assert!(!policy.prompt_path(&identity).exists());
    assert!(!token_path.exists());
    harness.stop_supervisor(&mut supervisor).await;
}

#[cfg(feature = "offline-queue-fixture")]
async fn wait_for_queue_fixture_pulls(queue: &OfflineQueueFixture, expected: usize) {
    timeout(Duration::from_secs(30), async {
        loop {
            let snapshot = queue.snapshot();
            if snapshot.pulled_message_ids.len() >= expected {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("controller did not pull the offline Queue message");
}

#[cfg(feature = "offline-queue-fixture")]
async fn wait_for_queue_fixture_acks(
    queue: &OfflineQueueFixture,
    expected: usize,
) -> QueueFixtureSnapshot {
    timeout(Duration::from_secs(60), async {
        loop {
            let snapshot = queue.snapshot();
            if snapshot.acknowledged_lease_ids.len() >= expected {
                return snapshot;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("controller did not confirm the expected offline Queue ACK count")
}

#[cfg(feature = "offline-queue-fixture")]
async fn wait_for_completed_callback(harness: &Harness) -> SoyuzSimulatorSnapshot {
    timeout(Duration::from_secs(60), async {
        loop {
            let snapshot = snapshot(harness).await;
            if snapshot.callback_count("completed") >= 1 {
                return snapshot;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("controller did not deliver the completion callback to the isolated Soyuz fixture")
}

#[cfg(feature = "offline-queue-fixture")]
async fn stop_controller(controller: &mut Child) {
    if controller.try_wait().unwrap().is_some() {
        panic!("controller exited before the fixture requested its restart");
    }
    let pid = controller.id().expect("controller process has a PID");
    let status = TokioCommand::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .await
        .expect("send SIGTERM to the completed controller process");
    assert!(status.success());
    let status = timeout(Duration::from_secs(10), controller.wait())
        .await
        .expect("controller did not stop after SIGTERM")
        .unwrap();
    assert!(status.success(), "controller did not shut down cleanly");
}

#[tokio::test]
#[ignore = "requires Docker Engine and a normal fossil-supervisord binary"]
async fn disabled_supervisor_rejects_an_authenticated_launch_without_starting_work() {
    let harness = Harness::new(queue_message(TESTACODA_REPOSITORY_URL), false).await;
    let mut supervisor = harness.start_supervisor("disabled", None).await;
    let client = SupervisorIpcClient::new(&harness.socket_path, IPC_TOKEN).unwrap();

    assert!(matches!(
        client.launch(harness.run_id).await,
        Err(fossil_supervisor::SupervisorIpcError::ExecutionDisabled)
    ));
    let canonical = snapshot(&harness).await;
    assert_eq!(canonical.request_count("claim"), 0);
    assert_eq!(canonical.request_count("started"), 0);
    assert!(
        harness
            .store
            .container_launch(harness.run_id)
            .unwrap()
            .is_none()
    );
    harness.stop_supervisor(&mut supervisor).await;
}

#[tokio::test]
#[ignore = "requires the normal fossil-supervisord binary; Docker is not contacted for a wrong digest"]
async fn normal_supervisor_binary_rejects_a_wrong_trusted_worker_digest_at_startup() {
    let message = queue_message(TESTACODA_REPOSITORY_URL);
    let harness = Harness::new(message, true).await;
    let directory = harness._directory.path();
    let workspace_root = directory.join("workspaces");
    fs::create_dir(&workspace_root).unwrap();
    set_private_dir(&workspace_root);
    let soyuz_token = directory.join("supervisor-soyuz-token");
    let ipc_token = directory.join("supervisor-ipc-token");
    write_private_file(&soyuz_token, harness.simulator.token());
    write_private_file(&ipc_token, IPC_TOKEN);
    let wrong_image = format!(
        "docker.io/cyanautomation/rusty-fossil-pi-worker@sha256:{}",
        "0".repeat(64)
    );
    let binary = std::env::var_os("FOSSIL_SUPERVISORD_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join("target/debug/fossil-supervisord")
        });
    let status = TokioCommand::new(binary)
        .env("FOSSIL_SUPERVISOR_SOCKET", &harness.socket_path)
        .env(
            "FOSSIL_SUPERVISOR_STATE_DB",
            directory.join("fossil.sqlite3"),
        )
        .env("FOSSIL_SUPERVISOR_EXECUTION_MODE", "testacoda_pilot")
        .env("FOSSIL_SUPERVISOR_IMAGE", wrong_image)
        .env("FOSSIL_SUPERVISOR_PI_WORKSPACE_ROOT", &workspace_root)
        .env(
            "FOSSIL_SUPERVISOR_PI_WORKER_NETWORK",
            required_env("FOSSIL_SUPERVISOR_PI_WORKER_NETWORK"),
        )
        .env(
            "FOSSIL_SUPERVISOR_GATEWAY_CA_FILE",
            required_env("FOSSIL_SUPERVISOR_GATEWAY_CA_FILE"),
        )
        .env(
            "FOSSIL_SUPERVISOR_GATEWAY_SIGNING_KEY_FILE",
            required_env("FOSSIL_SUPERVISOR_GATEWAY_SIGNING_KEY_FILE"),
        )
        .env("FOSSIL_SUPERVISOR_PI_MODEL", PILOT_MODEL)
        .env("FOSSIL_SUPERVISOR_IPC_TOKEN_FILE", &ipc_token)
        .env("FOSSIL_SUPERVISOR_DOCKER_SOCKET", &harness.docker_socket)
        .env("SOYUZ_API_ORIGIN", harness.simulator.uri())
        .env("SOYUZ_WORKER_ID", harness.worker_id.as_str())
        .env("SOYUZ_WORKER_API_TOKEN_FILE", &soyuz_token)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .unwrap();
    assert!(!status.success());
    assert!(!harness.socket_path.exists());
    assert_eq!(snapshot(&harness).await.request_count("read"), 0);
    assert!(
        harness
            .store
            .container_launch(harness.run_id)
            .unwrap()
            .is_none()
    );
}

struct ExpectedReadme<'a> {
    base_blob: &'a str,
    contents: &'a [u8],
}

async fn wait_for_exact_readme(
    policy: &RepositoryPolicy,
    identity: &WorkspaceIdentity,
    resolved_commit: &str,
    expected: ExpectedReadme<'_>,
    store: &SqliteStore,
    run_id: RunId,
    container_id: &str,
) {
    let mut last_validation_issue = "workspace has not been prepared".to_owned();
    let result = timeout(Duration::from_secs(30), async {
        loop {
            match policy
                .restore_prepared_workspace(
                    identity.clone(),
                    TESTACODA_REPOSITORY_URL,
                    "main",
                    resolved_commit,
                )
                .await
            {
                Ok(workspace) => match policy.validate_testacoda_readme_change(&workspace).await {
                    Ok(changes)
                        if changes
                            .first()
                            .is_some_and(|change| change.old_blob_sha == expected.base_blob)
                            && fs::read(workspace.path().join("README.md"))
                                .is_ok_and(|bytes| bytes == expected.contents) =>
                    {
                        return;
                    }
                    Ok(_) => {
                        last_validation_issue =
                            "base README blob or final README differs from the pinned fixture"
                                .to_owned()
                    }
                    Err(error) => last_validation_issue = error.to_string(),
                },
                Err(error) => last_validation_issue = error.to_string(),
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    if result.is_err() {
        let workspace = policy.workspace_path(identity);
        let git_status = Command::new("git")
            .args(["status", "--short"])
            .current_dir(&workspace)
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_else(|| "unavailable".to_owned());
        let worker_state = Command::new("docker")
            .args([
                "inspect",
                "--format",
                "{{.State.Status}} exit={{.State.ExitCode}} oom={{.State.OOMKilled}}",
                container_id,
            ])
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_else(|| "unavailable".to_owned());
        let launch_state = store
            .container_launch(run_id)
            .ok()
            .flatten()
            .map(|launch| {
                format!(
                    "{:?} exit={:?} outcome={:?} diagnostic={:?}",
                    launch.state, launch.exit_code, launch.outcome_class, launch.diagnostic_summary
                )
            })
            .unwrap_or_else(|| "unavailable".to_owned());
        let provider_logs = Command::new("docker")
            .args([
                "logs",
                &required_env("FOSSIL_PI_PILOT_MOCK_PROVIDER_CONTAINER_ID"),
            ])
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        let accepted_requests = provider_logs.matches("mock-provider: accepted").count();
        let rejected_requests = provider_logs.matches("mock-provider: rejected").count();
        let gateway_logs = Command::new("docker")
            .args([
                "logs",
                &required_env("FOSSIL_PI_PILOT_GATEWAY_CONTAINER_ID"),
            ])
            .output()
            .ok()
            .map(|output| {
                let mut logs = String::from_utf8_lossy(&output.stdout).into_owned();
                logs.push_str(&String::from_utf8_lossy(&output.stderr));
                logs
            })
            .unwrap_or_default();
        let gateway_tls_errors = gateway_logs.matches("gateway TLS handshake failed").count()
            + gateway_logs
                .matches("gateway HTTPS connection ended with an error")
                .count();
        let gateway_request_errors = gateway_logs.matches("model gateway request failed").count()
            + gateway_logs
                .matches("model gateway rejected invalid run-scoped authentication")
                .count()
            + gateway_logs
                .matches("model gateway rejected an invalid completion request")
                .count();
        panic!(
            "trusted host validation did not observe the exact README-only diff: issue={last_validation_issue}; git_status={git_status:?}; launch={launch_state:?}; worker={worker_state:?}; mock_provider_accepted={accepted_requests}; mock_provider_rejected={rejected_requests}; gateway_tls_errors={gateway_tls_errors}; gateway_request_errors={gateway_request_errors}"
        );
    }
}

async fn wait_for_mock_provider_requests(expected: usize) {
    timeout(Duration::from_secs(10), async {
        loop {
            if mock_provider_accepted_requests() == expected {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("mock provider did not receive the expected inference request count");
}

fn mock_provider_accepted_requests() -> usize {
    let provider_id = required_env("FOSSIL_PI_PILOT_MOCK_PROVIDER_CONTAINER_ID");
    let output = Command::new("docker")
        .args(["logs", &provider_id])
        .output()
        .expect("read isolated mock provider logs");
    assert!(output.status.success(), "read isolated mock provider logs");
    String::from_utf8_lossy(&output.stdout)
        .matches("mock-provider: accepted")
        .count()
}
