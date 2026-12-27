//! Test-only stateful implementation of the Soyuz worker HTTP contract.
//!
//! This intentionally models only the worker routes consumed by Rusty-Fossil.
//! It is based on Soyuz's `docs/CONTRACT.md`, `src/api/workers.ts`,
//! `src/db/runs.ts`, and `tests/api/worker-api.test.ts`; it is not a copy of
//! Soyuz's D1/Queue service and does not claim to replace tests against Soyuz.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use fossil_core::contract::SoyuzRunStatus;
use fossil_core::ids::RunId;
use fossil_core::queue::{PublishMode, SoyuzRunRequest, TaskMode};
use fossil_publication::{PublicationArtifact, canonicalize};
use ring::digest::{SHA256, digest};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;
use url::Url;
use uuid::Uuid;

const DEFAULT_LEASE_SECONDS: u64 = 120;
const MAX_EVENT_BYTES: usize = 12 * 1024;

#[derive(Clone)]
pub struct SoyuzSimulator {
    inner: Arc<Mutex<SimulatorState>>,
    origin: Url,
    token: Arc<str>,
    _server: Arc<ServerTask>,
}

/// Hold one successful event response after its durable simulator commit.
#[derive(Clone)]
pub struct EventResponsePause {
    committed: Arc<Notify>,
    resume: Arc<Notify>,
}

#[allow(dead_code)] // The handoff integration test uses this shared fixture.
impl EventResponsePause {
    pub async fn wait_committed(&self) {
        self.committed.notified().await;
    }

    pub fn release(&self) {
        self.resume.notify_one();
    }
}

struct ServerTask(JoinHandle<()>);

impl Drop for ServerTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Debug, Clone)]
pub struct SoyuzSimulatorSnapshot {
    pub status: SoyuzRunStatus,
    pub worker_id: Option<String>,
    pub claim_callback_id: Option<String>,
    pub claim_expires_at: Option<String>,
    pub cancel_requested_at: Option<String>,
    pub stage: Option<String>,
    pub operational_health: String,
    callbacks: Vec<String>,
    requests: HashMap<String, usize>,
    publication_route_attempts: HashMap<String, usize>,
    pub event_payloads: Vec<Value>,
    // The Pi publication fixture reads these fields from a different
    // integration-test binary; each binary compiles its own copy of support.
    #[allow(dead_code)]
    pub publication_intent: Option<PublicationIntentSnapshot>,
    #[allow(dead_code)]
    pub publication_evidence_count: usize,
}

impl SoyuzSimulatorSnapshot {
    #[allow(dead_code)]
    pub fn audit_json(&self) -> Value {
        let mut requests = self.requests.clone();
        for operation in [
            "read",
            "claim",
            "started",
            "events",
            "completed",
            "failed",
            "cancelled",
            "publication-manifests",
            "publication-intents",
        ] {
            requests.entry(operation.to_owned()).or_default();
        }
        let mut route_attempts = self.publication_route_attempts.clone();
        for operation in ["publication-manifests", "publication-intents"] {
            route_attempts.entry(operation.to_owned()).or_default();
        }
        let callbacks: HashMap<&str, usize> = [
            "claim",
            "started",
            "events",
            "completed",
            "failed",
            "cancelled",
        ]
        .into_iter()
        .map(|operation| (operation, self.callback_count(operation)))
        .collect();
        json!({"status": self.status, "requests": requests, "callbacks": callbacks,
            "route_attempts": route_attempts,
            "publication_evidence_count": self.publication_evidence_count,
            "eligible_publication_intent_count": self.eligible_publication_intent_count()})
    }

    pub fn callback_count(&self, operation: &str) -> usize {
        self.callbacks
            .iter()
            .filter(|seen| seen.as_str() == operation)
            .count()
    }

    pub fn request_count(&self, operation: &str) -> usize {
        self.requests.get(operation).copied().unwrap_or_default()
    }

    #[allow(dead_code)] // Used by the Pi publication fixture integration test.
    pub fn eligible_publication_intent_count(&self) -> usize {
        usize::from(self.publication_intent.is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicationIntentSnapshot {
    pub publication_id: String,
    pub state: String,
    pub artifact_digest: String,
    pub base_sha: String,
}

impl SoyuzSimulator {
    pub async fn start(token: impl Into<String>) -> Result<Self, std::io::Error> {
        Self::start_on(token, "127.0.0.1:0".parse().expect("loopback address")).await
    }

    pub async fn start_on(
        token: impl Into<String>,
        address: std::net::SocketAddr,
    ) -> Result<Self, std::io::Error> {
        let token: Arc<str> = Arc::from(token.into());
        let inner = Arc::new(Mutex::new(SimulatorState::new()));
        let app = router(Arc::clone(&inner), Arc::clone(&token));
        let listener = TcpListener::bind(address).await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            inner,
            origin: Url::parse(&format!("http://{address}")).expect("bound address is a URL"),
            token,
            _server: Arc::new(ServerTask(server)),
        })
    }

    pub fn uri(&self) -> String {
        self.origin.as_str().trim_end_matches('/').to_owned()
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub async fn seed_queued_run(&self, run_id: RunId, display_id: impl Into<String>) {
        self.seed_queued_run_inner(run_id, display_id.into(), None)
            .await;
    }

    /// Seeds an already claimed canonical run for fail-closed recovery tests.
    /// A zero-second lease is stale at the simulator's current clock.
    #[allow(dead_code)] // Used by the normal-runtime Testacoda integration test.
    pub async fn seed_claimed_run(
        &self,
        run_id: RunId,
        display_id: impl Into<String>,
        worker_id: impl Into<String>,
        claim_callback_id: impl Into<String>,
        lease_seconds: u64,
    ) {
        let mut state = self.inner.lock().await;
        let now_ms = state.now_ms;
        let mut run = SimRun::queued(run_id.to_string(), display_id.into(), None, now_ms);
        run.status = SoyuzRunStatus::Claimed;
        run.worker_id = Some(worker_id.into());
        run.claim_callback_id = Some(claim_callback_id.into());
        run.claim_expires_at = Some(format_time(
            now_ms.saturating_add((lease_seconds.min(300) as i64).saturating_mul(1_000)),
        ));
        run.stage = Some("claimed".to_owned());
        state.runs.insert(run_id.to_string(), run);
    }

    #[allow(dead_code)] // Used by the Pi publication fixture integration test.
    pub async fn seed_queued_run_with_request(
        &self,
        run_id: RunId,
        display_id: impl Into<String>,
        request: SoyuzRunRequest,
    ) {
        self.seed_queued_run_inner(run_id, display_id.into(), Some(request))
            .await;
    }

    async fn seed_queued_run_inner(
        &self,
        run_id: RunId,
        display_id: String,
        request: Option<SoyuzRunRequest>,
    ) {
        let mut state = self.inner.lock().await;
        let now = state.now_ms;
        state.runs.insert(
            run_id.to_string(),
            SimRun::queued(run_id.to_string(), display_id, request, now),
        );
    }

    /// Installs the same repository/ref/mode/base fence the live Soyuz
    /// publication allowlist would supply. This is simulator configuration,
    /// not a new worker contract field.
    #[allow(dead_code)] // Used by the Pi publication fixture integration test.
    pub async fn configure_publication_policy_for_test(
        &self,
        run_id: RunId,
        repository_url: impl Into<String>,
        base_ref: impl Into<String>,
        base_sha: impl Into<String>,
        allowed_modes: &[&str],
    ) {
        if let Some(run) = self.inner.lock().await.runs.get_mut(&run_id.to_string()) {
            run.publication_policy = Some(SimPublicationPolicy {
                repository_url: repository_url.into(),
                base_ref: base_ref.into(),
                base_sha: base_sha.into(),
                allowed_modes: allowed_modes
                    .iter()
                    .map(|mode| (*mode).to_owned())
                    .collect(),
            });
        }
    }

    /// Simulates Soyuz's queued/claimed cancellation and running cancellation
    /// intent transitions through its run-control API.
    pub async fn request_cancel(&self, run_id: RunId) -> Result<(), String> {
        let mut state = self.inner.lock().await;
        let now = state.now_ms;
        let run = state
            .runs
            .get_mut(&run_id.to_string())
            .ok_or_else(|| "run not found".to_owned())?;
        match run.status {
            SoyuzRunStatus::Queued | SoyuzRunStatus::Claimed => {
                run.status = SoyuzRunStatus::Cancelled;
                run.cancel_requested_at = Some(format_time(now));
            }
            SoyuzRunStatus::Running => {
                run.status = SoyuzRunStatus::CancelRequested;
                run.cancel_requested_at = Some(format_time(now));
            }
            SoyuzRunStatus::CancelRequested => {}
            SoyuzRunStatus::Admitting
            | SoyuzRunStatus::Completed
            | SoyuzRunStatus::Failed
            | SoyuzRunStatus::Cancelled
            | SoyuzRunStatus::AdmissionFailed => {}
        }
        run.updated_at = format_time(now);
        Ok(())
    }

    /// Makes the next successful operation commit its state change and then
    /// return a service error, reproducing an ambiguous lost response.
    pub async fn fail_after_commit_once(&self, run_id: RunId, operation: &str) {
        let mut state = self.inner.lock().await;
        state
            .fail_after_commit
            .insert((run_id.to_string(), operation.to_owned()));
    }

    #[allow(dead_code)] // Other integration-test binaries do not pause responses.
    pub async fn pause_next_event_response(&self, run_id: RunId) -> EventResponsePause {
        let pause = EventResponsePause {
            committed: Arc::new(Notify::new()),
            resume: Arc::new(Notify::new()),
        };
        self.inner
            .lock()
            .await
            .pause_event_response
            .insert(run_id.to_string(), pause.clone());
        pause
    }

    /// Runs cancellation after Soyuz commits `/started` but before returning
    /// its response, making the coordinator's final canonical gate observable.
    pub async fn cancel_after_started_once(&self, run_id: RunId) {
        self.inner
            .lock()
            .await
            .cancel_after_started
            .insert(run_id.to_string());
    }

    /// Advances the simulator clock without sleeping so lease-boundary tests
    /// remain deterministic.
    pub async fn advance_time(&self, duration: Duration) {
        let mut state = self.inner.lock().await;
        let millis = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
        state.now_ms = state.now_ms.saturating_add(millis);
    }

    /// Models Soyuz's scheduled expired-claim reconciliation and subsequent
    /// requeue. It does not emulate Cloudflare Queue publication or leases.
    pub async fn reconcile_expired_claim(&self, run_id: RunId) -> Result<bool, String> {
        let mut state = self.inner.lock().await;
        let now_ms = state.now_ms;
        let run = state
            .runs
            .get_mut(&run_id.to_string())
            .ok_or_else(|| "run not found".to_owned())?;
        if run.status != SoyuzRunStatus::Claimed || !claim_expired(run, now_ms) {
            return Ok(false);
        }
        run.status = SoyuzRunStatus::Queued;
        run.worker_id = None;
        run.claim_expires_at = None;
        run.updated_at = format_time(now_ms);
        Ok(true)
    }

    pub async fn snapshot(&self, run_id: RunId) -> Result<SoyuzSimulatorSnapshot, String> {
        let state = self.inner.lock().await;
        let run = state
            .runs
            .get(&run_id.to_string())
            .ok_or_else(|| "run not found".to_owned())?;
        Ok(SoyuzSimulatorSnapshot {
            status: run.status,
            worker_id: run.worker_id.clone(),
            claim_callback_id: run.claim_callback_id.clone(),
            claim_expires_at: run.claim_expires_at.clone(),
            cancel_requested_at: run.cancel_requested_at.clone(),
            stage: run.stage.clone(),
            operational_health: run.operational_health.clone(),
            callbacks: run
                .callbacks
                .values()
                .map(|event| event.operation.clone())
                .collect(),
            requests: run.request_counts.clone(),
            publication_route_attempts: state.publication_route_attempts.clone(),
            event_payloads: run
                .callbacks
                .values()
                .filter(|event| event.operation == "events")
                .map(|event| event.payload.clone())
                .collect(),
            publication_intent: run.publication_intent.as_ref().map(|intent| {
                PublicationIntentSnapshot {
                    publication_id: intent.publication_id.to_string(),
                    state: intent.state.to_owned(),
                    artifact_digest: intent.artifact_digest.clone(),
                    base_sha: intent.base_sha.clone(),
                }
            }),
            publication_evidence_count: run.validation_evidence.len(),
        })
    }
}

#[derive(Clone)]
struct SimulatorState {
    now_ms: i64,
    runs: HashMap<String, SimRun>,
    publication_route_attempts: HashMap<String, usize>,
    fail_after_commit: HashSet<(String, String)>,
    pause_event_response: HashMap<String, EventResponsePause>,
    cancel_after_started: HashSet<String>,
}

impl SimulatorState {
    fn new() -> Self {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(i64::MAX as u128) as i64;
        Self {
            now_ms,
            runs: HashMap::new(),
            publication_route_attempts: HashMap::new(),
            fail_after_commit: HashSet::new(),
            pause_event_response: HashMap::new(),
            cancel_after_started: HashSet::new(),
        }
    }
}

#[derive(Clone)]
struct SimRun {
    run_id: String,
    display_id: String,
    status: SoyuzRunStatus,
    worker_id: Option<String>,
    claim_callback_id: Option<String>,
    claim_expires_at: Option<String>,
    cancel_requested_at: Option<String>,
    stage: Option<String>,
    updated_at: String,
    last_heartbeat_at: Option<String>,
    operational_health: String,
    callbacks: HashMap<String, RecordedCallback>,
    request_counts: HashMap<String, usize>,
    request: Option<SoyuzRunRequest>,
    publication_policy: Option<SimPublicationPolicy>,
    publication_manifests: HashMap<String, SimPublicationManifest>,
    validation_evidence: HashMap<String, SimPublicationEvidence>,
    publication_intent: Option<SimPublicationIntent>,
}

impl SimRun {
    fn queued(
        run_id: String,
        display_id: String,
        request: Option<SoyuzRunRequest>,
        now_ms: i64,
    ) -> Self {
        Self {
            run_id,
            display_id,
            status: SoyuzRunStatus::Queued,
            worker_id: None,
            claim_callback_id: None,
            claim_expires_at: None,
            cancel_requested_at: None,
            stage: None,
            updated_at: format_time(now_ms),
            last_heartbeat_at: None,
            operational_health: "unknown".to_owned(),
            callbacks: HashMap::new(),
            request_counts: HashMap::new(),
            request,
            publication_policy: None,
            publication_manifests: HashMap::new(),
            validation_evidence: HashMap::new(),
            publication_intent: None,
        }
    }

    fn canonical_json(&self) -> Value {
        json!({
            "runId": self.run_id,
            "displayId": self.display_id,
            "contractVersion": "1",
            "status": self.status.as_str(),
            "cancelRequestedAt": self.cancel_requested_at,
            "claimExpiresAt": self.claim_expires_at,
            "workerId": self.worker_id,
            "claimCallbackId": self.claim_callback_id,
            "stage": self.stage,
            "updatedAt": self.updated_at,
            "lastHeartbeatAt": self.last_heartbeat_at,
            "operationalHealth": self.operational_health,
            "origin": { "type": "kaseki", "id": "soyuz-simulator" },
            "retryOf": null,
        })
    }
}

#[derive(Clone)]
struct SimPublicationPolicy {
    repository_url: String,
    base_ref: String,
    base_sha: String,
    allowed_modes: HashSet<String>,
}

#[derive(Clone)]
struct SimPublicationManifest {
    artifact: PublicationArtifact,
    canonical_bytes: Vec<u8>,
    digest: String,
}

#[derive(Clone)]
struct SimPublicationEvidence {
    event_id: String,
    worker_id: String,
    claim_callback_id: String,
    artifact_id: String,
    artifact_digest: String,
    base_ref: String,
    base_sha: String,
}

#[derive(Clone)]
struct SimPublicationIntent {
    publication_id: Uuid,
    state: &'static str,
    request: Value,
    artifact_digest: String,
    base_sha: String,
}

#[derive(Clone)]
struct RecordedCallback {
    operation: String,
    kind: String,
    worker_id: String,
    stage: Option<String>,
    payload: Value,
}

impl RecordedCallback {
    fn matches(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.worker_id == other.worker_id
            && self.stage == other.stage
            && self.payload == other.payload
    }
}

fn router(inner: Arc<Mutex<SimulatorState>>, token: Arc<str>) -> Router {
    let audit_state = inner.clone();
    Router::new()
        .route("/v1/worker/runs/{run_id}", get(read_run))
        .route("/v1/worker/runs/{run_id}/claim", post(claim))
        .route("/v1/worker/runs/{run_id}/started", post(started))
        .route("/v1/worker/runs/{run_id}/events", post(event))
        .route(
            "/v1/worker/runs/{run_id}/publication-manifests/{artifact_id}",
            put(upload_publication_manifest),
        )
        .route(
            "/v1/worker/runs/{run_id}/publication-intents",
            post(register_publication_intent),
        )
        .route("/v1/worker/runs/{run_id}/completed", post(completed))
        .route("/v1/worker/runs/{run_id}/failed", post(failed))
        .route("/v1/worker/runs/{run_id}/cancelled", post(cancelled))
        .layer(DefaultBodyLimit::max(9 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(
            audit_state,
            count_publication_route_attempt,
        ))
        .with_state((inner, token))
}

async fn count_publication_route_attempt(
    State(state): State<Arc<Mutex<SimulatorState>>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let operation =
        if path.starts_with("/v1/worker/runs/") && path.contains("/publication-manifests/") {
            Some("publication-manifests")
        } else if path.starts_with("/v1/worker/runs/")
            && path.trim_end_matches('/').ends_with("/publication-intents")
        {
            Some("publication-intents")
        } else {
            None
        };
    if let Some(operation) = operation {
        *state
            .lock()
            .await
            .publication_route_attempts
            .entry(operation.to_owned())
            .or_default() += 1;
    }
    next.run(request).await
}

type ServerState = (Arc<Mutex<SimulatorState>>, Arc<str>);
type SimResponse = (StatusCode, Json<Value>);

async fn read_run(
    State((state, token)): State<ServerState>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
) -> SimResponse {
    if !authorized(&headers, &token) {
        return error(
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "Worker token rejected",
        );
    }
    let mut state = state.lock().await;
    let Some(run) = state.runs.get_mut(&run_id) else {
        return error(StatusCode::NOT_FOUND, "RUN_NOT_FOUND", "Run was not found");
    };
    *run.request_counts.entry("read".to_owned()).or_default() += 1;
    success(run.canonical_json())
}

async fn claim(
    State((state, token)): State<ServerState>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> SimResponse {
    post_operation(state, token, run_id, "claim", headers, body).await
}

async fn started(
    State((state, token)): State<ServerState>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> SimResponse {
    post_operation(state, token, run_id, "started", headers, body).await
}

async fn event(
    State((state, token)): State<ServerState>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> SimResponse {
    post_operation(state, token, run_id, "events", headers, body).await
}

async fn completed(
    State((state, token)): State<ServerState>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> SimResponse {
    post_operation(state, token, run_id, "completed", headers, body).await
}

async fn failed(
    State((state, token)): State<ServerState>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> SimResponse {
    post_operation(state, token, run_id, "failed", headers, body).await
}

async fn cancelled(
    State((state, token)): State<ServerState>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> SimResponse {
    post_operation(state, token, run_id, "cancelled", headers, body).await
}

async fn upload_publication_manifest(
    State((shared, token)): State<ServerState>,
    Path((run_id, artifact_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> SimResponse {
    if !authorized(&headers, &token) {
        return error(
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "Worker token rejected",
        );
    }
    let mut state = shared.lock().await;
    let now_ms = state.now_ms;
    let result = {
        let Some(run) = state.runs.get_mut(&run_id) else {
            return error(StatusCode::NOT_FOUND, "RUN_NOT_FOUND", "Run was not found");
        };
        *run.request_counts
            .entry("publication-manifests".to_owned())
            .or_default() += 1;
        accept_publication_manifest(run, &artifact_id, &headers, &body, now_ms)
    };
    let data = match result {
        Ok(data) => data,
        Err(failure) => return failure.response(),
    };
    if state
        .fail_after_commit
        .remove(&(run_id, "publication-manifests".to_owned()))
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "PUBLICATION_MANIFEST_UNAVAILABLE",
            "Soyuz committed the manifest but its response was lost.",
        );
    }
    success_with_status(StatusCode::CREATED, data)
}

async fn register_publication_intent(
    State((shared, token)): State<ServerState>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> SimResponse {
    if !authorized(&headers, &token) {
        return error(
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "Worker token rejected",
        );
    }
    let mut state = shared.lock().await;
    let now_ms = state.now_ms;
    let result = {
        let Some(run) = state.runs.get_mut(&run_id) else {
            return error(StatusCode::NOT_FOUND, "RUN_NOT_FOUND", "Run was not found");
        };
        *run.request_counts
            .entry("publication-intents".to_owned())
            .or_default() += 1;
        accept_publication_intent(run, &headers, &body, now_ms)
    };
    let data = match result {
        Ok(data) => data,
        Err(failure) => return failure.response(),
    };
    if state
        .fail_after_commit
        .remove(&(run_id, "publication-intents".to_owned()))
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "PUBLICATION_INTENT_UNAVAILABLE",
            "Soyuz committed the publication intent but its response was lost.",
        );
    }
    success_with_status(StatusCode::CREATED, data)
}

fn accept_publication_manifest(
    run: &mut SimRun,
    path_artifact_id: &str,
    headers: &HeaderMap,
    bytes: &[u8],
    now_ms: i64,
) -> Result<Value, ApiFailure> {
    ensure_active_publication_claim(run, headers, now_ms)?;
    if bytes.is_empty() || bytes.len() > 8 * 1024 * 1024 {
        return Err(invalid_publication(
            "Publication manifest exceeds the v1 size limit",
        ));
    }
    let path_id = Uuid::parse_str(path_artifact_id)
        .map_err(|_| invalid_publication("Artifact ID must be a UUIDv7"))?;
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| invalid_publication("Publication manifest must be JSON"))?;
    let artifact: PublicationArtifact = serde_json::from_value(value.clone())
        .map_err(|_| invalid_publication("Publication manifest does not match Kirisame v1"))?;
    let canonical = canonicalize(&value)
        .map_err(|_| invalid_publication("Publication manifest is not canonicalizable"))?;
    if canonical != bytes {
        return Err(invalid_publication(
            "Publication manifest must use canonical JSON bytes",
        ));
    }
    validate_publication_artifact(run, &artifact)?;
    let artifact_id = artifact.artifact_id.to_string();
    if path_id != artifact.artifact_id {
        return Err(invalid_publication(
            "Manifest artifact ID does not match its route",
        ));
    }
    let digest = format!("sha256:{}", digest_hex(digest(&SHA256, bytes).as_ref()));
    if let Some(existing) = run.publication_manifests.get(&artifact_id) {
        if existing.digest != digest || existing.canonical_bytes != bytes {
            return Err(publication_conflict(
                "Artifact ID was already used for different bytes",
            ));
        }
    } else {
        run.publication_manifests.insert(
            artifact_id.clone(),
            SimPublicationManifest {
                artifact,
                canonical_bytes: bytes.to_vec(),
                digest: digest.clone(),
            },
        );
    }
    let run_id = RunId::parse(&run.run_id).map_err(|_| invalid_publication("Run ID is invalid"))?;
    Ok(json!({
        "artifactId": artifact_id,
        "runId": run_id,
        "artifactDigest": digest,
        "size": bytes.len(),
        "expiresAt": null
    }))
}

fn validate_publication_artifact(
    run: &SimRun,
    artifact: &PublicationArtifact,
) -> Result<(), ApiFailure> {
    let policy = run
        .publication_policy
        .as_ref()
        .ok_or_else(|| publication_conflict("Repository is not approved for publication"))?;
    let request = run
        .request
        .as_ref()
        .ok_or_else(|| publication_conflict("Canonical run request is unavailable"))?;
    if artifact.contract_version != "1"
        || artifact.artifact_id.get_version_num() != 7
        || artifact.run_id.to_string() != run.run_id
        || request.task_mode != TaskMode::Patch
        || request.repo_url.as_str() != policy.repository_url
        || request.git_ref != policy.base_ref
        || artifact.base_ref != policy.base_ref
        || artifact.base_sha != policy.base_sha
        || !repository_matches_url(&artifact.repository, &policy.repository_url)
        || request_publish_mode(request).is_some_and(|mode| !policy.allowed_modes.contains(mode))
        || artifact.files.is_empty()
        || artifact.files.len() > 100
        || artifact.file_count != artifact.files.len()
    {
        return Err(publication_conflict(
            "Manifest does not match the canonical run and publication policy",
        ));
    }
    let mut total_bytes = 0_usize;
    let mut seen_paths = HashSet::new();
    for file in &artifact.files {
        if file.path.is_empty() || !seen_paths.insert(file.path.to_lowercase()) {
            return Err(invalid_publication(
                "Manifest contains an invalid or duplicate path",
            ));
        }
        if request
            .changed_files_allowlist
            .as_deref()
            .is_some_and(|patterns| {
                !patterns
                    .iter()
                    .any(|pattern| glob_matches(pattern, &file.path))
            })
        {
            return Err(publication_conflict(
                "Manifest contains a path outside the canonical run allowlist",
            ));
        }
        let file_shape_valid = match file.operation.as_str() {
            "add" => file.base_blob_sha.is_none() && file.content.is_some(),
            "modify" => file.base_blob_sha.is_some() && file.content.is_some(),
            "delete" => file.base_blob_sha.is_some() && file.content.is_none(),
            _ => false,
        };
        if !file_shape_valid
            || file
                .base_blob_sha
                .as_ref()
                .is_some_and(|sha| !valid_git_sha(sha))
        {
            return Err(invalid_publication(
                "Manifest file change is not a Kirisame v1 operation",
            ));
        }
        if let Some(content) = &file.content {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(&content.data)
                .map_err(|_| invalid_publication("Manifest content is not valid base64"))?;
            if content.media_type != "text/plain; charset=utf-8"
                || content.encoding != "base64"
                || decoded.len() != content.byte_length
                || content.byte_length > 1_048_576
                || digest_hex(digest(&SHA256, &decoded).as_ref()) != content.sha256
            {
                return Err(invalid_publication(
                    "Manifest content metadata is inconsistent",
                ));
            }
            total_bytes = total_bytes.saturating_add(content.byte_length);
        }
    }
    if total_bytes != artifact.total_bytes || total_bytes > 5 * 1_048_576 {
        return Err(invalid_publication(
            "Manifest total byte count is inconsistent",
        ));
    }
    Ok(())
}

fn accept_publication_intent(
    run: &mut SimRun,
    headers: &HeaderMap,
    body: &Value,
    now_ms: i64,
) -> Result<Value, ApiFailure> {
    strict_body(
        body,
        &[
            "contractVersion",
            "artifactId",
            "artifactDigest",
            "mode",
            "title",
            "body",
        ],
        &["contractVersion", "artifactId", "artifactDigest", "mode"],
    )?;
    require_version(body)?;
    let artifact_id = required_uuid(body, "artifactId")?.to_owned();
    let digest_value = required_string(body, "artifactDigest")?.to_owned();
    if !valid_artifact_digest(&digest_value) {
        return Err(invalid_publication("Artifact digest is invalid"));
    }
    let mode = required_string(body, "mode")?;
    if !matches!(mode, "pr" | "branch") {
        return Err(invalid_publication("Publication mode is invalid"));
    }
    let title = body.get("title").and_then(Value::as_str);
    let description = body.get("body").and_then(Value::as_str);
    let fields_valid = match mode {
        "pr" => {
            title.is_some_and(|title| {
                !title.trim().is_empty()
                    && title.len() <= 200
                    && !title.chars().any(char::is_control)
            }) && description.is_some_and(|description| {
                description.len() <= 10_000 && !description.chars().any(char::is_control)
            })
        }
        "branch" => title.is_none() && description.is_none(),
        _ => false,
    };
    if !fields_valid {
        return Err(invalid_publication(
            "Publication metadata is invalid for its mode",
        ));
    }
    let (worker_id, claim_callback_id) = ensure_active_publication_claim(run, headers, now_ms)?;
    let policy = run
        .publication_policy
        .as_ref()
        .ok_or_else(|| publication_conflict("Repository is not approved for publication"))?;
    let request = run
        .request
        .as_ref()
        .ok_or_else(|| publication_conflict("Canonical run request is unavailable"))?;
    if request.task_mode != TaskMode::Patch
        || request.repo_url.as_str() != policy.repository_url
        || request.git_ref != policy.base_ref
        || request_publish_mode(request) != Some(mode)
        || !policy.allowed_modes.contains(mode)
    {
        return Err(publication_conflict(
            "Publication intent does not match the canonical run and policy",
        ));
    }
    let manifest = run
        .publication_manifests
        .get(&artifact_id)
        .ok_or_else(|| publication_conflict("Publication manifest has not been uploaded"))?;
    if manifest.digest != digest_value
        || manifest.artifact.run_id.to_string() != run.run_id
        || manifest.artifact.base_ref != policy.base_ref
        || manifest.artifact.base_sha != policy.base_sha
    {
        return Err(publication_conflict(
            "Publication intent does not match its uploaded manifest",
        ));
    }
    let evidence = run.validation_evidence.get(&artifact_id).ok_or_else(|| {
        publication_conflict("Trusted publication validation evidence is missing")
    })?;
    let callback = run.callbacks.get(&evidence.event_id);
    if evidence.worker_id != worker_id
        || evidence.claim_callback_id != claim_callback_id
        || evidence.artifact_id != artifact_id
        || evidence.artifact_digest != digest_value
        || evidence.base_ref != manifest.artifact.base_ref
        || evidence.base_sha != manifest.artifact.base_sha
        || callback
            .is_none_or(|event| event.operation != "events" || event.kind != "validation.completed")
    {
        return Err(publication_conflict(
            "Trusted validation evidence does not match the current claim and manifest",
        ));
    }
    let run_id = RunId::parse(&run.run_id).map_err(|_| invalid_publication("Run ID is invalid"))?;
    if let Some(existing) = &run.publication_intent {
        if existing.request != *body {
            return Err(publication_conflict(
                "A different publication intent already exists",
            ));
        }
        return Ok(publication_intent_receipt(
            existing.publication_id,
            run_id,
            existing.state,
            mode,
            &existing.artifact_digest,
        ));
    }
    let publication_id = Uuid::now_v7();
    let intent = SimPublicationIntent {
        publication_id,
        state: "authorized",
        request: body.clone(),
        artifact_digest: digest_value.clone(),
        base_sha: manifest.artifact.base_sha.clone(),
    };
    let receipt = publication_intent_receipt(
        publication_id,
        run_id,
        intent.state,
        mode,
        &intent.artifact_digest,
    );
    run.publication_intent = Some(intent);
    Ok(receipt)
}

fn publication_intent_receipt(
    publication_id: Uuid,
    run_id: RunId,
    state: &str,
    mode: &str,
    digest: &str,
) -> Value {
    json!({
        "publicationId": publication_id,
        "runId": run_id,
        "state": state,
        "mode": mode,
        "artifactDigest": digest
    })
}

fn ensure_active_publication_claim(
    run: &SimRun,
    headers: &HeaderMap,
    now_ms: i64,
) -> Result<(String, String), ApiFailure> {
    if run.status != SoyuzRunStatus::Running || claim_expired(run, now_ms) {
        return Err(publication_conflict("Run is not active for publication"));
    }
    let worker_id = headers
        .get("x-soyuz-worker-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid_publication("Worker ID claim header is required"))?;
    let claim_callback_id = headers
        .get("x-soyuz-claim-callback-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid_publication("Claim callback header is required"))?;
    Uuid::parse_str(claim_callback_id)
        .map_err(|_| invalid_publication("Claim callback ID must be a UUID"))?;
    if run.worker_id.as_deref() != Some(worker_id) {
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "WORKER_MISMATCH",
            "Worker does not own this run",
        ));
    }
    if run.claim_callback_id.as_deref() != Some(claim_callback_id) {
        return Err(stale_claim());
    }
    Ok((worker_id.to_owned(), claim_callback_id.to_owned()))
}

fn request_publish_mode(request: &SoyuzRunRequest) -> Option<&'static str> {
    match request.publish_mode {
        PublishMode::Pr => Some("pr"),
        PublishMode::Branch => Some("branch"),
        PublishMode::Auto | PublishMode::None => None,
    }
}

fn repository_matches_url(repository: &fossil_publication::RepositoryName, value: &str) -> bool {
    let Ok(url) = Url::parse(value) else {
        return false;
    };
    let Some(segments) = url.path_segments() else {
        return false;
    };
    let segments = segments
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    segments.len() == 2
        && segments[0].eq_ignore_ascii_case(&repository.owner)
        && segments[1]
            .strip_suffix(".git")
            .unwrap_or(segments[1])
            .eq_ignore_ascii_case(&repository.name)
}

// Keep the simulator's test-only acceptance check aligned with the path
// matching semantics used by fossil-publication's canonical builder.
fn glob_matches(pattern: &str, path: &str) -> bool {
    fn match_at(
        pattern: &[char],
        path: &[char],
        pattern_index: usize,
        path_index: usize,
        memo: &mut HashMap<(usize, usize), bool>,
    ) -> bool {
        if let Some(result) = memo.get(&(pattern_index, path_index)) {
            return *result;
        }
        let result = if pattern_index == pattern.len() {
            path_index == path.len()
        } else if pattern[pattern_index] == '*' {
            let double_star = pattern.get(pattern_index + 1) == Some(&'*');
            let after_stars = pattern_index + if double_star { 2 } else { 1 };
            if double_star && pattern.get(after_stars) == Some(&'/') {
                match_at(pattern, path, after_stars + 1, path_index, memo)
                    || (path_index..path.len()).any(|index| {
                        path[index] == '/'
                            && match_at(pattern, path, after_stars + 1, index + 1, memo)
                    })
            } else if double_star {
                (path_index..=path.len())
                    .any(|index| match_at(pattern, path, after_stars, index, memo))
            } else {
                match_at(pattern, path, after_stars, path_index, memo)
                    || (path_index < path.len()
                        && path[path_index] != '/'
                        && match_at(pattern, path, pattern_index, path_index + 1, memo))
            }
        } else if pattern[pattern_index] == '?' {
            path.get(path_index).is_some_and(|character| {
                *character != '/'
                    && match_at(pattern, path, pattern_index + 1, path_index + 1, memo)
            })
        } else {
            path.get(path_index).is_some_and(|character| {
                *character == pattern[pattern_index]
                    && match_at(pattern, path, pattern_index + 1, path_index + 1, memo)
            })
        };
        memo.insert((pattern_index, path_index), result);
        result
    }
    match_at(
        &pattern.chars().collect::<Vec<_>>(),
        &path.chars().collect::<Vec<_>>(),
        0,
        0,
        &mut HashMap::new(),
    )
}

fn valid_artifact_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    })
}

fn valid_git_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn digest_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn invalid_publication(message: &'static str) -> ApiFailure {
    ApiFailure::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "INVALID_PUBLICATION",
        message,
    )
}

fn publication_conflict(message: &'static str) -> ApiFailure {
    ApiFailure::new(StatusCode::CONFLICT, "PUBLICATION_NOT_ELIGIBLE", message)
}

async fn post_operation(
    shared: Arc<Mutex<SimulatorState>>,
    token: Arc<str>,
    run_id: String,
    operation: &'static str,
    headers: HeaderMap,
    body: Value,
) -> SimResponse {
    if !authorized(&headers, &token) {
        return error(
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "Worker token rejected",
        );
    }
    let mut state = shared.lock().await;
    let now_ms = state.now_ms;
    let data = {
        let Some(run) = state.runs.get_mut(&run_id) else {
            return error(StatusCode::NOT_FOUND, "RUN_NOT_FOUND", "Run was not found");
        };
        *run.request_counts.entry(operation.to_owned()).or_default() += 1;
        let result = match operation {
            "claim" => apply_claim(run, &body, now_ms),
            "started" => apply_started(run, &body, now_ms),
            "events" => apply_event(run, &body, now_ms),
            "completed" => apply_terminal(run, &body, now_ms, "completed"),
            "failed" => apply_terminal(run, &body, now_ms, "failed"),
            "cancelled" => apply_terminal(run, &body, now_ms, "cancelled"),
            _ => unreachable!("routes name supported operations"),
        };
        let data = match result {
            Ok(data) => data,
            Err(failure) => return failure.response(),
        };
        run.updated_at = format_time(now_ms);
        data
    };
    if operation == "started" && state.cancel_after_started.remove(&run_id) {
        let run = state.runs.get_mut(&run_id).expect("run was checked above");
        run.status = SoyuzRunStatus::CancelRequested;
        run.cancel_requested_at = Some(format_time(now_ms));
    }
    if state
        .fail_after_commit
        .remove(&(run_id.clone(), operation.to_owned()))
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "CALLBACK_UNAVAILABLE",
            "Soyuz committed the operation but its response was lost.",
        );
    }
    let pause = if operation == "events" {
        state.pause_event_response.remove(&run_id)
    } else {
        None
    };
    drop(state);
    if let Some(pause) = pause {
        pause.committed.notify_one();
        pause.resume.notified().await;
    }
    if operation == "events" {
        success_with_status(StatusCode::ACCEPTED, data)
    } else {
        success(data)
    }
}

fn apply_claim(run: &mut SimRun, body: &Value, now_ms: i64) -> Result<Value, ApiFailure> {
    strict_body(
        body,
        &["contractVersion", "callbackId", "workerId", "leaseSeconds"],
        &["contractVersion", "callbackId", "workerId"],
    )?;
    require_version(body)?;
    let callback_id = required_uuid(body, "callbackId")?;
    let worker_id = required_string(body, "workerId")?;
    let lease_seconds = match body.get("leaseSeconds") {
        None => DEFAULT_LEASE_SECONDS,
        Some(Value::Number(value)) => value
            .as_u64()
            .ok_or_else(|| invalid_callback("Claim lease must be an integer"))?,
        Some(_) => return Err(invalid_callback("Claim lease must be an integer")),
    };
    if !(30..=300).contains(&lease_seconds) {
        return Err(ApiFailure::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "INVALID_WORKER_CALLBACK",
            "Claim lease is outside the contract range",
        ));
    }
    let fingerprint = RecordedCallback {
        operation: "claim".to_owned(),
        kind: "run.claimed".to_owned(),
        worker_id: worker_id.to_owned(),
        stage: None,
        payload: json!({ "leaseSeconds": lease_seconds }),
    };
    if let Some(previous) = run.callbacks.get(callback_id) {
        if !previous.matches(&fingerprint) {
            return Err(callback_id_reused());
        }
        if run.claim_callback_id.as_deref() != Some(callback_id) {
            return Err(stale_claim());
        }
        return Ok(run.canonical_json());
    }
    if matches!(
        run.status,
        SoyuzRunStatus::Claimed | SoyuzRunStatus::Running
    ) {
        if run.worker_id.as_deref() == Some(worker_id) {
            return Err(stale_claim());
        }
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "RUN_CLAIMED",
            "Another worker already owns this run",
        ));
    }
    if run.status != SoyuzRunStatus::Queued {
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "INVALID_STATE_TRANSITION",
            "Run is not queued",
        ));
    }
    let expiry = now_ms.saturating_add((lease_seconds as i64).saturating_mul(1_000));
    run.status = SoyuzRunStatus::Claimed;
    run.worker_id = Some(worker_id.to_owned());
    run.claim_callback_id = Some(callback_id.to_owned());
    run.claim_expires_at = Some(format_time(expiry));
    run.callbacks.insert(callback_id.to_owned(), fingerprint);
    Ok(run.canonical_json())
}

fn apply_started(run: &mut SimRun, body: &Value, now_ms: i64) -> Result<Value, ApiFailure> {
    strict_body(
        body,
        &[
            "contractVersion",
            "callbackId",
            "workerId",
            "claimCallbackId",
            "startedAt",
            "stage",
        ],
        &[
            "contractVersion",
            "callbackId",
            "workerId",
            "claimCallbackId",
        ],
    )?;
    require_version(body)?;
    let callback_id = required_uuid(body, "callbackId")?;
    let worker_id = required_string(body, "workerId")?;
    let claim_id = required_uuid(body, "claimCallbackId")?;
    validate_optional_timestamp(body, "startedAt")?;
    validate_label(body, "stage", 120)?;
    ensure_owner_and_fence(run, worker_id, Some(claim_id))?;
    let stage = optional_string(body, "stage").map(str::to_owned);
    let fingerprint = RecordedCallback {
        operation: "started".to_owned(),
        kind: "run.started".to_owned(),
        worker_id: worker_id.to_owned(),
        stage: stage.clone(),
        payload: json!({ "status": "running" }),
    };
    if let Some(previous) = run.callbacks.get(callback_id) {
        if !previous.matches(&fingerprint) {
            return Err(callback_id_reused());
        }
        return Ok(run.canonical_json());
    }
    if run.status == SoyuzRunStatus::Running {
        return Ok(run.canonical_json());
    }
    if run.status == SoyuzRunStatus::Cancelled {
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "RUN_CANCELLED",
            "Run was cancelled before it started",
        ));
    }
    if run.status != SoyuzRunStatus::Claimed {
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "INVALID_STATE_TRANSITION",
            "Run cannot start from its current state",
        ));
    }
    if claim_expired(run, now_ms) {
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "CLAIM_EXPIRED",
            "Worker claim expired before start",
        ));
    }
    run.status = SoyuzRunStatus::Running;
    run.claim_expires_at = None;
    run.stage = stage;
    run.operational_health = "healthy".to_owned();
    run.updated_at = format_time(now_ms);
    run.callbacks.insert(callback_id.to_owned(), fingerprint);
    Ok(run.canonical_json())
}

fn apply_event(run: &mut SimRun, body: &Value, now_ms: i64) -> Result<Value, ApiFailure> {
    strict_body(
        body,
        &[
            "contractVersion",
            "eventId",
            "workerId",
            "claimCallbackId",
            "type",
            "stage",
            "step",
            "timestamp",
            "payload",
        ],
        &["contractVersion", "eventId", "workerId", "type"],
    )?;
    require_version(body)?;
    let event_id = required_uuid(body, "eventId")?;
    let worker_id = required_string(body, "workerId")?;
    let event_type = required_string(body, "type")?;
    let stage = optional_string(body, "stage").map(str::to_owned);
    validate_optional_timestamp(body, "timestamp")?;
    validate_label(body, "stage", 120)?;
    validate_label(body, "step", 160)?;
    if ![
        "stage.changed",
        "step.changed",
        "progress.updated",
        "worker.heartbeat",
        "validation.completed",
        "publish.completed",
        "artifacts.uploaded",
    ]
    .contains(&event_type)
    {
        return Err(invalid_callback("Unknown worker event type"));
    }
    let payload = body.get("payload").cloned().unwrap_or_else(|| json!({}));
    if serde_json::to_vec(&payload).unwrap_or_default().len() > MAX_EVENT_BYTES {
        return Err(invalid_callback("Worker event payload exceeds 12 KB"));
    }
    if event_type == "stage.changed" && stage.is_none() {
        return Err(invalid_callback("stage is required for stage.changed"));
    }
    if event_type == "step.changed" && optional_string(body, "step").is_none() {
        return Err(invalid_callback("step is required for step.changed"));
    }
    let claim_id = optional_string(body, "claimCallbackId");
    ensure_owner_and_fence(run, worker_id, claim_id)?;
    let fingerprint = RecordedCallback {
        operation: "events".to_owned(),
        kind: event_type.to_owned(),
        worker_id: worker_id.to_owned(),
        stage: stage.clone(),
        payload: payload.clone(),
    };
    if let Some(previous) = run.callbacks.get(event_id) {
        if !previous.matches(&fingerprint) {
            return Err(callback_id_reused());
        }
        return Ok(json!({ "eventId": event_id, "type": event_type }));
    }
    if !matches!(
        run.status,
        SoyuzRunStatus::Running | SoyuzRunStatus::CancelRequested
    ) {
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "RUN_NOT_ACTIVE",
            "Run no longer accepts operational events",
        ));
    }
    if event_type == "stage.changed" {
        run.stage = stage.clone();
    }
    if event_type == "worker.heartbeat" {
        let unhealthy = payload.get("executionActive").and_then(Value::as_bool) == Some(false)
            || payload.get("hostHealthy").and_then(Value::as_bool) == Some(false);
        run.operational_health = if unhealthy {
            "suspect_stalled"
        } else {
            "healthy"
        }
        .to_owned();
        run.last_heartbeat_at = Some(format_time(now_ms));
    }
    run.callbacks.insert(event_id.to_owned(), fingerprint);
    if event_type == "validation.completed"
        && stage.as_deref() == Some("validation")
        && optional_string(body, "step") == Some("publication_manifest")
        && let Some(claim_id) = claim_id
    {
        record_publication_evidence(run, event_id, worker_id, claim_id, &payload);
    }
    Ok(json!({ "eventId": event_id, "type": event_type }))
}

fn record_publication_evidence(
    run: &mut SimRun,
    event_id: &str,
    worker_id: &str,
    claim_callback_id: &str,
    payload: &Value,
) {
    let Some(evidence) = payload
        .get("publicationEvidence")
        .and_then(Value::as_object)
    else {
        return;
    };
    const REQUIRED: [&str; 8] = [
        "evidenceVersion",
        "outcome",
        "artifactId",
        "artifactDigest",
        "runId",
        "repository",
        "baseRef",
        "baseSha",
    ];
    if evidence.len() != REQUIRED.len()
        || REQUIRED.iter().any(|field| !evidence.contains_key(*field))
    {
        return;
    }
    if evidence.get("evidenceVersion").and_then(Value::as_str) != Some("1")
        || evidence.get("outcome").and_then(Value::as_str) != Some("passed")
        || evidence.get("runId").and_then(Value::as_str) != Some(run.run_id.as_str())
    {
        return;
    }
    let Some(artifact_id) = evidence.get("artifactId").and_then(Value::as_str) else {
        return;
    };
    let Some(manifest) = run.publication_manifests.get(artifact_id) else {
        return;
    };
    let Some(policy) = run.publication_policy.as_ref() else {
        return;
    };
    let digest_value = evidence.get("artifactDigest").and_then(Value::as_str);
    let base_ref = evidence.get("baseRef").and_then(Value::as_str);
    let base_sha = evidence.get("baseSha").and_then(Value::as_str);
    let repository = serde_json::to_value(&manifest.artifact.repository).ok();
    if digest_value != Some(manifest.digest.as_str())
        || base_ref != Some(manifest.artifact.base_ref.as_str())
        || base_sha != Some(manifest.artifact.base_sha.as_str())
        || base_sha != Some(policy.base_sha.as_str())
        || evidence.get("repository") != repository.as_ref()
        || manifest.artifact.run_id.to_string() != run.run_id
        || run.worker_id.as_deref() != Some(worker_id)
        || run.claim_callback_id.as_deref() != Some(claim_callback_id)
    {
        return;
    }
    run.validation_evidence
        .entry(artifact_id.to_owned())
        .or_insert_with(|| SimPublicationEvidence {
            event_id: event_id.to_owned(),
            worker_id: worker_id.to_owned(),
            claim_callback_id: claim_callback_id.to_owned(),
            artifact_id: artifact_id.to_owned(),
            artifact_digest: manifest.digest.clone(),
            base_ref: manifest.artifact.base_ref.clone(),
            base_sha: manifest.artifact.base_sha.clone(),
        });
}

fn apply_terminal(
    run: &mut SimRun,
    body: &Value,
    now_ms: i64,
    terminal: &str,
) -> Result<Value, ApiFailure> {
    let (allowed, required): (&[&str], &[&str]) = match terminal {
        "completed" => (
            &[
                "contractVersion",
                "callbackId",
                "workerId",
                "claimCallbackId",
                "completedAt",
                "exitCode",
                "summary",
                "publishedUrl",
                "changedFileCount",
                "outcomeSummary",
            ],
            &["contractVersion", "callbackId", "workerId"],
        ),
        "failed" => (
            &[
                "contractVersion",
                "callbackId",
                "workerId",
                "claimCallbackId",
                "completedAt",
                "exitCode",
                "failureClass",
                "failureMessage",
                "summary",
                "publishedUrl",
                "changedFileCount",
                "outcomeSummary",
            ],
            &[
                "contractVersion",
                "callbackId",
                "workerId",
                "failureClass",
                "failureMessage",
            ],
        ),
        "cancelled" => (
            &[
                "contractVersion",
                "callbackId",
                "workerId",
                "claimCallbackId",
                "completedAt",
                "exitCode",
                "reason",
                "summary",
                "publishedUrl",
                "changedFileCount",
                "outcomeSummary",
            ],
            &["contractVersion", "callbackId", "workerId"],
        ),
        _ => unreachable!(),
    };
    strict_body(body, allowed, required)?;
    require_version(body)?;
    let callback_id = required_uuid(body, "callbackId")?;
    let worker_id = required_string(body, "workerId")?;
    let claim_id = optional_string(body, "claimCallbackId");
    ensure_owner_and_fence(run, worker_id, claim_id)?;
    if !matches!(
        run.status,
        SoyuzRunStatus::Claimed
            | SoyuzRunStatus::Running
            | SoyuzRunStatus::CancelRequested
            | SoyuzRunStatus::Completed
            | SoyuzRunStatus::Failed
            | SoyuzRunStatus::Cancelled
    ) {
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "INVALID_STATE_TRANSITION",
            "Worker does not own an active run",
        ));
    }
    if run.status == SoyuzRunStatus::Claimed && claim_expired(run, now_ms) {
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "CLAIM_EXPIRED",
            "Worker claim expired before terminal callback",
        ));
    }
    let payload = match terminal {
        "completed" => terminal_result(body),
        "failed" => {
            let mut payload = Map::new();
            payload.insert("failureClass".to_owned(), body["failureClass"].clone());
            payload.insert("failureMessage".to_owned(), body["failureMessage"].clone());
            if let Some(exit_code) = body.get("exitCode") {
                payload.insert("exitCode".to_owned(), exit_code.clone());
            }
            payload.extend(terminal_result(body));
            payload
        }
        "cancelled" => {
            let mut payload = Map::new();
            if let Some(reason) = body.get("reason") {
                if !reason.as_str().is_some_and(|value| value.len() <= 2_000) {
                    return Err(invalid_callback(
                        "Cancellation reason exceeds 2,000 characters",
                    ));
                }
                payload.insert("reason".to_owned(), reason.clone());
            }
            if let Some(exit_code) = body.get("exitCode") {
                payload.insert("exitCode".to_owned(), exit_code.clone());
            }
            payload.extend(terminal_result(body));
            payload
        }
        _ => unreachable!(),
    };
    let fingerprint = RecordedCallback {
        operation: terminal.to_owned(),
        kind: format!("run.{terminal}"),
        worker_id: worker_id.to_owned(),
        stage: None,
        payload: Value::Object(payload),
    };
    if let Some(previous) = run.callbacks.get(callback_id) {
        if !previous.matches(&fingerprint) {
            return Err(callback_id_reused());
        }
        return Ok(run.canonical_json());
    }
    let expected_status = match terminal {
        "completed" => SoyuzRunStatus::Completed,
        "failed" => SoyuzRunStatus::Failed,
        "cancelled" => SoyuzRunStatus::Cancelled,
        _ => unreachable!(),
    };
    if matches!(
        run.status,
        SoyuzRunStatus::Completed | SoyuzRunStatus::Failed | SoyuzRunStatus::Cancelled
    ) {
        if run.status == expected_status {
            return Ok(run.canonical_json());
        }
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "INVALID_STATE_TRANSITION",
            "Run already has a different terminal outcome",
        ));
    }
    if terminal == "completed"
        && !matches!(
            run.status,
            SoyuzRunStatus::Running | SoyuzRunStatus::CancelRequested
        )
    {
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "INVALID_STATE_TRANSITION",
            "Completion requires a running run",
        ));
    }
    run.status = expected_status;
    run.claim_expires_at = None;
    run.callbacks.insert(callback_id.to_owned(), fingerprint);
    Ok(run.canonical_json())
}

fn terminal_result(body: &Value) -> Map<String, Value> {
    let mut result = Map::new();
    for key in [
        "summary",
        "publishedUrl",
        "changedFileCount",
        "outcomeSummary",
    ] {
        if let Some(value) = body.get(key) {
            result.insert(key.to_owned(), value.clone());
        }
    }
    result
}

fn ensure_owner_and_fence(
    run: &SimRun,
    worker_id: &str,
    claim_id: Option<&str>,
) -> Result<(), ApiFailure> {
    if run.worker_id.as_deref() != Some(worker_id) {
        return Err(ApiFailure::new(
            StatusCode::CONFLICT,
            "WORKER_MISMATCH",
            "Worker does not own this run",
        ));
    }
    if claim_id.is_some_and(|claim_id| run.claim_callback_id.as_deref() != Some(claim_id)) {
        return Err(stale_claim());
    }
    Ok(())
}

fn claim_expired(run: &SimRun, now_ms: i64) -> bool {
    run.claim_expires_at
        .as_deref()
        .and_then(parse_time)
        .is_some_and(|expires_at| expires_at <= now_ms)
}

fn strict_body(body: &Value, allowed: &[&str], required: &[&str]) -> Result<(), ApiFailure> {
    let Some(object) = body.as_object() else {
        return Err(invalid_callback("Worker callback must be a JSON object"));
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str()))
        || required.iter().any(|key| !object.contains_key(*key))
    {
        return Err(invalid_callback(
            "Worker callback fields do not match contract v1",
        ));
    }
    Ok(())
}

fn require_version(body: &Value) -> Result<(), ApiFailure> {
    if body.get("contractVersion").and_then(Value::as_str) == Some("1") {
        Ok(())
    } else {
        Err(invalid_callback(
            "Unsupported worker callback contract version",
        ))
    }
}

fn required_string<'a>(body: &'a Value, field: &str) -> Result<&'a str, ApiFailure> {
    body.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid_callback("Worker callback is missing a required string"))
}

fn required_uuid<'a>(body: &'a Value, field: &str) -> Result<&'a str, ApiFailure> {
    let value = required_string(body, field)?;
    Uuid::parse_str(value)
        .map(|_| value)
        .map_err(|_| invalid_callback("Worker callback identifier must be a UUID"))
}

fn optional_string<'a>(body: &'a Value, field: &str) -> Option<&'a str> {
    body.get(field).and_then(Value::as_str)
}

fn validate_optional_timestamp(body: &Value, field: &str) -> Result<(), ApiFailure> {
    if let Some(value) = body.get(field) {
        let Some(value) = value.as_str() else {
            return Err(invalid_callback(
                "Worker callback timestamp must be a string",
            ));
        };
        OffsetDateTime::parse(value, &Rfc3339)
            .map_err(|_| invalid_callback("Worker callback timestamp must be RFC 3339"))?;
    }
    Ok(())
}

fn validate_label(body: &Value, field: &str, max_bytes: usize) -> Result<(), ApiFailure> {
    if let Some(value) = body.get(field) {
        let Some(value) = value.as_str() else {
            return Err(invalid_callback("Worker callback label must be a string"));
        };
        if value.is_empty() || value.len() > max_bytes || value.chars().any(char::is_control) {
            return Err(invalid_callback(
                "Worker callback label is outside the contract bounds",
            ));
        }
    }
    Ok(())
}

fn authorized(headers: &HeaderMap, token: &str) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.strip_prefix("Bearer ") == Some(token))
}

fn success(data: Value) -> SimResponse {
    success_with_status(StatusCode::OK, data)
}

fn success_with_status(status: StatusCode, data: Value) -> SimResponse {
    (
        status,
        Json(json!({ "data": data, "requestId": Uuid::new_v4().to_string() })),
    )
}

fn error(status: StatusCode, code: &str, message: &str) -> SimResponse {
    (
        status,
        Json(json!({
            "error": {
                "code": code,
                "message": message,
                "requestId": Uuid::new_v4().to_string(),
            }
        })),
    )
}

#[derive(Debug)]
struct ApiFailure {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
}

impl ApiFailure {
    fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
        }
    }

    fn response(self) -> SimResponse {
        error(self.status, self.code, self.message)
    }
}

fn invalid_callback(message: &'static str) -> ApiFailure {
    ApiFailure::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "INVALID_WORKER_CALLBACK",
        message,
    )
}

fn stale_claim() -> ApiFailure {
    ApiFailure::new(
        StatusCode::CONFLICT,
        "STALE_CLAIM",
        "Worker claim was superseded by a newer execution attempt",
    )
}

fn callback_id_reused() -> ApiFailure {
    ApiFailure::new(
        StatusCode::CONFLICT,
        "CALLBACK_ID_REUSED",
        "callbackId was already used for a different callback",
    )
}

fn format_time(unix_ms: i64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(unix_ms) * 1_000_000)
        .expect("simulator time is representable")
        .format(&Rfc3339)
        .expect("timestamp formatting is infallible")
}

fn parse_time(timestamp: &str) -> Option<i64> {
    OffsetDateTime::parse(timestamp, &Rfc3339)
        .ok()
        .and_then(|value| i64::try_from(value.unix_timestamp_nanos() / 1_000_000).ok())
}

#[cfg(test)]
mod tests {
    use super::{SimRun, claim_expired, format_time};

    #[test]
    fn claim_without_expiry_is_not_expired() {
        let mut run = SimRun::queued("run-1".to_owned(), "display-1".to_owned(), None, 0);

        assert!(!claim_expired(&run, 0));

        run.claim_expires_at = Some(format_time(1_000));
        assert!(claim_expired(&run, 1_000));
        assert!(!claim_expired(&run, 999));
    }
}
