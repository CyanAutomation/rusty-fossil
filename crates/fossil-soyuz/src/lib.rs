use async_trait::async_trait;
use fossil_core::contract::{ApiSuccess, ContractVersion, SoyuzRunStatus};
use fossil_core::ids::{ClaimCallbackId, DisplayId, EventId, RunId, WorkerId};
use fossil_core::queue::{QueueEnvelope, SoyuzRunRequest};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use ring::digest::{SHA256, digest};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::fmt;
use std::net::IpAddr;
use std::time::Duration;
use thiserror::Error;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use url::Url;
use uuid::Uuid;

const MAX_RESPONSE_BYTES: usize = 96 * 1024;
const MAX_EVENT_BYTES: usize = 12 * 1024;
const MAX_PUBLICATION_MANIFEST_UPLOAD_BYTES: usize = 9 * 1024 * 1024;

pub use fossil_core::contract::OperationalEventType;

#[derive(Clone)]
pub struct SoyuzClientConfig {
    origin: Url,
    worker_token: SecretString,
    request_timeout: Duration,
}

impl SoyuzClientConfig {
    pub fn new(
        origin: Url,
        worker_token: SecretString,
        request_timeout: Duration,
    ) -> Result<Self, SoyuzClientError> {
        let valid_scheme = origin.scheme() == "https"
            || (origin.scheme() == "http" && is_loopback_origin(&origin));
        if !valid_scheme
            || origin.host_str().is_none()
            || !origin.username().is_empty()
            || origin.password().is_some()
            || !matches!(origin.path(), "" | "/")
            || origin.query().is_some()
            || origin.fragment().is_some()
        {
            return Err(SoyuzClientError::InvalidConfiguration);
        }
        if worker_token.expose_secret().trim().is_empty()
            || worker_token.expose_secret().len() > 4096
            || worker_token
                .expose_secret()
                .chars()
                .any(char::is_whitespace)
            || !(Duration::from_millis(100)..=Duration::from_secs(300)).contains(&request_timeout)
        {
            return Err(SoyuzClientError::InvalidConfiguration);
        }
        Ok(Self {
            origin,
            worker_token,
            request_timeout,
        })
    }
}

impl fmt::Debug for SoyuzClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SoyuzClientConfig")
            .field("origin", &self.origin)
            .field("worker_token", &"[REDACTED]")
            .field("request_timeout", &self.request_timeout)
            .finish()
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SoyuzClientError {
    #[error("Soyuz client configuration is invalid")]
    InvalidConfiguration,
    #[error("request contains invalid or oversized data")]
    InvalidRequest,
    #[error("Soyuz request timed out")]
    Timeout,
    #[error("Soyuz network request failed")]
    Network,
    #[error("Soyuz authentication was rejected")]
    Unauthorized,
    #[error("Soyuz worker token is not authorized for this operation")]
    Forbidden,
    #[error("Soyuz run was not found")]
    NotFound,
    #[error("Soyuz rejected a stale claim fencing identity")]
    StaleClaim,
    #[error("Soyuz rejected a conflicting lifecycle operation")]
    Conflict,
    #[error("Soyuz rate limited the worker")]
    RateLimited,
    #[error("Soyuz is unavailable")]
    Unavailable,
    #[error("Soyuz returned an HTTP error ({status}, code {code})")]
    Remote { status: u16, code: String },
    #[error("Soyuz returned an invalid or oversized response")]
    Protocol,
}

impl SoyuzClientError {
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Timeout | Self::Network | Self::RateLimited | Self::Unavailable
        )
    }
}

#[derive(Debug, Clone)]
enum Auth {
    Legacy(SecretString),
    Fleet(std::sync::Arc<fleet::Identity>),
}
#[derive(Debug, Clone)]
pub struct SoyuzClient {
    client: Client,
    origin: Url,
    auth: Auth,
}

impl SoyuzClient {
    pub fn new(config: SoyuzClientConfig) -> Result<Self, SoyuzClientError> {
        let client = Client::builder()
            .timeout(config.request_timeout)
            .build()
            .map_err(|_| SoyuzClientError::InvalidConfiguration)?;
        Ok(Self {
            client,
            origin: config.origin,
            auth: Auth::Legacy(config.worker_token),
        })
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let origin = self.origin.as_str().trim_end_matches('/');
        self.client
            .request(method, format!("{origin}{path}"))
            .header(reqwest::header::ACCEPT, "application/json")
    }

    fn fenced_request(
        &self,
        method: Method,
        path: &str,
        worker_id: &WorkerId,
        claim_callback_id: ClaimCallbackId,
    ) -> RequestBuilder {
        self.request(method, path)
            .header("X-Soyuz-Worker-Id", worker_id.as_str())
            .header("X-Soyuz-Claim-Callback-Id", claim_callback_id.to_string())
    }

    async fn send<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
    ) -> Result<(T, String), SoyuzClientError> {
        let response = self.execute_signed(request).await?;
        let status = response.status();
        let body = read_limited_body(response).await?;
        if !status.is_success() {
            return Err(classify_response_error(status, &body));
        }
        let envelope: ApiSuccess<T> =
            serde_json::from_slice(&body).map_err(|_| SoyuzClientError::Protocol)?;
        Ok((envelope.data, envelope.request_id))
    }

    async fn execute_signed(&self, request: RequestBuilder) -> Result<Response, SoyuzClientError> {
        let mut request = request.build().map_err(classify_transport)?;
        match &self.auth {
            Auth::Legacy(token) => {
                let mut value = reqwest::header::HeaderValue::from_str(&format!(
                    "Bearer {}",
                    token.expose_secret()
                ))
                .map_err(|_| SoyuzClientError::InvalidConfiguration)?;
                value.set_sensitive(true);
                request
                    .headers_mut()
                    .insert(reqwest::header::AUTHORIZATION, value);
            }
            Auth::Fleet(id) => id.sign(&mut request)?,
        }
        let response = self
            .client
            .execute(request)
            .await
            .map_err(classify_transport)?;
        Ok(response)
    }

    fn run_path(run_id: RunId, suffix: &str) -> String {
        format!("/v1/worker/runs/{run_id}{suffix}")
    }

    async fn operation<B: Serialize>(
        &self,
        path: String,
        body: &B,
        worker_id: &WorkerId,
        claim_callback_id: Option<ClaimCallbackId>,
    ) -> Result<OperationReceipt, SoyuzClientError> {
        let request = match claim_callback_id {
            Some(claim) => self.fenced_request(Method::POST, &path, worker_id, claim),
            None => self.request(Method::POST, &path),
        }
        .json(body);
        let (_data, request_id): (Value, String) = self.send(request).await?;
        Ok(OperationReceipt { request_id })
    }

    async fn read_fenced_run(
        &self,
        run_id: RunId,
        worker_id: &WorkerId,
        claim_callback_id: ClaimCallbackId,
    ) -> Result<SoyuzRunRead, SoyuzClientError> {
        let request = self.fenced_request(
            Method::GET,
            &Self::run_path(run_id, ""),
            worker_id,
            claim_callback_id,
        );
        let (run, _): (SoyuzRunRead, String) = self.send(request).await?;
        if run.run_id != run_id {
            return Err(SoyuzClientError::Protocol);
        }
        Ok(run)
    }

    pub async fn reconcile_started(
        &self,
        run_id: RunId,
        callback_id: EventId,
        worker_id: WorkerId,
        claim_callback_id: ClaimCallbackId,
    ) -> Result<StartedAuthorization, SoyuzClientError> {
        let run = self
            .read_fenced_run(run_id, &worker_id, claim_callback_id)
            .await?;
        if run.status != SoyuzRunStatus::Running
            || run.cancellation_requested()
            || run.worker_id.as_ref() != Some(&worker_id)
            || run.claim_callback_id != Some(claim_callback_id)
        {
            return Err(SoyuzClientError::Conflict);
        }
        Ok(StartedAuthorization {
            run_id,
            callback_id,
            worker_id,
            claim_callback_id,
            source: StartAuthorizationSource::CanonicalStateReconciled,
        })
    }

    pub async fn reconcile_claim(
        &self,
        run_id: RunId,
        worker_id: WorkerId,
        callback_id: ClaimCallbackId,
    ) -> Result<ClaimAuthorization, SoyuzClientError> {
        let run = self
            .read_fenced_run(run_id, &worker_id, callback_id)
            .await?;
        if run.status != SoyuzRunStatus::Claimed
            || run.cancellation_requested()
            || run.worker_id.as_ref() != Some(&worker_id)
            || run.claim_callback_id != Some(callback_id)
        {
            return Err(SoyuzClientError::Conflict);
        }
        Ok(ClaimAuthorization {
            run_id,
            callback_id,
            worker_id,
            source: ClaimAuthorizationSource::CanonicalStateReconciled,
        })
    }

    /// Performs the final canonical-state check required before a future
    /// executor can open its local execution gate.
    pub async fn verify_execution_gate(
        &self,
        authorization: &StartedAuthorization,
    ) -> Result<ExecutionGateAuthorization, SoyuzClientError> {
        let run = self
            .read_fenced_run(
                authorization.run_id(),
                authorization.worker_id(),
                authorization.claim_callback_id(),
            )
            .await?;
        if run.status != SoyuzRunStatus::Running
            || run.cancellation_requested()
            || run.worker_id.as_ref() != Some(authorization.worker_id())
            || run.claim_callback_id != Some(authorization.claim_callback_id())
        {
            return Err(SoyuzClientError::Conflict);
        }
        Ok(ExecutionGateAuthorization {
            run_id: authorization.run_id(),
            start_callback_id: authorization.callback_id(),
            worker_id: authorization.worker_id().clone(),
            claim_callback_id: authorization.claim_callback_id(),
        })
    }

    /// Upload the exact canonical artifact object under the active Soyuz claim.
    /// Retries must reuse this artifact ID and the identical byte vector.
    pub async fn upload_publication_manifest(
        &self,
        run_id: RunId,
        worker_id: &WorkerId,
        claim_callback_id: ClaimCallbackId,
        artifact_id: Uuid,
        canonical_manifest: Vec<u8>,
    ) -> Result<PublicationManifestReceipt, SoyuzClientError> {
        if artifact_id.get_version_num() != 7
            || canonical_manifest.is_empty()
            || canonical_manifest.len() > MAX_PUBLICATION_MANIFEST_UPLOAD_BYTES
        {
            return Err(SoyuzClientError::InvalidRequest);
        }
        let expected_size = canonical_manifest.len();
        let path = Self::run_path(run_id, &format!("/publication-manifests/{artifact_id}"));
        let request = self
            .fenced_request(Method::PUT, &path, worker_id, claim_callback_id)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/json; charset=utf-8",
            )
            .body(canonical_manifest);
        let (receipt, _request_id): (PublicationManifestReceipt, String) =
            self.send(request).await?;
        if receipt.run_id != run_id
            || receipt.artifact_id != artifact_id
            || receipt.size != expected_size
            || receipt.artifact_digest.len() != "sha256:".len() + 64
            || !receipt
                .artifact_digest
                .strip_prefix("sha256:")
                .is_some_and(|digest| {
                    digest
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                })
        {
            return Err(SoyuzClientError::Protocol);
        }
        Ok(receipt)
    }

    /// Register an immutable claim-fenced publication intent in Soyuz.
    /// Kirisame publication itself is performed only by Soyuz.
    pub async fn register_publication_intent(
        &self,
        run_id: RunId,
        worker_id: &WorkerId,
        claim_callback_id: ClaimCallbackId,
        intent: PublicationIntentRequest,
    ) -> Result<PublicationIntentReceipt, SoyuzClientError> {
        intent.validate()?;
        let path = Self::run_path(run_id, "/publication-intents");
        let request = self
            .fenced_request(Method::POST, &path, worker_id, claim_callback_id)
            .json(&intent.body());
        let (receipt, _request_id): (PublicationIntentReceipt, String) = self.send(request).await?;
        if receipt.run_id != run_id
            || receipt.artifact_digest != intent.artifact_digest
            || receipt.mode != intent.mode
            || receipt.publication_id.get_version_num() != 7
        {
            return Err(SoyuzClientError::Protocol);
        }
        Ok(receipt)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PublicationMode {
    Branch,
    Pr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicationIntentRequest {
    pub artifact_id: Uuid,
    pub artifact_digest: String,
    pub mode: PublicationMode,
    pub title: Option<String>,
    pub body: Option<String>,
}

impl PublicationIntentRequest {
    fn validate(&self) -> Result<(), SoyuzClientError> {
        let valid_digest = self
            .artifact_digest
            .strip_prefix("sha256:")
            .is_some_and(|value| {
                value.len() == 64
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            });
        let valid_pr_fields = match self.mode {
            PublicationMode::Pr => {
                self.title.as_ref().is_some_and(|title| {
                    !title.trim().is_empty()
                        && title.len() <= 200
                        && !title.chars().any(char::is_control)
                }) && self
                    .body
                    .as_ref()
                    .is_some_and(|body| body.len() <= 10_000 && !body.chars().any(char::is_control))
            }
            PublicationMode::Branch => self.title.is_none() && self.body.is_none(),
        };
        if self.artifact_id.get_version_num() != 7 || !valid_digest || !valid_pr_fields {
            return Err(SoyuzClientError::InvalidRequest);
        }
        Ok(())
    }

    fn body(&self) -> PublicationIntentBody<'_> {
        PublicationIntentBody {
            contract_version: ContractVersion::V1,
            artifact_id: self.artifact_id,
            artifact_digest: &self.artifact_digest,
            mode: self.mode,
            title: self.title.as_deref(),
            body: self.body.as_deref(),
        }
    }
}

#[derive(Serialize)]
struct PublicationIntentBody<'a> {
    #[serde(rename = "contractVersion")]
    contract_version: ContractVersion,
    #[serde(rename = "artifactId")]
    artifact_id: Uuid,
    #[serde(rename = "artifactDigest")]
    artifact_digest: &'a str,
    mode: PublicationMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicationManifestReceipt {
    pub artifact_id: Uuid,
    pub run_id: RunId,
    pub artifact_digest: String,
    pub size: usize,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicationIntentReceipt {
    pub publication_id: Uuid,
    pub run_id: RunId,
    pub state: String,
    pub mode: PublicationMode,
    pub artifact_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationalHealth {
    Unknown,
    Healthy,
    SuspectStalled,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SoyuzRunRead {
    #[serde(rename = "runId")]
    pub run_id: RunId,
    #[serde(rename = "displayId")]
    pub display_id: DisplayId,
    pub status: SoyuzRunStatus,
    #[serde(rename = "cancelRequestedAt", default)]
    pub cancel_requested_at: Option<String>,
    #[serde(rename = "claimExpiresAt", default)]
    pub claim_expires_at: Option<String>,
    #[serde(rename = "workerId", default)]
    pub worker_id: Option<WorkerId>,
    #[serde(rename = "claimCallbackId", default)]
    pub claim_callback_id: Option<ClaimCallbackId>,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    #[serde(rename = "lastHeartbeatAt", default)]
    pub last_heartbeat_at: Option<String>,
    #[serde(rename = "operationalHealth")]
    pub operational_health: OperationalHealth,
}

/// A single already-claimed v1 assignment returned by Soyuz's managed fleet
/// endpoint. The signed HTTP client is intentionally supplied by the caller:
/// enrollment keys and fleet-v1 signing remain owned by the fleet identity
/// implementation rather than this shared worker-token client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FleetAssignment {
    pub run_id: RunId,
    pub contract_version: ContractVersion,
    pub created_at: String,
    pub correlation_id: String,
    pub request_id: String,
    pub request_hash: String,
    pub claim_callback_id: ClaimCallbackId,
    pub claim_expires_at: String,
    pub request: SoyuzRunRequest,
    pub scope: FleetAssignmentScope,
}

/// A validated managed assignment paired with the lease expiry used to claim it.
/// Callers can check the lease before starting work without changing the
/// canonical queue envelope payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedQueueAssignment {
    pub envelope: QueueEnvelope,
    pub claim_callback_id: ClaimCallbackId,
    pub claim_expires_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedFleetClaimResponse {
    pub assignment: Option<FleetAssignment>,
    pub retry_after: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FleetAssignmentScope {
    pub repo_url: url::Url,
    #[serde(rename = "ref")]
    pub git_ref: String,
    pub task_mode: fossil_core::queue::TaskMode,
    pub publish_mode: fossil_core::queue::PublishMode,
}

impl FleetAssignment {
    /// Rebuilds the exact canonical queue envelope and rejects a response if
    /// its summary scope has drifted from the immutable request. The parsed
    /// claim expiry remains available to the caller for lease enforcement.
    pub fn into_queue_envelope(self) -> Result<ManagedQueueAssignment, SoyuzClientError> {
        let claim_callback_id = self.claim_callback_id;
        let claim_expires_at = OffsetDateTime::parse(&self.claim_expires_at, &Rfc3339)
            .map_err(|_| SoyuzClientError::Protocol)?;
        if self.request_hash.len() != 64
            || !self
                .request_hash
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            || self.request_hash != Self::canonical_request_hash(&self.request)?
            || self.scope.repo_url != self.request.repo_url
            || self.scope.git_ref != self.request.git_ref
            || self.scope.task_mode != self.request.task_mode
            || self.scope.publish_mode != self.request.publish_mode
        {
            return Err(SoyuzClientError::Protocol);
        }
        let envelope = QueueEnvelope {
            contract_version: self.contract_version,
            run_id: self.run_id,
            created_at: self.created_at,
            correlation_id: self.correlation_id,
            request_id: self.request_id,
            request: self.request,
        };
        envelope
            .validate()
            .map_err(|_| SoyuzClientError::Protocol)?;
        Ok(ManagedQueueAssignment {
            envelope,
            claim_callback_id,
            claim_expires_at,
        })
    }

    /// Matches Soyuz's `sha256Hex(stableStringify(executionRequest))` rule.
    /// Admission idempotency and tracing metadata do not change task identity.
    pub fn canonical_request_hash(request: &SoyuzRunRequest) -> Result<String, SoyuzClientError> {
        let mut value = serde_json::to_value(request).map_err(|_| SoyuzClientError::Protocol)?;
        let object = value.as_object_mut().ok_or(SoyuzClientError::Protocol)?;
        object.remove("idempotencyKey");
        object.remove("tracing");
        let bytes = serde_json::to_vec(&value).map_err(|_| SoyuzClientError::Protocol)?;
        let digest = digest(&SHA256, &bytes);
        let mut output = String::with_capacity(64);
        for byte in digest.as_ref() {
            use std::fmt::Write as _;
            write!(output, "{byte:02x}").map_err(|_| SoyuzClientError::Protocol)?;
        }
        Ok(output)
    }
}

impl SoyuzRunRead {
    pub fn cancellation_requested(&self) -> bool {
        self.cancel_requested_at.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartAuthorizationSource {
    StartedCallbackAccepted,
    CanonicalStateReconciled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimAuthorizationSource {
    ClaimCallbackAccepted,
    CanonicalStateReconciled,
}

/// Proof that Soyuz accepted a claim or its canonical run read confirms it.
/// Private fields prevent controller code from manufacturing claim authorization locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimAuthorization {
    run_id: RunId,
    callback_id: ClaimCallbackId,
    worker_id: WorkerId,
    source: ClaimAuthorizationSource,
}

impl ClaimAuthorization {
    pub fn run_id(&self) -> RunId {
        self.run_id
    }

    pub fn callback_id(&self) -> ClaimCallbackId {
        self.callback_id
    }

    pub fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }

    pub fn source(&self) -> ClaimAuthorizationSource {
        self.source
    }
}

/// Proof that Soyuz accepted a start or its canonical run read confirms it.
/// Private fields prevent controller code from manufacturing authorization locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedAuthorization {
    run_id: RunId,
    callback_id: EventId,
    worker_id: WorkerId,
    claim_callback_id: ClaimCallbackId,
    source: StartAuthorizationSource,
}

impl StartedAuthorization {
    pub fn run_id(&self) -> RunId {
        self.run_id
    }

    pub fn callback_id(&self) -> EventId {
        self.callback_id
    }

    pub fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }

    pub fn claim_callback_id(&self) -> ClaimCallbackId {
        self.claim_callback_id
    }

    pub fn source(&self) -> StartAuthorizationSource {
        self.source
    }
}

/// Fresh proof that canonical Soyuz state still permits the exact authorized
/// run, worker, claim fence, and start callback to cross the execution gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionGateAuthorization {
    run_id: RunId,
    start_callback_id: EventId,
    worker_id: WorkerId,
    claim_callback_id: ClaimCallbackId,
}

impl ExecutionGateAuthorization {
    pub fn run_id(&self) -> RunId {
        self.run_id
    }

    pub fn start_callback_id(&self) -> EventId {
        self.start_callback_id
    }

    pub fn worker_id(&self) -> &WorkerId {
        &self.worker_id
    }

    pub fn claim_callback_id(&self) -> ClaimCallbackId {
        self.claim_callback_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationReceipt {
    pub request_id: String,
}

/// Evidence that Soyuz accepted the callback request for this run and ID.
/// Private fields prevent storage from being marked delivered without a client response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallbackDeliveryAuthorization {
    run_id: RunId,
    event_id: EventId,
    operation: &'static str,
}

impl CallbackDeliveryAuthorization {
    pub fn run_id(&self) -> RunId {
        self.run_id
    }

    pub fn event_id(&self) -> EventId {
        self.event_id
    }

    pub fn operation(&self) -> &'static str {
        self.operation
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerClaimRequest {
    pub run_id: RunId,
    pub callback_id: ClaimCallbackId,
    pub worker_id: WorkerId,
    pub lease_seconds: Option<u16>,
}

impl WorkerClaimRequest {
    fn body(&self) -> Result<ClaimBody<'_>, SoyuzClientError> {
        if self
            .lease_seconds
            .is_some_and(|seconds| !(30..=300).contains(&seconds))
        {
            return Err(SoyuzClientError::InvalidRequest);
        }
        Ok(ClaimBody {
            contract_version: ContractVersion::V1,
            callback_id: self.callback_id,
            worker_id: &self.worker_id,
            lease_seconds: self.lease_seconds,
        })
    }
}

#[derive(Serialize)]
struct ClaimBody<'a> {
    #[serde(rename = "contractVersion")]
    contract_version: ContractVersion,
    #[serde(rename = "callbackId")]
    callback_id: ClaimCallbackId,
    #[serde(rename = "workerId")]
    worker_id: &'a WorkerId,
    #[serde(rename = "leaseSeconds", skip_serializing_if = "Option::is_none")]
    lease_seconds: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StartedRequest {
    pub run_id: RunId,
    pub callback_id: EventId,
    pub worker_id: WorkerId,
    pub claim_callback_id: Option<ClaimCallbackId>,
    pub started_at: Option<String>,
    pub stage: Option<String>,
}

#[derive(Serialize)]
struct StartedBody<'a> {
    #[serde(rename = "contractVersion")]
    contract_version: ContractVersion,
    #[serde(rename = "callbackId")]
    callback_id: EventId,
    #[serde(rename = "workerId")]
    worker_id: &'a WorkerId,
    #[serde(rename = "claimCallbackId", skip_serializing_if = "Option::is_none")]
    claim_callback_id: Option<ClaimCallbackId>,
    #[serde(rename = "startedAt", skip_serializing_if = "Option::is_none")]
    started_at: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stage: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OperationalEvent {
    pub run_id: RunId,
    pub event_id: EventId,
    pub worker_id: WorkerId,
    pub claim_callback_id: Option<ClaimCallbackId>,
    pub event_type: OperationalEventType,
    pub stage: Option<String>,
    pub step: Option<String>,
    pub timestamp: Option<String>,
    pub payload: Option<Value>,
}

#[derive(Serialize)]
struct OperationalEventBody<'a> {
    #[serde(rename = "contractVersion")]
    contract_version: ContractVersion,
    #[serde(rename = "eventId")]
    event_id: EventId,
    #[serde(rename = "workerId")]
    worker_id: &'a WorkerId,
    #[serde(rename = "claimCallbackId", skip_serializing_if = "Option::is_none")]
    claim_callback_id: Option<ClaimCallbackId>,
    #[serde(rename = "type")]
    event_type: OperationalEventType,
    #[serde(skip_serializing_if = "Option::is_none")]
    stage: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<&'a Value>,
}

impl OperationalEvent {
    fn body(&self) -> Result<OperationalEventBody<'_>, SoyuzClientError> {
        if self
            .stage
            .as_deref()
            .is_some_and(|value| !valid_bounded_label(value, 120))
            || self
                .step
                .as_deref()
                .is_some_and(|value| !valid_bounded_label(value, 160))
        {
            return Err(SoyuzClientError::InvalidRequest);
        }
        if let Some(timestamp) = self.timestamp.as_deref() {
            OffsetDateTime::parse(timestamp, &Rfc3339)
                .map_err(|_| SoyuzClientError::InvalidRequest)?;
        }
        if let Some(payload) = &self.payload {
            let encoded =
                serde_json::to_vec(payload).map_err(|_| SoyuzClientError::InvalidRequest)?;
            if encoded.len() > MAX_EVENT_BYTES {
                return Err(SoyuzClientError::InvalidRequest);
            }
        }
        Ok(OperationalEventBody {
            contract_version: ContractVersion::V1,
            event_id: self.event_id,
            worker_id: &self.worker_id,
            claim_callback_id: self.claim_callback_id,
            event_type: self.event_type,
            stage: self.stage.as_deref(),
            step: self.step.as_deref(),
            timestamp: self.timestamp.as_deref(),
            payload: self.payload.as_ref(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompletedCallback {
    pub run_id: RunId,
    pub callback_id: EventId,
    pub worker_id: WorkerId,
    pub claim_callback_id: Option<ClaimCallbackId>,
    pub completed_at: Option<String>,
    pub exit_code: Option<i32>,
    pub summary: Option<String>,
    pub published_url: Option<Url>,
    pub changed_file_count: Option<u32>,
    pub outcome_summary: Option<Value>,
}

#[derive(Serialize)]
struct CompletedBody<'a> {
    #[serde(rename = "contractVersion")]
    contract_version: ContractVersion,
    #[serde(rename = "callbackId")]
    callback_id: EventId,
    #[serde(rename = "workerId")]
    worker_id: &'a WorkerId,
    #[serde(rename = "claimCallbackId", skip_serializing_if = "Option::is_none")]
    claim_callback_id: Option<ClaimCallbackId>,
    #[serde(rename = "completedAt", skip_serializing_if = "Option::is_none")]
    completed_at: Option<&'a str>,
    #[serde(rename = "exitCode", skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<&'a str>,
    #[serde(rename = "publishedUrl", skip_serializing_if = "Option::is_none")]
    published_url: Option<&'a Url>,
    #[serde(rename = "changedFileCount", skip_serializing_if = "Option::is_none")]
    changed_file_count: Option<u32>,
    #[serde(rename = "outcomeSummary", skip_serializing_if = "Option::is_none")]
    outcome_summary: Option<&'a Value>,
}

impl CompletedCallback {
    fn body(&self) -> Result<CompletedBody<'_>, SoyuzClientError> {
        if self.exit_code.is_some_and(|value| value != 0)
            || self
                .summary
                .as_deref()
                .is_some_and(|value| value.len() > 2_000)
            || self.published_url.as_ref().is_some_and(|url| {
                url.as_str().len() > 2_048 || !matches!(url.scheme(), "https" | "http")
            })
            || self.changed_file_count.is_some_and(|value| value > 100_000)
            || self
                .outcome_summary
                .as_ref()
                .is_some_and(|value| !valid_outcome_summary(value))
        {
            return Err(SoyuzClientError::InvalidRequest);
        }
        validate_timestamp(self.completed_at.as_deref())?;
        Ok(CompletedBody {
            contract_version: ContractVersion::V1,
            callback_id: self.callback_id,
            worker_id: &self.worker_id,
            claim_callback_id: self.claim_callback_id,
            completed_at: self.completed_at.as_deref(),
            exit_code: self.exit_code,
            summary: self.summary.as_deref(),
            published_url: self.published_url.as_ref(),
            changed_file_count: self.changed_file_count,
            outcome_summary: self.outcome_summary.as_ref(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FailedCallback {
    pub run_id: RunId,
    pub callback_id: EventId,
    pub worker_id: WorkerId,
    pub claim_callback_id: Option<ClaimCallbackId>,
    pub completed_at: Option<String>,
    pub exit_code: Option<i32>,
    pub failure_class: String,
    pub failure_message: String,
    pub outcome_summary: Option<Value>,
}

#[derive(Serialize)]
struct FailedBody<'a> {
    #[serde(rename = "contractVersion")]
    contract_version: ContractVersion,
    #[serde(rename = "callbackId")]
    callback_id: EventId,
    #[serde(rename = "workerId")]
    worker_id: &'a WorkerId,
    #[serde(rename = "claimCallbackId", skip_serializing_if = "Option::is_none")]
    claim_callback_id: Option<ClaimCallbackId>,
    #[serde(rename = "completedAt", skip_serializing_if = "Option::is_none")]
    completed_at: Option<&'a str>,
    #[serde(rename = "exitCode", skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(rename = "failureClass")]
    failure_class: &'a str,
    #[serde(rename = "failureMessage")]
    failure_message: &'a str,
    #[serde(rename = "outcomeSummary", skip_serializing_if = "Option::is_none")]
    outcome_summary: Option<&'a Value>,
}

impl FailedCallback {
    fn body(&self) -> Result<FailedBody<'_>, SoyuzClientError> {
        if !valid_message(&self.failure_class, 120)
            || !self
                .failure_class
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
            || !valid_message(&self.failure_message, 4_000)
            || self
                .outcome_summary
                .as_ref()
                .is_some_and(|value| !valid_outcome_summary(value))
        {
            return Err(SoyuzClientError::InvalidRequest);
        }
        validate_timestamp(self.completed_at.as_deref())?;
        Ok(FailedBody {
            contract_version: ContractVersion::V1,
            callback_id: self.callback_id,
            worker_id: &self.worker_id,
            claim_callback_id: self.claim_callback_id,
            completed_at: self.completed_at.as_deref(),
            exit_code: self.exit_code,
            failure_class: &self.failure_class,
            failure_message: &self.failure_message,
            outcome_summary: self.outcome_summary.as_ref(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CancelledCallback {
    pub run_id: RunId,
    pub callback_id: EventId,
    pub worker_id: WorkerId,
    pub claim_callback_id: Option<ClaimCallbackId>,
    pub completed_at: Option<String>,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
    pub outcome_summary: Option<Value>,
}

#[derive(Serialize)]
struct CancelledBody<'a> {
    #[serde(rename = "contractVersion")]
    contract_version: ContractVersion,
    #[serde(rename = "callbackId")]
    callback_id: EventId,
    #[serde(rename = "workerId")]
    worker_id: &'a WorkerId,
    #[serde(rename = "claimCallbackId", skip_serializing_if = "Option::is_none")]
    claim_callback_id: Option<ClaimCallbackId>,
    #[serde(rename = "completedAt", skip_serializing_if = "Option::is_none")]
    completed_at: Option<&'a str>,
    #[serde(rename = "exitCode", skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(rename = "outcomeSummary", skip_serializing_if = "Option::is_none")]
    outcome_summary: Option<&'a Value>,
}

impl CancelledCallback {
    fn body(&self) -> Result<CancelledBody<'_>, SoyuzClientError> {
        if self
            .reason
            .as_deref()
            .is_some_and(|value| value.len() > 2_000)
            || self
                .outcome_summary
                .as_ref()
                .is_some_and(|value| !valid_outcome_summary(value))
        {
            return Err(SoyuzClientError::InvalidRequest);
        }
        validate_timestamp(self.completed_at.as_deref())?;
        Ok(CancelledBody {
            contract_version: ContractVersion::V1,
            callback_id: self.callback_id,
            worker_id: &self.worker_id,
            claim_callback_id: self.claim_callback_id,
            completed_at: self.completed_at.as_deref(),
            exit_code: self.exit_code,
            reason: self.reason.as_deref(),
            outcome_summary: self.outcome_summary.as_ref(),
        })
    }
}

#[async_trait]
pub trait SoyuzApi: Send + Sync {
    async fn get_run(&self, run_id: RunId) -> Result<SoyuzRunRead, SoyuzClientError>;
    async fn get_fenced_run(
        &self,
        run_id: RunId,
        _worker_id: &WorkerId,
        _claim_callback_id: ClaimCallbackId,
    ) -> Result<SoyuzRunRead, SoyuzClientError> {
        self.get_run(run_id).await
    }
    async fn reconcile_claim(
        &self,
        run_id: RunId,
        worker_id: WorkerId,
        callback_id: ClaimCallbackId,
    ) -> Result<ClaimAuthorization, SoyuzClientError>;
    async fn reconcile_started(
        &self,
        run_id: RunId,
        callback_id: EventId,
        worker_id: WorkerId,
        claim_callback_id: ClaimCallbackId,
    ) -> Result<StartedAuthorization, SoyuzClientError>;
    async fn verify_execution_gate(
        &self,
        authorization: &StartedAuthorization,
    ) -> Result<ExecutionGateAuthorization, SoyuzClientError>;
    async fn claim(
        &self,
        request: WorkerClaimRequest,
    ) -> Result<ClaimAuthorization, SoyuzClientError>;
    async fn started(
        &self,
        request: StartedRequest,
    ) -> Result<StartedAuthorization, SoyuzClientError>;
    async fn event(
        &self,
        event: OperationalEvent,
    ) -> Result<CallbackDeliveryAuthorization, SoyuzClientError>;
    async fn heartbeat(
        &self,
        event: OperationalEvent,
    ) -> Result<CallbackDeliveryAuthorization, SoyuzClientError>;
    async fn completed(
        &self,
        callback: CompletedCallback,
    ) -> Result<CallbackDeliveryAuthorization, SoyuzClientError>;
    async fn failed(
        &self,
        callback: FailedCallback,
    ) -> Result<CallbackDeliveryAuthorization, SoyuzClientError>;
    async fn cancelled(
        &self,
        callback: CancelledCallback,
    ) -> Result<CallbackDeliveryAuthorization, SoyuzClientError>;
    async fn upload_publication_manifest(
        &self,
        run_id: RunId,
        worker_id: &WorkerId,
        claim_callback_id: ClaimCallbackId,
        artifact_id: Uuid,
        canonical_manifest: Vec<u8>,
    ) -> Result<PublicationManifestReceipt, SoyuzClientError>;
    async fn register_publication_intent(
        &self,
        run_id: RunId,
        worker_id: &WorkerId,
        claim_callback_id: ClaimCallbackId,
        intent: PublicationIntentRequest,
    ) -> Result<PublicationIntentReceipt, SoyuzClientError>;
}

/// Narrow transport seam for the signed managed-assignment route. A concrete
/// implementation must sign every attempt with a fresh fleet nonce and reuse
/// the caller's stable request ID when retrying an uncertain response.
#[async_trait]
pub trait ManagedFleetAssignmentApi: Send + Sync {
    async fn claim_assignment(
        &self,
        request_id: Uuid,
    ) -> Result<ManagedFleetClaimResponse, SoyuzClientError>;

    async fn managed_heartbeat(&self, active: u16) -> Result<String, SoyuzClientError>;
}

#[async_trait]
impl SoyuzApi for SoyuzClient {
    async fn get_fenced_run(
        &self,
        run_id: RunId,
        worker_id: &WorkerId,
        claim_callback_id: ClaimCallbackId,
    ) -> Result<SoyuzRunRead, SoyuzClientError> {
        self.read_fenced_run(run_id, worker_id, claim_callback_id)
            .await
    }

    async fn get_run(&self, run_id: RunId) -> Result<SoyuzRunRead, SoyuzClientError> {
        let path = Self::run_path(run_id, "");
        let request = self.request(Method::GET, &path);
        let (run, _request_id): (SoyuzRunRead, String) = self.send(request).await?;
        if run.run_id != run_id {
            return Err(SoyuzClientError::Protocol);
        }
        Ok(run)
    }

    async fn reconcile_claim(
        &self,
        run_id: RunId,
        worker_id: WorkerId,
        callback_id: ClaimCallbackId,
    ) -> Result<ClaimAuthorization, SoyuzClientError> {
        SoyuzClient::reconcile_claim(self, run_id, worker_id, callback_id).await
    }

    async fn reconcile_started(
        &self,
        run_id: RunId,
        callback_id: EventId,
        worker_id: WorkerId,
        claim_callback_id: ClaimCallbackId,
    ) -> Result<StartedAuthorization, SoyuzClientError> {
        SoyuzClient::reconcile_started(self, run_id, callback_id, worker_id, claim_callback_id)
            .await
    }

    async fn verify_execution_gate(
        &self,
        authorization: &StartedAuthorization,
    ) -> Result<ExecutionGateAuthorization, SoyuzClientError> {
        SoyuzClient::verify_execution_gate(self, authorization).await
    }

    async fn claim(
        &self,
        request: WorkerClaimRequest,
    ) -> Result<ClaimAuthorization, SoyuzClientError> {
        let path = Self::run_path(request.run_id, "/claim");
        self.operation(path, &request.body()?, &request.worker_id, None)
            .await?;
        Ok(ClaimAuthorization {
            run_id: request.run_id,
            callback_id: request.callback_id,
            worker_id: request.worker_id,
            source: ClaimAuthorizationSource::ClaimCallbackAccepted,
        })
    }

    async fn started(
        &self,
        request: StartedRequest,
    ) -> Result<StartedAuthorization, SoyuzClientError> {
        let claim_callback_id = request
            .claim_callback_id
            .ok_or(SoyuzClientError::InvalidRequest)?;
        validate_timestamp(request.started_at.as_deref())?;
        if request
            .stage
            .as_deref()
            .is_some_and(|stage| !valid_bounded_label(stage, 120))
        {
            return Err(SoyuzClientError::InvalidRequest);
        }
        let body = StartedBody {
            contract_version: ContractVersion::V1,
            callback_id: request.callback_id,
            worker_id: &request.worker_id,
            claim_callback_id: request.claim_callback_id,
            started_at: request.started_at.as_deref(),
            stage: request.stage.as_deref(),
        };
        let (_data, _request_id): (Value, String) = self
            .send(
                self.fenced_request(
                    Method::POST,
                    &Self::run_path(request.run_id, "/started"),
                    &request.worker_id,
                    claim_callback_id,
                )
                .json(&body),
            )
            .await?;
        Ok(StartedAuthorization {
            run_id: request.run_id,
            callback_id: request.callback_id,
            worker_id: request.worker_id,
            claim_callback_id,
            source: StartAuthorizationSource::StartedCallbackAccepted,
        })
    }

    async fn event(
        &self,
        event: OperationalEvent,
    ) -> Result<CallbackDeliveryAuthorization, SoyuzClientError> {
        let body = event.body()?;
        self.operation(
            Self::run_path(event.run_id, "/events"),
            &body,
            &event.worker_id,
            event.claim_callback_id,
        )
        .await?;
        Ok(callback_authorization(
            event.run_id,
            event.event_id,
            "event",
        ))
    }

    async fn heartbeat(
        &self,
        mut event: OperationalEvent,
    ) -> Result<CallbackDeliveryAuthorization, SoyuzClientError> {
        event.event_type = OperationalEventType::Heartbeat;
        event.stage = None;
        event.step = None;
        event.payload = None;
        self.event(event).await
    }

    async fn completed(
        &self,
        callback: CompletedCallback,
    ) -> Result<CallbackDeliveryAuthorization, SoyuzClientError> {
        let body = callback.body()?;
        self.operation(
            Self::run_path(callback.run_id, "/completed"),
            &body,
            &callback.worker_id,
            callback.claim_callback_id,
        )
        .await?;
        Ok(callback_authorization(
            callback.run_id,
            callback.callback_id,
            "completed",
        ))
    }

    async fn failed(
        &self,
        callback: FailedCallback,
    ) -> Result<CallbackDeliveryAuthorization, SoyuzClientError> {
        let body = callback.body()?;
        self.operation(
            Self::run_path(callback.run_id, "/failed"),
            &body,
            &callback.worker_id,
            callback.claim_callback_id,
        )
        .await?;
        Ok(callback_authorization(
            callback.run_id,
            callback.callback_id,
            "failed",
        ))
    }

    async fn cancelled(
        &self,
        callback: CancelledCallback,
    ) -> Result<CallbackDeliveryAuthorization, SoyuzClientError> {
        let body = callback.body()?;
        self.operation(
            Self::run_path(callback.run_id, "/cancelled"),
            &body,
            &callback.worker_id,
            callback.claim_callback_id,
        )
        .await?;
        Ok(callback_authorization(
            callback.run_id,
            callback.callback_id,
            "cancelled",
        ))
    }

    async fn upload_publication_manifest(
        &self,
        run_id: RunId,
        worker_id: &WorkerId,
        claim_callback_id: ClaimCallbackId,
        artifact_id: Uuid,
        canonical_manifest: Vec<u8>,
    ) -> Result<PublicationManifestReceipt, SoyuzClientError> {
        SoyuzClient::upload_publication_manifest(
            self,
            run_id,
            worker_id,
            claim_callback_id,
            artifact_id,
            canonical_manifest,
        )
        .await
    }

    async fn register_publication_intent(
        &self,
        run_id: RunId,
        worker_id: &WorkerId,
        claim_callback_id: ClaimCallbackId,
        intent: PublicationIntentRequest,
    ) -> Result<PublicationIntentReceipt, SoyuzClientError> {
        SoyuzClient::register_publication_intent(self, run_id, worker_id, claim_callback_id, intent)
            .await
    }
}

fn callback_authorization(
    run_id: RunId,
    event_id: EventId,
    operation: &'static str,
) -> CallbackDeliveryAuthorization {
    CallbackDeliveryAuthorization {
        run_id,
        event_id,
        operation,
    }
}

fn valid_bounded_label(value: &str, maximum_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= maximum_bytes && !value.chars().any(char::is_control)
}

fn valid_message(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control)
}

pub fn valid_outcome_summary(value: &Value) -> bool {
    const MAX_BYTES: usize = 8 * 1024;
    let Ok(encoded) = serde_json::to_vec(value) else {
        return false;
    };
    if encoded.len() > MAX_BYTES {
        return false;
    }
    let Some(root) = value.as_object() else {
        return false;
    };
    if !only_keys(
        root,
        &[
            "schemaVersion",
            "scorecard",
            "evaluation",
            "phaseDurationMs",
        ],
    ) || root.get("schemaVersion").and_then(Value::as_u64) != Some(1)
    {
        return false;
    }

    let valid_scorecard = root.get("scorecard").is_some_and(|value| {
        let Some(scorecard) = value.as_object() else {
            return false;
        };
        only_keys(
            scorecard,
            &[
                "score",
                "grade",
                "rubricVersion",
                "completeness",
                "confidence",
                "scoredAt",
            ],
        ) && number_between(scorecard.get("score"), 0.0, 100.0)
            && matches!(
                scorecard.get("grade").and_then(Value::as_str),
                Some("A" | "B" | "C" | "D" | "F")
            )
            && scorecard
                .get("rubricVersion")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.is_empty() && value.len() <= 100)
            && matches!(
                scorecard.get("completeness").and_then(Value::as_str),
                Some("complete" | "provisional" | "not_applicable" | "unavailable")
            )
            && number_between(scorecard.get("confidence"), 0.0, 100.0)
            && scorecard
                .get("scoredAt")
                .and_then(Value::as_str)
                .is_some_and(|value| OffsetDateTime::parse(value, &Rfc3339).is_ok())
    });

    let valid_evaluation = root.get("evaluation").is_some_and(|value| {
        let Some(evaluation) = value.as_object() else {
            return false;
        };
        let Some(categories) = evaluation
            .get("improvementCategories")
            .and_then(Value::as_array)
        else {
            return false;
        };
        only_keys(
            evaluation,
            &[
                "assessment",
                "reviewerConfidence",
                "taskCompletionScore",
                "improvementCategories",
            ],
        ) && matches!(
            evaluation.get("assessment").and_then(Value::as_str),
            Some("excellent" | "good" | "mixed" | "poor" | "unknown")
        ) && matches!(
            evaluation.get("reviewerConfidence").and_then(Value::as_str),
            Some("high" | "medium" | "low" | "unknown")
        ) && evaluation
            .get("taskCompletionScore")
            .is_none_or(|value| value.as_u64().is_some_and(|score| (1..=5).contains(&score)))
            && categories.len() <= 20
            && categories.iter().all(|category| {
                let Some(category) = category.as_object() else {
                    return false;
                };
                let Some(name) = category.get("category").and_then(Value::as_str) else {
                    return false;
                };
                only_keys(category, &["category", "priority", "count"])
                    && !name.is_empty()
                    && name.len() <= 64
                    && name.bytes().enumerate().all(|(index, byte)| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || ((byte == b'_' || byte == b'-') && index > 0)
                    })
                    && matches!(
                        category.get("priority").and_then(Value::as_str),
                        Some("low" | "medium" | "high" | "unknown")
                    )
                    && category
                        .get("count")
                        .and_then(Value::as_u64)
                        .is_some_and(|count| (1..=10_000).contains(&count))
            })
    });

    let valid_durations = root.get("phaseDurationMs").is_none_or(|value| {
        let Some(durations) = value.as_object() else {
            return false;
        };
        only_keys(
            durations,
            &[
                "goal_setting",
                "scouting",
                "coding",
                "validation",
                "goal_check",
                "run_evaluation",
            ],
        ) && durations
            .values()
            .all(|duration| number_between(Some(duration), 0.0, 86_400_000.0))
    });

    (valid_scorecard || valid_evaluation) && valid_durations
}

fn only_keys(object: &serde_json::Map<String, Value>, allowed: &[&str]) -> bool {
    object.keys().all(|key| allowed.contains(&key.as_str()))
}

fn number_between(value: Option<&Value>, min: f64, max: f64) -> bool {
    value
        .and_then(Value::as_f64)
        .is_some_and(|number| number.is_finite() && (min..=max).contains(&number))
}

fn validate_timestamp(value: Option<&str>) -> Result<(), SoyuzClientError> {
    if let Some(value) = value {
        OffsetDateTime::parse(value, &Rfc3339).map_err(|_| SoyuzClientError::InvalidRequest)?;
    }
    Ok(())
}

fn is_loopback_origin(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .parse::<IpAddr>()
            .map(|address| address.is_loopback())
            .unwrap_or(false),
        None => false,
    }
}

async fn read_limited_body(mut response: Response) -> Result<Vec<u8>, SoyuzClientError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(SoyuzClientError::Protocol);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(classify_transport)? {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(SoyuzClientError::Protocol);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn classify_transport(error: reqwest::Error) -> SoyuzClientError {
    if error.is_timeout() {
        SoyuzClientError::Timeout
    } else {
        SoyuzClientError::Network
    }
}

fn classify_response_error(status: StatusCode, body: &[u8]) -> SoyuzClientError {
    let code = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| value.get("error")?.get("code")?.as_str().map(str::to_owned));
    match status {
        StatusCode::UNAUTHORIZED => SoyuzClientError::Unauthorized,
        StatusCode::FORBIDDEN => SoyuzClientError::Forbidden,
        StatusCode::NOT_FOUND => SoyuzClientError::NotFound,
        StatusCode::CONFLICT if code.as_deref() == Some("STALE_CLAIM") => {
            SoyuzClientError::StaleClaim
        }
        StatusCode::CONFLICT => SoyuzClientError::Conflict,
        StatusCode::TOO_MANY_REQUESTS => SoyuzClientError::RateLimited,
        StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT => {
            SoyuzClientError::Unavailable
        }
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            SoyuzClientError::InvalidRequest
        }
        _ if status.is_server_error() => SoyuzClientError::Unavailable,
        _ => SoyuzClientError::Remote {
            status: status.as_u16(),
            code: code.unwrap_or_else(|| "UNKNOWN".to_owned()),
        },
    }
}
pub mod fleet;
