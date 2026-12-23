use fossil_core::ids::{QueueLeaseId, QueueMessageId, RunId};
use fossil_core::queue::{
    CloudflareAckRequest, CloudflarePullRequest, CloudflarePullResponse, CloudflareQueueMessage,
};
use reqwest::{Client, Method, Response, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::sync::watch;

const API_ORIGIN: &str = "https://api.cloudflare.com/client/v4";
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_QUEUE_ID_BYTES: usize = 32;
const MAX_RETRY_DELAY_SECONDS: u32 = 375;

#[derive(Clone)]
pub struct CloudflareQueueConfig {
    account_id: String,
    queue_id: String,
    api_origin: String,
    api_token: SecretString,
    request_timeout: Duration,
    visibility_timeout_ms: u32,
}

impl CloudflareQueueConfig {
    pub fn new(
        account_id: impl Into<String>,
        queue_id: impl Into<String>,
        api_token: SecretString,
        request_timeout: Duration,
        visibility_timeout_ms: u32,
    ) -> Result<Self, QueueError> {
        let account_id = account_id.into();
        let queue_id = queue_id.into();
        if !valid_resource_id(&account_id)
            || !valid_resource_id(&queue_id)
            || api_token.expose_secret().trim().is_empty()
            || api_token.expose_secret().len() > 4096
            || api_token.expose_secret().chars().any(char::is_whitespace)
            || !(Duration::from_millis(100)..=Duration::from_secs(300)).contains(&request_timeout)
            || !(1_000..=43_200_000).contains(&visibility_timeout_ms)
        {
            return Err(QueueError::InvalidConfiguration);
        }
        Ok(Self {
            account_id,
            queue_id,
            api_origin: API_ORIGIN.to_owned(),
            api_token,
            request_timeout,
            visibility_timeout_ms,
        })
    }

    #[cfg(any(test, feature = "offline-queue-fixture"))]
    pub fn with_offline_fixture_origin(
        mut self,
        origin: impl AsRef<str>,
    ) -> Result<Self, QueueError> {
        let origin =
            reqwest::Url::parse(origin.as_ref()).map_err(|_| QueueError::InvalidConfiguration)?;
        let local_host = origin
            .host_str()
            .and_then(|host| host.parse::<std::net::IpAddr>().ok())
            .is_some_and(|address| address.is_loopback());
        if origin.scheme() != "http"
            || !local_host
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.query().is_some()
            || origin.fragment().is_some()
            || origin.path() != "/client/v4"
        {
            return Err(QueueError::InvalidConfiguration);
        }
        self.api_origin = origin.as_str().trim_end_matches('/').to_owned();
        Ok(self)
    }
}

impl fmt::Debug for CloudflareQueueConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudflareQueueConfig")
            .field("account_id", &self.account_id)
            .field("queue_id", &self.queue_id)
            .field("api_token", &"[REDACTED]")
            .field("request_timeout", &self.request_timeout)
            .field("visibility_timeout_ms", &self.visibility_timeout_ms)
            .finish()
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum QueueError {
    #[error("Cloudflare Queue client configuration is invalid")]
    InvalidConfiguration,
    #[error("Cloudflare Queue request timed out")]
    Timeout,
    #[error("Cloudflare Queue network request failed")]
    Network,
    #[error("Cloudflare rejected Queue credentials")]
    Unauthorized,
    #[error("Cloudflare Queue token lacks permission for this operation")]
    Forbidden,
    #[error("Cloudflare rate limited Queue operations")]
    RateLimited,
    #[error("Cloudflare Queue service is unavailable")]
    Unavailable,
    #[error("Cloudflare Queue request was rejected")]
    Rejected,
    #[error("Cloudflare Queue response was invalid or exceeded its size limit")]
    Protocol,
    #[error("Cloudflare did not confirm the requested Queue lease operation")]
    LeaseNotApplied,
}

impl QueueError {
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Timeout | Self::Network | Self::RateLimited | Self::Unavailable
        )
    }
}

#[derive(Default)]
struct QueueMetrics {
    pull_successes: AtomicU64,
    pull_failures: AtomicU64,
    ack_attempts: AtomicU64,
    ack_failures: AtomicU64,
    retry_attempts: AtomicU64,
    retry_failures: AtomicU64,
    polling_suspensions: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueMetricsSnapshot {
    pub pull_successes: u64,
    pub pull_failures: u64,
    pub ack_attempts: u64,
    pub ack_failures: u64,
    pub retry_attempts: u64,
    pub retry_failures: u64,
    pub polling_suspensions: u64,
}

/// Safe correlation fields for Queue intake evidence. Lease IDs and API
/// credentials are deliberately excluded from this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum QueueEvidenceEvent {
    MessagePulled {
        queue_message_id: QueueMessageId,
        run_id: Option<RunId>,
        attempts: u32,
        body_type: &'static str,
        base64_decode_succeeded: bool,
        envelope_decode_succeeded: bool,
    },
    RunTerminal {
        run_id: RunId,
    },
    MessageAcknowledged {
        queue_message_id: QueueMessageId,
        run_id: Option<RunId>,
    },
}

impl QueueEvidenceEvent {
    /// Emit only allowlisted correlation fields; never serialize the message or
    /// its lease, request headers, or API token.
    pub fn log(&self) {
        match self {
            Self::MessagePulled {
                queue_message_id,
                run_id,
                attempts,
                body_type,
                base64_decode_succeeded,
                envelope_decode_succeeded,
            } => tracing::info!(
                queue_event = "message_pulled",
                queue_message_id = %queue_message_id,
                run_id = ?run_id,
                attempts,
                body_type,
                base64_decode_succeeded,
                envelope_decode_succeeded,
                "Cloudflare Queue message pulled"
            ),
            Self::RunTerminal { run_id } => tracing::info!(
                queue_event = "run_terminal",
                run_id = %run_id,
                "Rusty Fossil run reached terminal state"
            ),
            Self::MessageAcknowledged {
                queue_message_id,
                run_id,
            } => tracing::info!(
                queue_event = "message_acknowledged",
                queue_message_id = %queue_message_id,
                run_id = ?run_id,
                "Cloudflare Queue acknowledgement confirmed"
            ),
        }
    }
}

#[derive(Clone)]
pub struct CloudflareQueueClient {
    client: Client,
    pull_url: String,
    ack_url: String,
    api_token: SecretString,
    visibility_timeout_ms: u32,
    metrics: Arc<QueueMetrics>,
}

impl CloudflareQueueClient {
    pub fn new(config: CloudflareQueueConfig) -> Result<Self, QueueError> {
        let client = Client::builder()
            .timeout(config.request_timeout)
            .build()
            .map_err(|_| QueueError::InvalidConfiguration)?;
        let message_url = format!(
            "{}/accounts/{}/queues/{}/messages",
            config.api_origin, config.account_id, config.queue_id
        );
        Ok(Self {
            client,
            pull_url: format!("{message_url}/pull"),
            ack_url: format!("{message_url}/ack"),
            api_token: config.api_token,
            visibility_timeout_ms: config.visibility_timeout_ms,
            metrics: Arc::new(QueueMetrics::default()),
        })
    }

    /// Pulls at most one message so callers cannot create a local backlog.
    pub async fn pull_one(&self) -> Result<Option<CloudflareQueueMessage>, QueueError> {
        let request = CloudflarePullRequest::new(1, self.visibility_timeout_ms)
            .ok_or(QueueError::InvalidConfiguration)?;
        let response = match self
            .client
            .request(Method::POST, &self.pull_url)
            .bearer_auth(self.api_token.expose_secret())
            .json(&request)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                self.metrics.pull_failures.fetch_add(1, Ordering::Relaxed);
                return Err(classify_transport(error));
            }
        };
        let bytes = match successful_response_bytes(response).await {
            Ok(bytes) => bytes,
            Err(error) => {
                self.metrics.pull_failures.fetch_add(1, Ordering::Relaxed);
                return Err(error);
            }
        };
        let envelope: CloudflarePullResponse = match serde_json::from_slice(&bytes) {
            Ok(envelope) => envelope,
            Err(_) => {
                self.metrics.pull_failures.fetch_add(1, Ordering::Relaxed);
                return Err(QueueError::Protocol);
            }
        };
        if !envelope.success {
            self.metrics.pull_failures.fetch_add(1, Ordering::Relaxed);
            return Err(QueueError::Rejected);
        }
        let mut messages = envelope
            .result
            .map(|result| result.messages)
            .unwrap_or_default()
            .into_iter();
        let message = messages.next();
        if messages.next().is_some() {
            self.metrics.pull_failures.fetch_add(1, Ordering::Relaxed);
            return Err(QueueError::Protocol);
        }
        self.metrics.pull_successes.fetch_add(1, Ordering::Relaxed);
        Ok(message)
    }

    pub async fn acknowledge(&self, lease_id: QueueLeaseId) -> Result<(), QueueError> {
        self.metrics.ack_attempts.fetch_add(1, Ordering::Relaxed);
        let request = CloudflareAckRequest::acknowledge([lease_id]);
        let response: CloudflareAckResponse = match self.post_ack(&request).await {
            Ok(response) => response,
            Err(error) => {
                self.metrics.ack_failures.fetch_add(1, Ordering::Relaxed);
                return Err(error);
            }
        };
        if response.result.and_then(|result| result.ack_count) != Some(1) {
            self.metrics.ack_failures.fetch_add(1, Ordering::Relaxed);
            return Err(QueueError::LeaseNotApplied);
        }
        Ok(())
    }

    pub async fn retry(
        &self,
        lease_id: QueueLeaseId,
        delay_seconds: u32,
    ) -> Result<(), QueueError> {
        if delay_seconds > MAX_RETRY_DELAY_SECONDS {
            return Err(QueueError::InvalidConfiguration);
        }
        self.metrics.retry_attempts.fetch_add(1, Ordering::Relaxed);
        let request = CloudflareAckRequest {
            acks: Vec::new(),
            retries: vec![fossil_core::queue::CloudflareRetryItem {
                lease_id,
                delay_seconds: Some(delay_seconds),
            }],
        };
        let response = match self.post_ack(&request).await {
            Ok(response) => response,
            Err(error) => {
                self.metrics.retry_failures.fetch_add(1, Ordering::Relaxed);
                return Err(error);
            }
        };
        if response.result.and_then(|result| result.retry_count) != Some(1) {
            self.metrics.retry_failures.fetch_add(1, Ordering::Relaxed);
            return Err(QueueError::LeaseNotApplied);
        }
        Ok(())
    }

    pub fn metrics(&self) -> QueueMetricsSnapshot {
        QueueMetricsSnapshot {
            pull_successes: self.metrics.pull_successes.load(Ordering::Relaxed),
            pull_failures: self.metrics.pull_failures.load(Ordering::Relaxed),
            ack_attempts: self.metrics.ack_attempts.load(Ordering::Relaxed),
            ack_failures: self.metrics.ack_failures.load(Ordering::Relaxed),
            retry_attempts: self.metrics.retry_attempts.load(Ordering::Relaxed),
            retry_failures: self.metrics.retry_failures.load(Ordering::Relaxed),
            polling_suspensions: self.metrics.polling_suspensions.load(Ordering::Relaxed),
        }
    }

    /// Polls only while `can_pull` permits it. Shutdown is observed between
    /// pulls; any already-pulled message is fully handled before the loop exits.
    pub async fn run<F, Fut, C>(
        &self,
        poll_interval: Duration,
        shutdown: watch::Receiver<bool>,
        can_pull: C,
        process: F,
    ) where
        F: FnMut(CloudflareQueueMessage) -> Fut,
        Fut: Future<Output = QueueDisposition>,
        C: Fn() -> bool,
    {
        self.run_with_observer(
            poll_interval,
            shutdown,
            can_pull,
            |event| event.log(),
            process,
        )
        .await;
    }

    /// Polls and processes Queue messages while reporting safe evidence events
    /// to `observe`. The observer never receives a lease ID or credential.
    pub async fn run_with_observer<F, Fut, C, O>(
        &self,
        poll_interval: Duration,
        mut shutdown: watch::Receiver<bool>,
        can_pull: C,
        mut observe: O,
        mut process: F,
    ) where
        F: FnMut(CloudflareQueueMessage) -> Fut,
        Fut: Future<Output = QueueDisposition>,
        C: Fn() -> bool,
        O: FnMut(QueueEvidenceEvent),
    {
        let mut failure_count = 0_u32;
        loop {
            if *shutdown.borrow() {
                return;
            }
            if !wait_for_poll(&mut shutdown, poll_interval).await {
                return;
            }
            if !can_pull() {
                continue;
            }
            match self.pull_one().await {
                Ok(Some(message)) => {
                    failure_count = 0;
                    let queue_message_id = message.id.clone();
                    let (pull_evidence, run_id) = message_pulled_evidence(&message);
                    observe(pull_evidence);
                    let lease_id = message.lease_id.clone();
                    match process(message).await {
                        QueueDisposition::Acknowledge => match self.acknowledge(lease_id).await {
                            Ok(()) => observe(QueueEvidenceEvent::MessageAcknowledged {
                                queue_message_id,
                                run_id,
                            }),
                            Err(error) => {
                                tracing::warn!(
                                    operation = "acknowledge",
                                    queue_message_id = %queue_message_id,
                                    run_id = ?run_id,
                                    error = %error,
                                    delivery_state = "uncertain",
                                    "Cloudflare Queue acknowledgement failed"
                                );
                            }
                        },
                        QueueDisposition::Retry { delay_seconds } => {
                            if let Err(error) = self.retry(lease_id, delay_seconds).await {
                                tracing::warn!(
                                    operation = "retry",
                                    queue_message_id = %queue_message_id,
                                    run_id = ?run_id,
                                    error = %error,
                                    retry_delay_seconds = delay_seconds,
                                    delivery_state = "uncertain",
                                    "Cloudflare Queue retry request failed"
                                );
                            }
                        }
                    }
                }
                Ok(None) => failure_count = 0,
                Err(error) => {
                    failure_count = failure_count.saturating_add(1);
                    // Invalid credentials, malformed API responses, and other
                    // permanent failures stop this poller instead of hot-looping.
                    // Queue delivery remains leased and will become visible again.
                    if !error.is_retryable() {
                        self.metrics
                            .polling_suspensions
                            .fetch_add(1, Ordering::Relaxed);
                        tracing::error!(
                            error = %error,
                            "Cloudflare Queue polling suspended after a permanent failure"
                        );
                        return;
                    }
                    let delay = retry_delay_seconds(failure_count);
                    tracing::warn!(
                        error = %error,
                        retry_delay_seconds = delay,
                        "Cloudflare Queue pull failed; polling will resume after bounded backoff"
                    );
                    if !wait_for_poll(&mut shutdown, Duration::from_secs(u64::from(delay))).await {
                        return;
                    }
                }
            }
        }
    }

    async fn post_ack(
        &self,
        request: &CloudflareAckRequest,
    ) -> Result<CloudflareAckResponse, QueueError> {
        let response = self
            .client
            .request(Method::POST, &self.ack_url)
            .bearer_auth(self.api_token.expose_secret())
            .json(request)
            .send()
            .await
            .map_err(classify_transport)?;
        let bytes = successful_response_bytes(response).await?;
        let response: CloudflareAckResponse =
            serde_json::from_slice(&bytes).map_err(|_| QueueError::Protocol)?;
        if !response.success {
            return Err(QueueError::Rejected);
        }
        Ok(response)
    }
}

fn message_pulled_evidence(
    message: &CloudflareQueueMessage,
) -> (QueueEvidenceEvent, Option<RunId>) {
    let base64_decode_succeeded = message.base64_decode_succeeded();
    let (envelope_decode_succeeded, run_id) = match message.decode_envelope() {
        Ok(envelope) => (true, Some(envelope.run_id)),
        Err(_) => (false, None),
    };
    (
        QueueEvidenceEvent::MessagePulled {
            queue_message_id: message.id.clone(),
            run_id,
            attempts: message.attempts,
            body_type: message_body_type(message),
            base64_decode_succeeded,
            envelope_decode_succeeded,
        },
        run_id,
    )
}

fn message_body_type(message: &CloudflareQueueMessage) -> &'static str {
    match message
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("CF-Content-Type"))
        .and_then(|content_type| content_type.as_str())
    {
        Some("json") => "json",
        Some("bytes") => "bytes",
        Some("text") => "text",
        Some("v8") => "v8",
        Some(_) => "other",
        None => "unknown",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueDisposition {
    Acknowledge,
    Retry { delay_seconds: u32 },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloudflareAckResponse {
    success: bool,
    result: Option<CloudflareAckResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloudflareAckResult {
    ack_count: Option<u64>,
    retry_count: Option<u64>,
}

fn valid_resource_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_QUEUE_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn classify_transport(error: reqwest::Error) -> QueueError {
    if error.is_timeout() {
        QueueError::Timeout
    } else {
        QueueError::Network
    }
}

async fn successful_response_bytes(response: Response) -> Result<Vec<u8>, QueueError> {
    let status = response.status();
    if !status.is_success() {
        return Err(classify_status(status));
    }
    read_limited_body(response).await
}

fn classify_status(status: StatusCode) -> QueueError {
    match status {
        StatusCode::UNAUTHORIZED => QueueError::Unauthorized,
        StatusCode::FORBIDDEN => QueueError::Forbidden,
        StatusCode::TOO_MANY_REQUESTS => QueueError::RateLimited,
        StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT => QueueError::Unavailable,
        _ if status.is_server_error() => QueueError::Unavailable,
        _ => QueueError::Rejected,
    }
}

async fn read_limited_body(mut response: Response) -> Result<Vec<u8>, QueueError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(QueueError::Protocol);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(classify_transport)? {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(QueueError::Protocol);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn wait_for_poll(shutdown: &mut watch::Receiver<bool>, duration: Duration) -> bool {
    if *shutdown.borrow() {
        return false;
    }
    tokio::select! {
        changed = shutdown.changed() => changed.is_ok() && !*shutdown.borrow(),
        _ = tokio::time::sleep(duration) => !*shutdown.borrow(),
    }
}

/// Exponential retry delay with bounded ±25% jitter, capped at 375 seconds.
pub fn retry_delay_seconds(attempt: u32) -> u32 {
    let exponent = attempt.min(9);
    let base = (1_u32 << exponent).min(300);
    let jitter_seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    let percent = 750 + jitter_seed % 501;
    (base.saturating_mul(percent) / 1_000).clamp(1, MAX_RETRY_DELAY_SECONDS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use fossil_core::queue::QueueEnvelope;
    use std::io::{self, Write};
    use std::path::PathBuf;
    use std::sync::Mutex as StdMutex;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::fmt::MakeWriter;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TEST_CLOUDFLARE_TOKEN: &str = "dedicated-cloudflare-token-sentinel";
    const TEST_LEASE_TOKEN: &str = "opaque-lease-token";

    #[derive(Clone, Default)]
    struct LogBuffer(Arc<StdMutex<Vec<u8>>>);

    impl Write for LogBuffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .expect("log buffer lock")
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for LogBuffer {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn mocked_client(server: &MockServer) -> CloudflareQueueClient {
        let client = Client::builder()
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        let message_url = format!(
            "{}/client/v4/accounts/account-123/queues/queue-123/messages",
            server.uri()
        );
        CloudflareQueueClient {
            client,
            pull_url: format!("{message_url}/pull"),
            ack_url: format!("{message_url}/ack"),
            api_token: SecretString::from(TEST_CLOUDFLARE_TOKEN.to_owned()),
            visibility_timeout_ms: 10_000,
            metrics: Arc::new(QueueMetrics::default()),
        }
    }

    #[test]
    fn pulled_plain_json_evidence_records_envelope_without_base64() {
        let message = CloudflareQueueMessage {
            id: QueueMessageId::parse("msg-plain").unwrap(),
            attempts: 1,
            body: include_str!("../../fossil-core/tests/fixtures/queue-v1-valid.json").to_owned(),
            lease_id: QueueLeaseId::parse(TEST_LEASE_TOKEN).unwrap(),
            timestamp_ms: None,
            metadata: Some(serde_json::json!({"CF-Content-Type": "json"})),
        };
        let (event, run_id) = message_pulled_evidence(&message);
        assert!(run_id.is_some());
        assert!(matches!(
            event,
            QueueEvidenceEvent::MessagePulled {
                base64_decode_succeeded: false,
                envelope_decode_succeeded: true,
                ..
            }
        ));
    }

    #[test]
    fn pulled_body_evidence_distinguishes_decode_failures_without_logging_body() {
        let invalid_base64_body = "!raw-body-sentinel!";
        let invalid_base64_message = CloudflareQueueMessage {
            id: QueueMessageId::parse("msg-invalid-base64").unwrap(),
            attempts: 1,
            body: invalid_base64_body.to_owned(),
            lease_id: QueueLeaseId::parse(TEST_LEASE_TOKEN).unwrap(),
            timestamp_ms: None,
            metadata: Some(serde_json::json!({"CF-Content-Type": "json"})),
        };
        let (invalid_base64_event, invalid_base64_run_id) =
            message_pulled_evidence(&invalid_base64_message);
        assert_eq!(invalid_base64_run_id, None);

        let invalid_envelope_body = "not-json-envelope-sentinel";
        let invalid_envelope_message = CloudflareQueueMessage {
            id: QueueMessageId::parse("msg-invalid-envelope").unwrap(),
            attempts: 2,
            body: base64::engine::general_purpose::STANDARD.encode(invalid_envelope_body),
            lease_id: QueueLeaseId::parse(TEST_LEASE_TOKEN).unwrap(),
            timestamp_ms: None,
            metadata: Some(serde_json::json!({"CF-Content-Type": "bytes"})),
        };
        let (invalid_envelope_event, invalid_envelope_run_id) =
            message_pulled_evidence(&invalid_envelope_message);
        assert_eq!(invalid_envelope_run_id, None);

        for (event, expected_body_type) in [
            (&invalid_base64_event, "json"),
            (&invalid_envelope_event, "bytes"),
        ] {
            let QueueEvidenceEvent::MessagePulled {
                body_type,
                envelope_decode_succeeded,
                run_id,
                ..
            } = event
            else {
                panic!("expected pull event, got {event:?}");
            };
            assert_eq!(*body_type, expected_body_type);
            assert!(!*envelope_decode_succeeded);
            assert_eq!(*run_id, None);
        }
        let QueueEvidenceEvent::MessagePulled {
            base64_decode_succeeded,
            ..
        } = &invalid_base64_event
        else {
            unreachable!();
        };
        assert!(!*base64_decode_succeeded);
        let QueueEvidenceEvent::MessagePulled {
            base64_decode_succeeded,
            ..
        } = &invalid_envelope_event
        else {
            unreachable!();
        };
        assert!(*base64_decode_succeeded);

        let log_buffer = LogBuffer::default();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(log_buffer.clone())
            .finish();
        let dispatch = tracing::Dispatch::new(subscriber);
        tracing::dispatcher::with_default(&dispatch, || {
            invalid_base64_event.log();
            invalid_envelope_event.log();
        });
        let safe_log = String::from_utf8(log_buffer.0.lock().unwrap().clone()).unwrap();
        assert!(safe_log.contains("queue_message_id=msg-invalid-base64"));
        assert!(safe_log.contains("body_type=\"json\""));
        assert!(safe_log.contains("body_type=\"bytes\""));
        assert!(safe_log.contains("base64_decode_succeeded=false"));
        assert!(safe_log.contains("base64_decode_succeeded=true"));
        assert!(safe_log.contains("envelope_decode_succeeded=false"));
        assert!(!safe_log.contains(invalid_base64_body));
        assert!(!safe_log.contains(invalid_envelope_body));
        assert!(!safe_log.contains(TEST_CLOUDFLARE_TOKEN));
        assert!(!safe_log.contains(TEST_LEASE_TOKEN));
    }

    #[tokio::test]
    async fn pull_requests_exactly_one_message_and_keeps_lease_identity_separate() {
        let server = MockServer::start().await;
        let response = include_str!("../../fossil-core/tests/fixtures/cloudflare-pull-v1.json");
        Mock::given(method("POST"))
            .and(path(
                "/client/v4/accounts/account-123/queues/queue-123/messages/pull",
            ))
            .and(header(
                "authorization",
                format!("Bearer {TEST_CLOUDFLARE_TOKEN}"),
            ))
            .and(body_json(serde_json::json!({
                "batch_size": 1,
                "visibility_timeout_ms": 10_000
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(response))
            .expect(1)
            .mount(&server)
            .await;

        let client = mocked_client(&server);
        let message = client.pull_one().await.unwrap().unwrap();
        assert_eq!(message.id.as_str(), "msg-0001");
        assert_eq!(message.lease_id.as_str(), "opaque-lease-token");
        assert_eq!(
            message.decode_envelope().unwrap().run_id.to_string(),
            "f8a0c4c5-d628-7b93-a7cf-4b4629a28853"
        );
        assert_eq!(client.metrics().pull_successes, 1);
    }

    #[tokio::test]
    async fn acknowledgement_and_retry_use_cloudflare_lease_operations() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(
                "/client/v4/accounts/account-123/queues/queue-123/messages/ack",
            ))
            .and(body_json(serde_json::json!({
                "acks": [{"lease_id": "lease-1"}],
                "retries": []
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": true,
                "result": {"ackCount": 1, "retryCount": 0}
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(
                "/client/v4/accounts/account-123/queues/queue-123/messages/ack",
            ))
            .and(body_json(serde_json::json!({
                "acks": [],
                "retries": [{"lease_id": "lease-2", "delay_seconds": 30}]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": true,
                "result": {"ackCount": 0, "retryCount": 1}
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mocked_client(&server);
        client
            .acknowledge(QueueLeaseId::parse("lease-1").unwrap())
            .await
            .unwrap();
        client
            .retry(QueueLeaseId::parse("lease-2").unwrap(), 30)
            .await
            .unwrap();
        assert_eq!(client.metrics().ack_attempts, 1);
        assert_eq!(client.metrics().retry_attempts, 1);
    }

    #[tokio::test]
    async fn cloudflare_http_errors_are_classified_without_exposing_remote_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(
                "/client/v4/accounts/account-123/queues/queue-123/messages/pull",
            ))
            .respond_with(ResponseTemplate::new(401).set_body_string("secret response details"))
            .mount(&server)
            .await;

        let client = mocked_client(&server);
        let error = client.pull_one().await.unwrap_err();
        assert_eq!(error, QueueError::Unauthorized);
        assert!(!error.to_string().contains("secret response details"));
        assert_eq!(client.metrics().pull_failures, 1);
    }

    #[tokio::test]
    async fn an_unconfirmed_lease_operation_is_not_reported_as_success() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(
                "/client/v4/accounts/account-123/queues/queue-123/messages/ack",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": true,
                "result": {"ackCount": 0, "retryCount": 0}
            })))
            .mount(&server)
            .await;

        let client = mocked_client(&server);
        assert_eq!(
            client
                .acknowledge(QueueLeaseId::parse("lease-1").unwrap())
                .await,
            Err(QueueError::LeaseNotApplied)
        );
    }

    #[tokio::test]
    async fn polling_loop_processes_before_ack_and_observes_shutdown() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(
                "/client/v4/accounts/account-123/queues/queue-123/messages/pull",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string(include_str!(
                "../../fossil-core/tests/fixtures/cloudflare-pull-v1.json"
            )))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(
                "/client/v4/accounts/account-123/queues/queue-123/messages/ack",
            ))
            .and(body_json(serde_json::json!({
                "acks": [{"lease_id": "opaque-lease-token"}],
                "retries": []
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": true,
                "result": {"ackCount": 1, "retryCount": 0}
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mocked_client(&server);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        client
            .run(
                Duration::from_millis(1),
                shutdown_rx,
                || true,
                move |_message| {
                    let _ = shutdown_tx.send(true);
                    async { QueueDisposition::Acknowledge }
                },
            )
            .await;
        assert_eq!(client.metrics().pull_successes, 1);
        assert_eq!(client.metrics().ack_attempts, 1);
        assert_eq!(client.metrics().ack_failures, 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn local_fake_queue_saves_receipt_and_correlates_pull_completion_and_ack() {
        let server = MockServer::start().await;
        let pull_fixture = include_str!("../../fossil-core/tests/fixtures/cloudflare-pull-v1.json");
        let mut fixture: CloudflarePullResponse = serde_json::from_str(pull_fixture).unwrap();
        {
            let messages = &mut fixture.result.as_mut().unwrap().messages;
            assert_eq!(messages.len(), 1);
            messages[0].metadata = Some(serde_json::json!({"CF-Content-Type": "json"}));
        }
        let pull_fixture = serde_json::to_string(&fixture).unwrap();
        let mut fixture_messages = fixture.result.unwrap().messages.into_iter();
        let fixture_message = fixture_messages.next().unwrap();
        assert!(fixture_messages.next().is_none());
        let envelope_bytes = base64::engine::general_purpose::STANDARD
            .decode(fixture_message.body.as_bytes())
            .unwrap();
        let envelope = QueueEnvelope::parse(&envelope_bytes).unwrap();
        let run_id = envelope.run_id;
        let pushed_body = String::from_utf8(envelope_bytes).unwrap();
        let pulled_body_for_assertion = fixture_message.body.clone();
        let envelope_body_for_assertion = pushed_body.clone();
        let push_request = serde_json::json!({
            "body": pushed_body,
            "content_type": "json"
        });
        let push_response = serde_json::json!({
            "errors": [],
            "messages": [],
            "success": true,
            "result": {
                "metadata": {
                    "metrics": {
                        "backlog_bytes": 512,
                        "backlog_count": 1,
                        "oldest_message_timestamp_ms": 1790942400000_u64
                    }
                }
            }
        });

        Mock::given(method("POST"))
            .and(path(
                "/client/v4/accounts/account-123/queues/queue-123/messages",
            ))
            .and(header(
                "authorization",
                format!("Bearer {TEST_CLOUDFLARE_TOKEN}"),
            ))
            .and(body_json(push_request.clone()))
            .respond_with(ResponseTemplate::new(200).set_body_json(push_response.clone()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(
                "/client/v4/accounts/account-123/queues/queue-123/messages/pull",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string(pull_fixture))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(
                "/client/v4/accounts/account-123/queues/queue-123/messages/ack",
            ))
            .and(body_json(serde_json::json!({
                "acks": [{"lease_id": TEST_LEASE_TOKEN}],
                "retries": []
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": true,
                "result": {"ackCount": 1, "retryCount": 0}
            })))
            .expect(1)
            .mount(&server)
            .await;

        let push_url = format!(
            "{}/client/v4/accounts/account-123/queues/queue-123/messages",
            server.uri()
        );
        let response = Client::new()
            .post(push_url)
            .bearer_auth(TEST_CLOUDFLARE_TOKEN)
            .json(&push_request)
            .send()
            .await
            .unwrap();
        let enqueue_status = response.status().as_u16();
        let enqueue_response: serde_json::Value = response.json().await.unwrap();
        assert_eq!(enqueue_status, 200);
        assert_eq!(enqueue_response, push_response);
        assert_eq!(enqueue_response["success"], true);

        let client = mocked_client(&server);
        let client_for_run = client.clone();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let events = Arc::new(StdMutex::new(Vec::<QueueEvidenceEvent>::new()));
        let process_events = Arc::clone(&events);
        let observer_events = Arc::clone(&events);
        let log_buffer = LogBuffer::default();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(log_buffer.clone())
            .finish();
        let dispatch = tracing::Dispatch::new(subscriber);
        let run_future = async move {
            client_for_run
                .run_with_observer(
                    Duration::from_millis(1),
                    shutdown_rx,
                    || true,
                    move |event| {
                        event.log();
                        observer_events.lock().unwrap().push(event);
                    },
                    move |message| {
                        let process_events = Arc::clone(&process_events);
                        let shutdown_tx = shutdown_tx.clone();
                        async move {
                            let run_id = message.decode_envelope().unwrap().run_id;
                            let event = QueueEvidenceEvent::RunTerminal { run_id };
                            event.log();
                            process_events.lock().unwrap().push(event);
                            let _ = shutdown_tx.send(true);
                            QueueDisposition::Acknowledge
                        }
                    },
                )
                .await;
        };
        run_future.with_subscriber(dispatch).await;

        let events = events.lock().unwrap().clone();
        assert_eq!(
            events.len(),
            3,
            "captured Queue evidence events: {events:?}"
        );
        let pulled = match &events[0] {
            QueueEvidenceEvent::MessagePulled {
                queue_message_id,
                run_id: Some(pulled_run_id),
                body_type,
                base64_decode_succeeded,
                envelope_decode_succeeded,
                ..
            } => {
                assert_eq!(*body_type, "json");
                assert!(*base64_decode_succeeded);
                assert!(*envelope_decode_succeeded);
                (queue_message_id, pulled_run_id)
            }
            event => panic!("unexpected pull evidence: {event:?}"),
        };
        let completed = match &events[1] {
            QueueEvidenceEvent::RunTerminal { run_id } => run_id,
            event => panic!("unexpected completion evidence: {event:?}"),
        };
        let acknowledged = match &events[2] {
            QueueEvidenceEvent::MessageAcknowledged {
                queue_message_id,
                run_id: Some(ack_run_id),
            } => (queue_message_id, ack_run_id),
            event => panic!("unexpected acknowledgement evidence: {event:?}"),
        };
        assert_eq!(*pulled.0, *acknowledged.0);
        assert_eq!(*pulled.1, run_id);
        assert_eq!(*completed, run_id);
        assert_eq!(*acknowledged.1, run_id);
        assert_eq!(pulled.0.as_str(), "msg-0001");
        assert_eq!(client.metrics().ack_attempts, 1);
        assert_eq!(client.metrics().ack_failures, 0);

        let safe_log = String::from_utf8(log_buffer.0.lock().unwrap().clone()).unwrap();
        let safe_events = serde_json::to_string(&events).unwrap();
        assert!(!safe_log.contains(TEST_CLOUDFLARE_TOKEN));
        assert!(!safe_log.contains(TEST_LEASE_TOKEN));
        assert!(!safe_log.contains(&pulled_body_for_assertion));
        assert!(!safe_log.contains(&envelope_body_for_assertion));
        assert!(!safe_events.contains(TEST_CLOUDFLARE_TOKEN));
        assert!(!safe_events.contains(TEST_LEASE_TOKEN));

        let evidence = serde_json::json!({
            "kind": "local_fake_queue_evidence_capture",
            "enqueue": {
                "http_status": enqueue_status,
                "receipt": enqueue_response,
                "run_id": run_id,
            },
            "pull": serde_json::to_value(&events[0]).unwrap(),
            "completion": serde_json::to_value(&events[1]).unwrap(),
            "acknowledgement": {
                "event": serde_json::to_value(&events[2]).unwrap(),
                "confirmed": true,
                "ack_count": 1
            }
        });
        let evidence_json = serde_json::to_vec_pretty(&evidence).unwrap();
        assert!(!String::from_utf8_lossy(&evidence_json).contains(TEST_CLOUDFLARE_TOKEN));
        assert!(!String::from_utf8_lossy(&evidence_json).contains(TEST_LEASE_TOKEN));
        let evidence_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/queue-evidence");
        let evidence_path = evidence_dir.join("local-fake-queue-evidence.json");
        let expected_evidence = evidence_json.clone();
        let saved_evidence = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&evidence_dir)?;
            std::fs::write(&evidence_path, &evidence_json)?;
            std::fs::read(evidence_path)
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(saved_evidence, expected_evidence);
    }

    #[test]
    fn client_config_redacts_tokens_and_rejects_path_unsafe_identifiers() {
        let config = CloudflareQueueConfig::new(
            "account-123",
            "queue-123",
            SecretString::from("secret-cloudflare-token".to_owned()),
            Duration::from_secs(5),
            10_000,
        )
        .unwrap();
        assert!(!format!("{config:?}").contains("secret-cloudflare-token"));
        assert!(
            CloudflareQueueConfig::new(
                "account/123",
                "queue-123",
                SecretString::from("secret-cloudflare-token".to_owned()),
                Duration::from_secs(5),
                10_000,
            )
            .is_err()
        );
    }

    #[test]
    fn default_client_keeps_the_cloudflare_api_origin() {
        let config = CloudflareQueueConfig::new(
            "account-123",
            "queue-123",
            SecretString::from(TEST_CLOUDFLARE_TOKEN.to_owned()),
            Duration::from_secs(5),
            10_000,
        )
        .unwrap();
        let client = CloudflareQueueClient::new(config).unwrap();

        assert_eq!(
            client.pull_url,
            "https://api.cloudflare.com/client/v4/accounts/account-123/queues/queue-123/messages/pull"
        );
        assert_eq!(
            client.ack_url,
            "https://api.cloudflare.com/client/v4/accounts/account-123/queues/queue-123/messages/ack"
        );
    }

    #[tokio::test]
    async fn offline_queue_fixture_uses_the_cloudflare_request_contract() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(
                "/client/v4/accounts/account-123/queues/queue-123/messages/pull",
            ))
            .and(header(
                "authorization",
                "Bearer dedicated-cloudflare-token-sentinel",
            ))
            .and(body_json(serde_json::json!({
                "batch_size": 1,
                "visibility_timeout_ms": 10_000
            })))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"{"success":true,"result":{"messages":[]}}"#,
                "application/json",
            ))
            .expect(1)
            .mount(&server)
            .await;

        let config = CloudflareQueueConfig::new(
            "account-123",
            "queue-123",
            SecretString::from(TEST_CLOUDFLARE_TOKEN.to_owned()),
            Duration::from_secs(5),
            10_000,
        )
        .unwrap()
        .with_offline_fixture_origin(format!("{}/client/v4", server.uri()))
        .unwrap();
        let client = CloudflareQueueClient::new(config).unwrap();

        assert!(client.pull_one().await.unwrap().is_none());
    }

    #[test]
    fn offline_queue_fixture_rejects_nonlocal_or_tls_origins() {
        let config = CloudflareQueueConfig::new(
            "account-123",
            "queue-123",
            SecretString::from(TEST_CLOUDFLARE_TOKEN.to_owned()),
            Duration::from_secs(5),
            10_000,
        )
        .unwrap();

        for origin in [
            "https://queue-fixture:8787/client/v4",
            "http://localhost:8787/client/v4",
            "http://queue-fixture:8787/client/v4",
            "http://api.example.test/client/v4",
            "http://queue-fixture:8787/client/v4?redirect=1",
            "http://queue-fixture:8787/accounts",
        ] {
            assert!(
                config.clone().with_offline_fixture_origin(origin).is_err(),
                "accepted unsafe fixture origin {origin}"
            );
        }
    }

    #[test]
    fn retry_delay_is_exponential_and_bounded_with_jitter() {
        for attempt in 0..32 {
            let delay = retry_delay_seconds(attempt);
            assert!((1..=375).contains(&delay));
        }
    }
}
