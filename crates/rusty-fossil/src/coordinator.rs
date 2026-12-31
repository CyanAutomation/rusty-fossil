use fossil_core::contract::{OperationalEventType, SoyuzRunStatus};
use fossil_core::ids::{ClaimCallbackId, EventId, RunId, WorkerId};
use fossil_core::lifecycle::LocalLifecycleState;
use fossil_core::queue::{
    CloudflareQueueMessage, PublishMode, QueueEnvelope, SoyuzRunRequest, TaskMode,
};
use fossil_gateway::GatewayCostReport;
use fossil_queue::{
    CloudflareQueueClient, QueueDisposition, QueueEvidenceEvent, retry_delay_seconds,
};
use fossil_senku::{
    AgentStageSettings as SenkuStageSettings, DecisionService, ProfileEvaluation,
    PublishMode as SenkuPublishMode, TaskAdmissionInput, TaskMode as SenkuTaskMode,
};
#[cfg(feature = "test-support")]
use fossil_soyuz::FleetAssignment;
use fossil_soyuz::{
    CallbackDeliveryAuthorization, CancelledCallback, CompletedCallback, FailedCallback,
    ManagedQueueAssignment, OperationalEvent, SoyuzApi, SoyuzClientError, SoyuzRunRead,
    StartedAuthorization, StartedRequest, WorkerClaimRequest,
};
#[cfg(feature = "test-support")]
use fossil_storage::ManagedAssignmentProvenance;
use fossil_storage::{
    CallbackEnqueueResult, CallbackOutboxRecord, CallbackPayload, ExecutionDescriptor,
    RecoveryAction, SqliteStore, StoreError, WorkloadKind, callback_retry_deadline_ms,
};
use fossil_supervisor::SupervisorIpcClient;
use fossil_workspace::{TESTACODA_REPOSITORY_URL, TESTACODA_TASK_PROMPT};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use thiserror::Error;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const GATEWAY_COST_EVENT_NAMESPACE: Uuid =
    Uuid::from_u128(0x3254_5bc1_4103_5b77_9c25_a738_86c4_77e1);

fn gateway_cost_event_id(run_id: RunId) -> EventId {
    let mut bytes =
        (run_id.as_uuid().as_u128() ^ GATEWAY_COST_EVENT_NAMESPACE.as_u128()).to_be_bytes();
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let stable = Uuid::from_bytes(bytes);
    EventId::parse(&stable.to_string()).expect("derived UUID is valid")
}

#[derive(Debug, Error)]
pub enum GatewayCostReportError {
    #[error("gateway cost report is incomplete or invalid")]
    InvalidReport,
    #[error("system clock is unavailable for the gateway cost report")]
    ClockUnavailable,
    #[error("run is not authorized for a gateway cost event")]
    Unauthorized,
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Soyuz(#[from] SoyuzClientError),
    #[error("gateway cost report could not be encoded")]
    Encode,
}
use tokio::sync::{Mutex as AsyncMutex, watch};

#[derive(Default)]
struct CoordinatorMetrics {
    message_validation_failures: AtomicU64,
    duplicate_deliveries: AtomicU64,
    claim_successes: AtomicU64,
    claim_conflicts: AtomicU64,
    start_successes: AtomicU64,
    start_failures: AtomicU64,
    recovery_operations: AtomicU64,
    callbacks_attempted: AtomicU64,
    callbacks_delivered: AtomicU64,
    callbacks_retried: AtomicU64,
    callbacks_blocked: AtomicU64,
    senku_task_admission_attempts: AtomicU64,
    senku_task_admission_successes: AtomicU64,
    senku_task_admission_degraded: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvelopeSource {
    QueueDelivery,
    Recovery,
    ManagedAssignment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProcessDecision {
    disposition: QueueDisposition,
    reason: &'static str,
}

impl ProcessDecision {
    fn acknowledge(reason: &'static str) -> Self {
        Self {
            disposition: QueueDisposition::Acknowledge,
            reason,
        }
    }

    fn retry(reason: &'static str, attempts: u32) -> Self {
        Self {
            disposition: retry_for(attempts),
            reason,
        }
    }

    fn retry_after(reason: &'static str, delay_seconds: u32) -> Self {
        Self {
            disposition: QueueDisposition::Retry { delay_seconds },
            reason,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoordinatorMetricsSnapshot {
    pub message_validation_failures: u64,
    pub duplicate_deliveries: u64,
    pub claim_successes: u64,
    pub claim_conflicts: u64,
    pub start_successes: u64,
    pub start_failures: u64,
    pub recovery_operations: u64,
    pub callbacks_attempted: u64,
    pub callbacks_delivered: u64,
    pub callbacks_retried: u64,
    pub callbacks_blocked: u64,
    pub senku_task_admission_attempts: u64,
    pub senku_task_admission_successes: u64,
    pub senku_task_admission_degraded: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallbackReplaySummary {
    pub attempted: u64,
    pub delivered: u64,
    pub retried: u64,
    pub blocked: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryOutcome {
    Recovered,
    AwaitingSoyuz,
    OwnedElsewhere,
    CancellationPending,
    TerminalReconciled,
    AmbiguousExecution,
    ManualReviewRequired,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecoverySummary {
    pub inspected: u64,
    pub recovered: u64,
    pub awaiting_soyuz: u64,
    pub owned_elsewhere: u64,
    pub cancellation_pending: u64,
    pub terminal_reconciled: u64,
    pub ambiguous_execution: u64,
    pub manual_review_required: u64,
}

/// Owns the single Soyuz authorization path from a validated Queue message to
/// a durable descriptor, claim, and start authorization. This coordinator is
/// constructed by the controller when its Soyuz worker credentials are present.
/// Queue polling remains separately gated by the controlled-intake setting.
pub struct AuthorizationCoordinator {
    soyuz: Arc<dyn SoyuzApi>,
    store: SqliteStore,
    worker_id: WorkerId,
    metrics: Arc<CoordinatorMetrics>,
    processing_lock: Arc<AsyncMutex<()>>,
    decision_service: Option<Arc<dyn DecisionService>>,
    supervisor_client: Option<SupervisorIpcClient>,
    workload_kind: WorkloadKind,
    #[cfg(feature = "test-support")]
    managed_fleet_synthetic_fixture_enabled: bool,
    testacoda_pilot_enabled: bool,
    testacoda_pr_enabled: bool,
    testacoda_pr_v2_enabled: bool,
    testacoda_pr_v3_enabled: bool,
    testacoda_pr_v4_enabled: bool,
    testacoda_approval_file: Option<PathBuf>,
    #[cfg(feature = "test-support")]
    pi_fixture_pilot_repository_url: Option<String>,
    #[cfg(feature = "test-support")]
    pi_fixture_pilot_prompt: Option<String>,
    #[cfg(feature = "test-support")]
    pi_fixture_pilot_publish_mode: Option<PublishMode>,
}

impl AuthorizationCoordinator {
    pub fn new(soyuz: Arc<dyn SoyuzApi>, store: SqliteStore, worker_id: WorkerId) -> Self {
        Self {
            soyuz,
            store,
            worker_id,
            metrics: Arc::new(CoordinatorMetrics::default()),
            processing_lock: Arc::new(AsyncMutex::new(())),
            decision_service: None,
            supervisor_client: None,
            workload_kind: WorkloadKind::PiCodingV1,
            #[cfg(feature = "test-support")]
            managed_fleet_synthetic_fixture_enabled: false,
            testacoda_pilot_enabled: false,
            testacoda_pr_enabled: false,
            testacoda_pr_v2_enabled: false,
            testacoda_pr_v3_enabled: false,
            testacoda_pr_v4_enabled: false,
            testacoda_approval_file: None,
            #[cfg(feature = "test-support")]
            pi_fixture_pilot_repository_url: None,
            #[cfg(feature = "test-support")]
            pi_fixture_pilot_prompt: None,
            #[cfg(feature = "test-support")]
            pi_fixture_pilot_publish_mode: None,
        }
    }

    /// Selects the synthetic workload only in Docker integration-test builds.
    /// Production Queue deliveries cannot select or enable synthetic success.
    #[cfg(feature = "test-support")]
    pub fn with_synthetic_workload_for_test(mut self) -> Self {
        self.workload_kind = WorkloadKind::Synthetic;
        self
    }

    /// Enables the isolated Pi fixture path only for one exact test prompt and
    /// the existing allowlisted repository. It cannot be selected by Queue
    /// fields and is unavailable in production builds.
    #[cfg(feature = "test-support")]
    pub fn with_pi_fixture_pilot_for_test(
        mut self,
        repository_url: impl Into<String>,
        task_prompt: impl Into<String>,
    ) -> Self {
        self.workload_kind = WorkloadKind::PiCodingV1;
        self.pi_fixture_pilot_repository_url = Some(repository_url.into());
        self.pi_fixture_pilot_prompt = Some(task_prompt.into());
        self.pi_fixture_pilot_publish_mode = Some(PublishMode::Pr);
        self
    }

    /// Enables the same isolated Pi fixture with all publication disabled.
    #[cfg(feature = "test-support")]
    pub fn with_pi_fixture_pilot_without_publication_for_test(
        mut self,
        repository_url: impl Into<String>,
        task_prompt: impl Into<String>,
    ) -> Self {
        self.workload_kind = WorkloadKind::PiCodingV1;
        self.pi_fixture_pilot_repository_url = Some(repository_url.into());
        self.pi_fixture_pilot_prompt = Some(task_prompt.into());
        self.pi_fixture_pilot_publish_mode = Some(PublishMode::None);
        self
    }

    /// Enables only the fixed local Pi fixture for signed managed assignments.
    /// The fixture has publication disabled and is compiled only in
    /// test-support qualification builds.
    #[cfg(feature = "test-support")]
    pub fn with_managed_fleet_synthetic_fixture_for_test(mut self) -> Self {
        self.workload_kind = WorkloadKind::PiCodingV1;
        self.managed_fleet_synthetic_fixture_enabled = true;
        self.pi_fixture_pilot_repository_url =
            Some(fossil_workspace::TEST_PI_FIXTURE_REPOSITORY_URL.to_owned());
        self.pi_fixture_pilot_prompt =
            Some(fossil_workspace::TEST_PI_FIXTURE_TASK_PROMPT.to_owned());
        self.pi_fixture_pilot_publish_mode = Some(PublishMode::None);
        self
    }

    /// Attaches the optional advisory integration. Its output is recorded only
    /// as service telemetry and is never an authorization input.
    pub fn with_decision_service(mut self, service: Arc<dyn DecisionService>) -> Self {
        self.decision_service = Some(service);
        self
    }

    /// Opts an explicitly constructed coordinator into the isolated synthetic
    /// supervisor handoff. Production startup remains disabled until a caller
    /// deliberately supplies this authenticated local client.
    pub fn with_supervisor_client(mut self, client: SupervisorIpcClient) -> Self {
        self.supervisor_client = Some(client);
        self
    }

    #[cfg(feature = "test-support")]
    fn trusted_managed_fixture_recovery(
        &self,
        envelope: &QueueEnvelope,
        assignment: Option<&ManagedQueueAssignment>,
    ) -> bool {
        let Some(assignment) = assignment else {
            return false;
        };
        let Ok(Some(descriptor)) = self.store.execution_descriptor(envelope.run_id) else {
            return false;
        };
        let Some(provenance) = descriptor.managed_assignment_provenance.as_ref() else {
            return false;
        };
        let Ok(claim_expires_at) = OffsetDateTime::parse(&provenance.claim_expires_at, &Rfc3339)
        else {
            return false;
        };
        let Ok(request_hash) = FleetAssignment::canonical_request_hash(&descriptor.request) else {
            return false;
        };
        let Ok(record) = self.store.get_run(envelope.run_id) else {
            return false;
        };
        descriptor.contract_version == envelope.contract_version
            && descriptor.run_id == envelope.run_id
            && descriptor.created_at == envelope.created_at
            && descriptor.correlation_id == envelope.correlation_id
            && descriptor.request_id == envelope.request_id
            && descriptor.request == envelope.request
            && assignment.envelope == *envelope
            && assignment.claim_callback_id == provenance.claim_callback_id
            && assignment.claim_expires_at == claim_expires_at
            && provenance.request_hash == request_hash
            && record
                .claim_callback_id
                .is_none_or(|claim| claim == provenance.claim_callback_id)
    }

    /// Enables only the fixed Testacoda README pilot. Queue values are
    /// checked against release-owned repository, task, and publication rules.
    /// Panics if the PR profile was already enabled.
    pub fn with_testacoda_pilot(mut self) -> Self {
        assert!(
            !self.testacoda_pr_enabled
                && !self.testacoda_pr_v2_enabled
                && !self.testacoda_pr_v3_enabled
                && !self.testacoda_pr_v4_enabled,
            "testacoda_pr and testacoda_pilot are mutually exclusive"
        );
        self.workload_kind = WorkloadKind::PiCodingV1;
        self.testacoda_pilot_enabled = true;
        self
    }

    /// Enable the fixed, independently validated Testacoda PR profile.
    /// Panics if the publication-off pilot was already enabled.
    pub fn with_testacoda_pr(mut self) -> Self {
        assert!(
            !self.testacoda_pilot_enabled
                && !self.testacoda_pr_v2_enabled
                && !self.testacoda_pr_v3_enabled
                && !self.testacoda_pr_v4_enabled,
            "testacoda_pr and testacoda_pilot are mutually exclusive"
        );
        self.workload_kind = WorkloadKind::PiCodingV1;
        self.testacoda_pr_enabled = true;
        self
    }

    /// Enable only the separately versioned API link PR policy.
    pub fn with_testacoda_pr_v2(mut self) -> Self {
        assert!(
            !self.testacoda_pilot_enabled
                && !self.testacoda_pr_enabled
                && !self.testacoda_pr_v3_enabled
                && !self.testacoda_pr_v4_enabled,
            "Testacoda profiles are mutually exclusive"
        );
        self.workload_kind = WorkloadKind::PiCodingV1;
        self.testacoda_pr_v2_enabled = true;
        self
    }

    /// The supervisor additionally requires an operator-owned per-run approval.
    pub fn with_testacoda_pr_v3(mut self, approval_file: PathBuf) -> Self {
        assert!(
            !self.testacoda_pilot_enabled
                && !self.testacoda_pr_enabled
                && !self.testacoda_pr_v2_enabled
                && !self.testacoda_pr_v4_enabled,
            "Testacoda profiles are mutually exclusive"
        );
        self.workload_kind = WorkloadKind::PiCodingV1;
        self.testacoda_pr_v3_enabled = true;
        self.testacoda_approval_file = Some(approval_file);
        self
    }

    pub fn with_testacoda_pr_v4(mut self, approval_file: PathBuf) -> Self {
        assert!(
            !self.testacoda_pilot_enabled
                && !self.testacoda_pr_enabled
                && !self.testacoda_pr_v2_enabled
                && !self.testacoda_pr_v3_enabled,
            "Testacoda profiles are mutually exclusive"
        );
        self.workload_kind = WorkloadKind::PiCodingV1;
        self.testacoda_pr_v4_enabled = true;
        self.testacoda_approval_file = Some(approval_file);
        self
    }

    pub fn metrics(&self) -> CoordinatorMetricsSnapshot {
        CoordinatorMetricsSnapshot {
            message_validation_failures: self
                .metrics
                .message_validation_failures
                .load(Ordering::Relaxed),
            duplicate_deliveries: self.metrics.duplicate_deliveries.load(Ordering::Relaxed),
            claim_successes: self.metrics.claim_successes.load(Ordering::Relaxed),
            claim_conflicts: self.metrics.claim_conflicts.load(Ordering::Relaxed),
            start_successes: self.metrics.start_successes.load(Ordering::Relaxed),
            start_failures: self.metrics.start_failures.load(Ordering::Relaxed),
            recovery_operations: self.metrics.recovery_operations.load(Ordering::Relaxed),
            callbacks_attempted: self.metrics.callbacks_attempted.load(Ordering::Relaxed),
            callbacks_delivered: self.metrics.callbacks_delivered.load(Ordering::Relaxed),
            callbacks_retried: self.metrics.callbacks_retried.load(Ordering::Relaxed),
            callbacks_blocked: self.metrics.callbacks_blocked.load(Ordering::Relaxed),
            senku_task_admission_attempts: self
                .metrics
                .senku_task_admission_attempts
                .load(Ordering::Relaxed),
            senku_task_admission_successes: self
                .metrics
                .senku_task_admission_successes
                .load(Ordering::Relaxed),
            senku_task_admission_degraded: self
                .metrics
                .senku_task_admission_degraded
                .load(Ordering::Relaxed),
        }
    }

    /// Persist one complete broker cost report as Soyuz operational metadata.
    /// The deterministic event ID makes retries idempotent; callers must
    /// enqueue this while Soyuz still accepts progress events for the run.
    pub async fn enqueue_gateway_cost_report(
        &self,
        run_id: RunId,
        report: GatewayCostReport,
    ) -> Result<CallbackEnqueueResult, GatewayCostReportError> {
        if report.currency != "USD"
            || report.source != "cloudflare_ai_gateway"
            || !report.estimated_cost_usd.is_finite()
            || report.estimated_cost_usd < 0.0
            || !report.complete
            || report.pending_request_count != 0
            || report.priced_request_count != report.request_count
        {
            return Err(GatewayCostReportError::InvalidReport);
        }

        let local = self.store.get_run(run_id)?;
        let claim_callback_id = local
            .claim_callback_id
            .filter(|_| local.worker_id == self.worker_id && local.start_authorized)
            .ok_or(GatewayCostReportError::Unauthorized)?;
        if matches!(
            local.lifecycle_state,
            LocalLifecycleState::ExecutionTerminal
        ) {
            return Err(GatewayCostReportError::Unauthorized);
        }

        let canonical = self
            .soyuz
            .get_fenced_run(run_id, &self.worker_id, claim_callback_id)
            .await?;
        if canonical.run_id != run_id
            || !matches!(
                canonical.status,
                SoyuzRunStatus::Running | SoyuzRunStatus::CancelRequested
            )
            || canonical.worker_id.as_ref() != Some(&self.worker_id)
            || canonical.claim_callback_id != Some(claim_callback_id)
        {
            return Err(GatewayCostReportError::Unauthorized);
        }

        let mut payload =
            serde_json::to_value(report).map_err(|_| GatewayCostReportError::Encode)?;
        payload["kind"] = serde_json::Value::String("ai_gateway_cost".to_owned());
        let event_id = gateway_cost_event_id(run_id);
        self.store
            .enqueue_callback(CallbackOutboxRecord::new(
                event_id,
                run_id,
                CallbackPayload::Event {
                    event_type: OperationalEventType::ProgressUpdate,
                    worker_id: self.worker_id.clone(),
                    claim_callback_id,
                    stage: Some("inference".to_owned()),
                    step: Some("cost_report".to_owned()),
                    timestamp_ms: gateway_cost_report_timestamp_ms(std::time::SystemTime::now())?,
                    payload,
                },
            ))
            .map_err(GatewayCostReportError::Store)
    }

    /// Replays durable callback intents independently from Queue intake and
    /// execution-slot capacity. IDs and payloads always come from SQLite.
    pub async fn replay_pending_callbacks(&self, limit: usize) -> CallbackReplaySummary {
        let mut summary = CallbackReplaySummary::default();
        let callbacks = match self.store.pending_callbacks() {
            Ok(callbacks) => callbacks,
            Err(_) => return summary,
        };
        for callback in callbacks.into_iter().take(limit) {
            let now = now_ms();
            let retry_at = callback_retry_deadline_ms(
                now,
                callback.attempts.saturating_add(1),
                callback.event_id,
            );
            if self
                .store
                .begin_callback_attempt(callback.event_id, now, retry_at)
                .is_err()
            {
                continue;
            }
            summary.attempted += 1;
            self.metrics
                .callbacks_attempted
                .fetch_add(1, Ordering::Relaxed);
            match self.deliver_callback(&callback).await {
                Ok(authorization) => {
                    if self.store.mark_callback_delivered(authorization).is_ok() {
                        summary.delivered += 1;
                        self.metrics
                            .callbacks_delivered
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(error) if error.is_retryable() => {
                    let class = callback_error_class(&error);
                    let _ = self
                        .store
                        .defer_callback(callback.event_id, class, retry_at);
                    summary.retried += 1;
                    self.metrics
                        .callbacks_retried
                        .fetch_add(1, Ordering::Relaxed);
                }
                Err(error) => {
                    let class = callback_error_class(&error);
                    let _ = self.store.block_callback(callback.event_id, class);
                    summary.blocked += 1;
                    self.metrics
                        .callbacks_blocked
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        summary
    }

    async fn deliver_callback(
        &self,
        record: &CallbackOutboxRecord,
    ) -> Result<CallbackDeliveryAuthorization, SoyuzClientError> {
        let authorization = match &record.payload {
            CallbackPayload::Event {
                event_type,
                worker_id,
                claim_callback_id,
                stage,
                step,
                timestamp_ms,
                payload,
            } => {
                let event = OperationalEvent {
                    run_id: record.run_id,
                    event_id: record.event_id,
                    worker_id: worker_id.clone(),
                    claim_callback_id: Some(*claim_callback_id),
                    event_type: *event_type,
                    stage: stage.clone(),
                    step: step.clone(),
                    timestamp: Some(format_timestamp_ms(*timestamp_ms)?),
                    payload: Some(payload.clone()),
                };
                if *event_type == OperationalEventType::Heartbeat {
                    self.soyuz.heartbeat(event).await?
                } else {
                    self.soyuz.event(event).await?
                }
            }
            CallbackPayload::Heartbeat {
                worker_id,
                claim_callback_id,
                timestamp_ms,
            } => {
                self.soyuz
                    .heartbeat(OperationalEvent {
                        run_id: record.run_id,
                        event_id: record.event_id,
                        worker_id: worker_id.clone(),
                        claim_callback_id: Some(*claim_callback_id),
                        event_type: OperationalEventType::Heartbeat,
                        stage: None,
                        step: None,
                        timestamp: Some(format_timestamp_ms(*timestamp_ms)?),
                        payload: None,
                    })
                    .await?
            }
            CallbackPayload::Completed {
                worker_id,
                claim_callback_id,
                completed_at_ms,
                exit_code,
                summary,
                published_url,
                changed_file_count,
                outcome_summary,
            } => {
                self.soyuz
                    .completed(CompletedCallback {
                        run_id: record.run_id,
                        callback_id: record.event_id,
                        worker_id: worker_id.clone(),
                        claim_callback_id: Some(*claim_callback_id),
                        completed_at: Some(format_timestamp_ms(*completed_at_ms)?),
                        exit_code: *exit_code,
                        summary: summary.clone(),
                        published_url: published_url
                            .as_deref()
                            .map(url::Url::parse)
                            .transpose()
                            .map_err(|_| SoyuzClientError::InvalidRequest)?,
                        changed_file_count: *changed_file_count,
                        outcome_summary: outcome_summary.clone(),
                    })
                    .await?
            }
            CallbackPayload::Failed {
                worker_id,
                claim_callback_id,
                completed_at_ms,
                exit_code,
                failure_class,
                failure_message,
                outcome_summary,
            } => {
                self.soyuz
                    .failed(FailedCallback {
                        run_id: record.run_id,
                        callback_id: record.event_id,
                        worker_id: worker_id.clone(),
                        claim_callback_id: Some(*claim_callback_id),
                        completed_at: Some(format_timestamp_ms(*completed_at_ms)?),
                        exit_code: *exit_code,
                        failure_class: failure_class.clone(),
                        failure_message: failure_message.clone(),
                        outcome_summary: outcome_summary.clone(),
                    })
                    .await?
            }
            CallbackPayload::Cancelled {
                worker_id,
                claim_callback_id,
                completed_at_ms,
                exit_code,
                reason,
                outcome_summary,
            } => {
                self.soyuz
                    .cancelled(CancelledCallback {
                        run_id: record.run_id,
                        callback_id: record.event_id,
                        worker_id: worker_id.clone(),
                        claim_callback_id: Some(*claim_callback_id),
                        completed_at: Some(format_timestamp_ms(*completed_at_ms)?),
                        exit_code: *exit_code,
                        reason: reason.clone(),
                        outcome_summary: outcome_summary.clone(),
                    })
                    .await?
            }
        };
        Ok(authorization)
    }

    /// Polling remains opt-in. Capacity and unresolved local recovery state are
    /// checked before every one-message Cloudflare pull.
    pub async fn run(
        self: Arc<Self>,
        queue: &CloudflareQueueClient,
        poll_interval: Duration,
        shutdown: watch::Receiver<bool>,
    ) {
        let queue_loop = Arc::clone(&self).run_queue(queue, poll_interval, shutdown.clone());
        let recovery_loop = self.run_recovery(poll_interval, shutdown);
        tokio::join!(queue_loop, recovery_loop);
    }

    /// Runs durable recovery and callback replay without pulling new Queue
    /// deliveries. This stays active while intake is paused.
    pub async fn run_recovery(
        self: Arc<Self>,
        interval: Duration,
        shutdown: watch::Receiver<bool>,
    ) {
        RecoveryManager::new(self).run(interval, shutdown).await;
    }

    /// Starts only Queue polling. The caller must select this explicitly after
    /// the isolated controlled-Queue configuration has been reviewed.
    pub async fn run_queue(
        self: Arc<Self>,
        queue: &CloudflareQueueClient,
        poll_interval: Duration,
        shutdown: watch::Receiver<bool>,
    ) {
        let store = self.store.clone();
        let coordinator = Arc::clone(&self);
        queue
            .run_with_observer(
                poll_interval,
                shutdown,
                move || store.intake_capacity_available().unwrap_or(false),
                |event| event.log(),
                move |message| {
                    let coordinator = Arc::clone(&coordinator);
                    async move { coordinator.process(message).await }
                },
            )
            .await;
    }

    /// Processes one leased delivery. The Queue layer performs the returned
    /// ack/retry operation; this method never treats Queue data as authorization.
    pub async fn process(&self, message: CloudflareQueueMessage) -> QueueDisposition {
        self.process_with_reason(message).await.disposition
    }

    /// Exposes the same decision to the isolated process integration test.
    #[cfg(feature = "test-support")]
    pub async fn process_with_test_diagnostics(
        &self,
        message: CloudflareQueueMessage,
    ) -> (QueueDisposition, &'static str) {
        let decision = self.process_with_reason(message).await;
        (decision.disposition, decision.reason)
    }

    async fn process_with_reason(&self, message: CloudflareQueueMessage) -> ProcessDecision {
        let _guard = self.processing_lock.lock().await;
        let queue_message_id = message.id.clone();
        let attempts = message.attempts;
        let (decision, run_id) = match message.decode_envelope() {
            Ok(envelope) => {
                let run_id = envelope.run_id;
                (
                    self.process_envelope(envelope, attempts, EnvelopeSource::QueueDelivery, None)
                        .await,
                    Some(run_id),
                )
            }
            Err(_) => {
                self.metrics
                    .message_validation_failures
                    .fetch_add(1, Ordering::Relaxed);
                (
                    ProcessDecision::retry("envelope_decode_failed", attempts),
                    None,
                )
            }
        };
        tracing::info!(
            queue_event = "processing_disposition",
            queue_message_id = %queue_message_id,
            run_id = ?run_id,
            disposition = ?decision.disposition,
            disposition_reason = decision.reason,
            "Queue message processing reached a disposition"
        );
        decision
    }

    /// Processes one signed Soyuz reservation. The returned claim fence is
    /// reconciled against canonical state and never submitted through the
    /// legacy per-run claim route.
    pub async fn process_managed_assignment(
        &self,
        assignment: ManagedQueueAssignment,
    ) -> QueueDisposition {
        let _guard = self.processing_lock.lock().await;
        let run_id = assignment.envelope.run_id;
        let decision = self
            .process_envelope(
                assignment.envelope.clone(),
                0,
                EnvelopeSource::ManagedAssignment,
                Some(assignment),
            )
            .await;
        tracing::info!(
            managed_assignment = true,
            run_id = %run_id,
            disposition = ?decision.disposition,
            disposition_reason = decision.reason,
            "Managed assignment reached a local lifecycle disposition"
        );
        decision.disposition
    }

    async fn process_envelope(
        &self,
        envelope: QueueEnvelope,
        attempts: u32,
        source: EnvelopeSource,
        managed_assignment: Option<ManagedQueueAssignment>,
    ) -> ProcessDecision {
        let run_id = envelope.run_id;
        let current_time = now_ms();
        if envelope.is_expired_at(current_time) {
            let _ = self.store.purge_expired_records(current_time);
            return ProcessDecision::acknowledge("envelope_expired");
        }
        #[cfg(feature = "test-support")]
        if self.managed_fleet_synthetic_fixture_enabled
            && (!match source {
                EnvelopeSource::ManagedAssignment => managed_assignment
                    .as_ref()
                    .is_some_and(|assignment| assignment.envelope == envelope),
                EnvelopeSource::Recovery => {
                    self.trusted_managed_fixture_recovery(&envelope, managed_assignment.as_ref())
                }
                EnvelopeSource::QueueDelivery => false,
            } || !test_pilot_request_matches(
                &envelope.request,
                fossil_workspace::TEST_PI_FIXTURE_REPOSITORY_URL,
                fossil_workspace::TEST_PI_FIXTURE_TASK_PROMPT,
                &PublishMode::None,
            ))
        {
            return ProcessDecision::acknowledge("managed_fleet_fixture_scope_mismatch");
        }
        if self.testacoda_pr_enabled
            && !fossil_workspace::testacoda_pr_request_matches(&envelope.request)
        {
            return ProcessDecision::acknowledge("testacoda_pr_scope_mismatch");
        }
        if self.testacoda_pr_v2_enabled
            && !fossil_workspace::testacoda_pr_v2_request_matches(&envelope.request)
        {
            return ProcessDecision::acknowledge("testacoda_pr_v2_scope_mismatch");
        }
        if self.testacoda_pr_v3_enabled || self.testacoda_pr_v4_enabled {
            // Check the operator-owned approval before any claim or start.
            let policy = if self.testacoda_pr_v4_enabled {
                fossil_workspace::TestacodaPrPolicy::PortfolioV4
            } else {
                fossil_workspace::TestacodaPrPolicy::ApiV3
            };
            if !policy.matches(&envelope.request) {
                return ProcessDecision::acknowledge("testacoda_pr_scope_mismatch");
            }
            let approval = self.testacoda_approval_file.as_deref().and_then(|path| {
                if self.testacoda_pr_v4_enabled {
                    fossil_supervisor::TaskApproval::read_portfolio_v4(path).ok()
                } else {
                    fossil_supervisor::TaskApproval::read(path).ok()
                }
            });
            let Some(approval) = approval else {
                return ProcessDecision::retry(
                    if self.testacoda_pr_v4_enabled {
                        "testacoda_pr_v4_approval_unavailable"
                    } else {
                        "testacoda_pr_v3_approval_unavailable"
                    },
                    attempts,
                );
            };
            if !approval.matches_run(run_id) {
                return ProcessDecision::acknowledge(if self.testacoda_pr_v4_enabled {
                    "testacoda_pr_v4_approval_mismatch"
                } else {
                    "testacoda_pr_v3_approval_mismatch"
                });
            }
        }
        if self.testacoda_pilot_enabled && !testacoda_pilot_request_matches(&envelope.request) {
            return ProcessDecision::acknowledge("testacoda_pilot_scope_mismatch");
        }
        #[cfg(feature = "test-support")]
        if let Some(prompt) = self.pi_fixture_pilot_prompt.as_deref() {
            let Some(repository_url) = self.pi_fixture_pilot_repository_url.as_deref() else {
                return ProcessDecision::acknowledge("test_pilot_repository_scope_missing");
            };
            let Some(publish_mode) = self.pi_fixture_pilot_publish_mode.as_ref() else {
                return ProcessDecision::acknowledge("test_pilot_publish_mode_missing");
            };
            if !test_pilot_request_matches(&envelope.request, repository_url, prompt, publish_mode)
            {
                return ProcessDecision::acknowledge("test_pilot_request_scope_mismatch");
            }
        }
        #[cfg(feature = "test-support")]
        let explicit_test_pilot = self.testacoda_pilot_enabled
            || self.testacoda_pr_enabled
            || self.testacoda_pr_v2_enabled
            || self.testacoda_pr_v3_enabled
            || self.testacoda_pr_v4_enabled
            || self.pi_fixture_pilot_prompt.is_some();
        #[cfg(not(feature = "test-support"))]
        let explicit_test_pilot = self.testacoda_pilot_enabled
            || self.testacoda_pr_enabled
            || self.testacoda_pr_v2_enabled
            || self.testacoda_pr_v3_enabled
            || self.testacoda_pr_v4_enabled;
        if self.supervisor_client.is_some()
            && !fossil_supervisor::supports_workload(self.workload_kind)
            && !explicit_test_pilot
            && self.store.get_run(run_id).is_err()
        {
            // Do not claim/start a new canonical run when its selected
            // workload cannot execute on this supervisor build. Existing
            // durable runs continue through recovery below.
            return ProcessDecision::retry("supervisor_workload_unsupported", attempts);
        }
        let (mut record, newly_observed) = match self.store.get_run(run_id) {
            Ok(record) => {
                if source == EnvelopeSource::QueueDelivery {
                    self.metrics
                        .duplicate_deliveries
                        .fetch_add(1, Ordering::Relaxed);
                }
                (record, false)
            }
            Err(fossil_storage::StoreError::RunNotFound) => {
                let canonical_created_at_ms = match envelope.created_at_unix_ms() {
                    Ok(created_at_ms) => created_at_ms,
                    Err(_) => return ProcessDecision::acknowledge("envelope_created_at_invalid"),
                };
                match self.store.observe_run_at(
                    run_id,
                    self.worker_id.clone(),
                    canonical_created_at_ms,
                ) {
                    Ok(record) => (record, true),
                    Err(_) => return ProcessDecision::retry("run_observation_failed", attempts),
                }
            }
            Err(_) => return ProcessDecision::retry("run_lookup_failed", attempts),
        };
        if record.recovery_action == RecoveryAction::ManualReview {
            return ProcessDecision::acknowledge("run_manual_review_required");
        }
        if record.recovery_action == RecoveryAction::AmbiguousExecution {
            return ProcessDecision::acknowledge("run_ambiguous_execution");
        }
        if record.worker_id != self.worker_id {
            let _ = self
                .store
                .record_recovery_action(run_id, RecoveryAction::ManualReview);
            return ProcessDecision::acknowledge("run_owned_by_different_worker");
        }
        if record.lifecycle_state == LocalLifecycleState::ExecutionTerminal {
            return ProcessDecision::acknowledge("run_already_terminal");
        }

        if record.lifecycle_state == LocalLifecycleState::QueueObserved {
            record = match self
                .store
                .transition(run_id, LocalLifecycleState::MessageValidated)
            {
                Ok(record) => record,
                Err(_) => {
                    return ProcessDecision::retry("message_validated_transition_failed", attempts);
                }
            };
        }
        let mut descriptor = if source == EnvelopeSource::Recovery {
            self.store
                .execution_descriptor(run_id)
                .ok()
                .flatten()
                .unwrap_or_else(|| ExecutionDescriptor::from(&envelope))
        } else {
            ExecutionDescriptor::from(&envelope)
        };
        descriptor.workload_kind = self.workload_kind;
        #[cfg(feature = "test-support")]
        if self.managed_fleet_synthetic_fixture_enabled
            && source == EnvelopeSource::ManagedAssignment
        {
            let Some(assignment) = managed_assignment.as_ref() else {
                return ProcessDecision::acknowledge("managed_assignment_provenance_missing");
            };
            let Ok(request_hash) = FleetAssignment::canonical_request_hash(&envelope.request)
            else {
                return self.require_manual_review(
                    run_id,
                    attempts,
                    "managed_assignment_provenance_hash_failed",
                );
            };
            let Ok(claim_expires_at) = assignment.claim_expires_at.format(&Rfc3339) else {
                return self.require_manual_review(
                    run_id,
                    attempts,
                    "managed_assignment_provenance_expiry_failed",
                );
            };
            descriptor.managed_assignment_provenance = Some(ManagedAssignmentProvenance {
                claim_callback_id: assignment.claim_callback_id,
                claim_expires_at,
                request_hash,
            });
        }
        if self.store.persist_execution_descriptor(descriptor).is_err() {
            return self.require_manual_review(
                run_id,
                attempts,
                "execution_descriptor_persist_failed",
            );
        }
        if self.store.reserve_intake_slot(run_id).is_err() {
            return self.recover_and_retry(run_id, attempts, "intake_slot_reservation_failed");
        }

        let fence = managed_assignment
            .as_ref()
            .map(|assignment| assignment.claim_callback_id)
            .or(record.claim_callback_id);
        let canonical_result = match fence {
            Some(claim) => {
                self.soyuz
                    .get_fenced_run(run_id, &self.worker_id, claim)
                    .await
            }
            None => self.soyuz.get_run(run_id).await,
        };
        let canonical = match canonical_result {
            Ok(run) if run.run_id == run_id => run,
            _ => return self.recover_and_retry(run_id, attempts, "soyuz_run_lookup_failed"),
        };

        if canonical.cancellation_requested() || canonical.status == SoyuzRunStatus::CancelRequested
        {
            return self.handle_cancellation(
                record,
                attempts,
                "canonical_run_cancellation_requested",
            );
        }
        if is_terminal(canonical.status) {
            return self.handle_terminal(record, "canonical_run_terminal");
        }

        let admission_eligible = match canonical.status {
            SoyuzRunStatus::Queued => {
                canonical.worker_id.is_none()
                    || canonical.worker_id.as_ref() == Some(&self.worker_id)
            }
            SoyuzRunStatus::Claimed | SoyuzRunStatus::Running => {
                canonical.worker_id.as_ref() == Some(&self.worker_id)
                    && canonical.claim_callback_id == record.claim_callback_id
            }
            _ => false,
        };
        if newly_observed && admission_eligible {
            self.evaluate_task_admission(&envelope).await;
        }

        if let Some(assignment) = managed_assignment.as_ref() {
            if assignment.envelope != envelope {
                return self.require_manual_review(
                    run_id,
                    attempts,
                    "managed_assignment_envelope_mismatch",
                );
            }
            let canonical_owns_assignment = matches!(
                canonical.status,
                SoyuzRunStatus::Claimed | SoyuzRunStatus::Running
            ) && canonical.worker_id.as_ref()
                == Some(&self.worker_id)
                && canonical.claim_callback_id == Some(assignment.claim_callback_id);
            if !canonical_owns_assignment {
                return match self
                    .store
                    .retire_unstarted_managed_assignment(run_id, assignment.claim_callback_id)
                {
                    Ok(()) => {
                        ProcessDecision::acknowledge("managed_assignment_stale_claim_retired")
                    }
                    Err(_) => self.require_manual_review(
                        run_id,
                        attempts,
                        "managed_assignment_stale_claim_needs_review",
                    ),
                };
            }
            let canonical_expiry = canonical
                .claim_expires_at
                .as_deref()
                .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok());
            if canonical.status == SoyuzRunStatus::Claimed
                && canonical_expiry != Some(assignment.claim_expires_at)
            {
                return self.require_manual_review(
                    run_id,
                    attempts,
                    "managed_assignment_claim_expiry_mismatch",
                );
            }
            if canonical.status == SoyuzRunStatus::Claimed
                && assignment.claim_expires_at.unix_timestamp_nanos() / 1_000_000
                    <= i128::from(current_time)
            {
                return match self
                    .store
                    .retire_unstarted_managed_assignment(run_id, assignment.claim_callback_id)
                {
                    Ok(()) => {
                        ProcessDecision::acknowledge("managed_assignment_expired_before_start")
                    }
                    Err(_) => self.require_manual_review(
                        run_id,
                        attempts,
                        "managed_assignment_expired_after_start_intent",
                    ),
                };
            }
            if record
                .claim_callback_id
                .is_some_and(|callback_id| callback_id != assignment.claim_callback_id)
            {
                return self.require_manual_review(
                    run_id,
                    attempts,
                    "managed_assignment_local_claim_fence_mismatch",
                );
            }
            if record.lifecycle_state == LocalLifecycleState::MessageValidated {
                record = match self
                    .store
                    .transition(run_id, LocalLifecycleState::CanonicalRunChecked)
                {
                    Ok(record) => record,
                    Err(_) => {
                        return ProcessDecision::retry(
                            "managed_canonical_run_checked_transition_failed",
                            attempts,
                        );
                    }
                };
            }
            if record.claim_callback_id.is_none() {
                record = match self
                    .store
                    .begin_claim_intent(run_id, assignment.claim_callback_id)
                {
                    Ok(record) => record,
                    Err(_) => {
                        return self.require_manual_review(
                            run_id,
                            attempts,
                            "managed_claim_intent_persist_failed",
                        );
                    }
                };
            }
            if canonical.status == SoyuzRunStatus::Claimed {
                return self
                    .reconcile_claim_and_authorize(envelope, record, canonical, attempts)
                    .await;
            }
            if record.start_callback_id.is_none() {
                return self.require_manual_review(
                    run_id,
                    attempts,
                    "managed_running_assignment_has_no_persisted_start_intent",
                );
            }
        }

        match canonical.status {
            SoyuzRunStatus::Admitting => {
                self.recover_and_retry(run_id, attempts, "soyuz_run_still_admitting")
            }
            SoyuzRunStatus::Queued => {
                if record.lifecycle_state == LocalLifecycleState::MessageValidated {
                    record = match self
                        .store
                        .transition(run_id, LocalLifecycleState::CanonicalRunChecked)
                    {
                        Ok(record) => record,
                        Err(_) => {
                            return ProcessDecision::retry(
                                "canonical_run_checked_transition_failed",
                                attempts,
                            );
                        }
                    };
                }
                if matches!(
                    record.lifecycle_state,
                    LocalLifecycleState::ClaimAuthorized
                        | LocalLifecycleState::StartIntentPersisted
                        | LocalLifecycleState::StartAuthorizationPersisted
                        | LocalLifecycleState::ExecutionActive
                ) {
                    return self.require_manual_review(
                        run_id,
                        attempts,
                        "queued_run_has_prior_start_state",
                    );
                }
                self.claim_and_authorize(envelope, record, attempts).await
            }
            SoyuzRunStatus::Claimed => {
                if canonical.worker_id.as_ref() != Some(&self.worker_id) {
                    return self.handle_owned_elsewhere(
                        record,
                        attempts,
                        "claimed_run_owned_elsewhere",
                    );
                }
                if canonical.claim_callback_id != record.claim_callback_id {
                    return self.require_manual_review(
                        run_id,
                        attempts,
                        "claimed_run_callback_mismatch",
                    );
                }
                self.reconcile_claim_and_authorize(envelope, record, canonical, attempts)
                    .await
            }
            SoyuzRunStatus::Running => {
                if canonical.worker_id.as_ref() != Some(&self.worker_id) {
                    return self.handle_owned_elsewhere(
                        record,
                        attempts,
                        "running_run_owned_elsewhere",
                    );
                }
                if canonical.claim_callback_id != record.claim_callback_id {
                    return self.require_manual_review(
                        run_id,
                        attempts,
                        "running_run_callback_mismatch",
                    );
                }
                if record.lifecycle_state == LocalLifecycleState::ExecutionActive {
                    if let Some(supervisor) = &self.supervisor_client {
                        match self.store.container_launch(run_id) {
                            Ok(Some(launch))
                                if launch.state
                                    == fossil_storage::ContainerLaunchState::ManualReviewRequired =>
                            {
                                return self.require_manual_review(run_id, attempts, "active_launch_requires_manual_review");
                            }
                            Ok(_) => {}
                            Err(error) => {
                                tracing::warn!(
                                    run_id = %run_id,
                                    error = ?error,
                                    "could not read durable launch state for replay"
                                );
                                return ProcessDecision::retry(
                                    "container_launch_state_lookup_failed",
                                    attempts,
                                );
                            }
                        }
                        // This is an idempotent resume request, not permission to
                        // create a replacement. The supervisor reloads its durable
                        // launch identity and fences any uncertain Docker side effect.
                        if let Err(error) = supervisor.launch(run_id).await {
                            tracing::warn!(
                                run_id = %run_id,
                                error = ?error,
                                "supervisor rejected durable execution replay"
                            );
                            return ProcessDecision::retry(
                                "supervisor_resume_launch_failed",
                                attempts,
                            );
                        }
                        return ProcessDecision::acknowledge("supervisor_resume_accepted");
                    }
                    // Without the explicitly configured supervisor client, the
                    // active execution cannot be safely resumed from a Queue
                    // duplicate. Keep the fail-closed behavior.
                    let _ = self
                        .store
                        .record_recovery_action(run_id, RecoveryAction::AmbiguousExecution);
                    return ProcessDecision::acknowledge(
                        "execution_marked_ambiguous_without_supervisor",
                    );
                }
                self.reconcile_started_and_handoff(envelope, record, canonical, attempts)
                    .await
            }
            SoyuzRunStatus::CancelRequested
            | SoyuzRunStatus::Completed
            | SoyuzRunStatus::Failed
            | SoyuzRunStatus::Cancelled
            | SoyuzRunStatus::AdmissionFailed => unreachable!("handled above"),
        }
    }

    async fn evaluate_task_admission(&self, envelope: &QueueEnvelope) {
        let Some(service) = &self.decision_service else {
            return;
        };
        let request = &envelope.request;
        let input = TaskAdmissionInput {
            repo_url: request.repo_url.as_str().to_owned(),
            ref_name: Some(request.git_ref.clone()),
            task_prompt: request.task_prompt.clone(),
            validation_commands: request.validation_commands.clone().or_else(|| {
                request
                    .validation
                    .as_ref()
                    .and_then(|validation| validation.commands.clone())
            }),
            changed_files_allowlist: request.changed_files_allowlist.clone().or_else(|| {
                request
                    .allowlist
                    .as_ref()
                    .and_then(|allowlist| allowlist.include.clone())
            }),
            task_mode: Some(match &request.task_mode {
                fossil_core::queue::TaskMode::Patch => SenkuTaskMode::Patch,
                fossil_core::queue::TaskMode::Inspect => SenkuTaskMode::Inspect,
            }),
            publish_mode: Some(match &request.publish_mode {
                fossil_core::queue::PublishMode::Auto => SenkuPublishMode::Auto,
                fossil_core::queue::PublishMode::None => SenkuPublishMode::None,
                fossil_core::queue::PublishMode::Branch => SenkuPublishMode::Branch,
                fossil_core::queue::PublishMode::Pr => SenkuPublishMode::Pr,
            }),
            startup_check: request.startup_check,
            scouting: request
                .scouting
                .as_ref()
                .map(|settings| SenkuStageSettings {
                    enabled: settings.enabled,
                    model: settings.model.clone(),
                    timeout_seconds: settings.timeout_seconds,
                }),
            goal_setting: request
                .goal_setting
                .as_ref()
                .map(|settings| SenkuStageSettings {
                    enabled: settings.enabled,
                    model: settings.model.clone(),
                    timeout_seconds: settings.timeout_seconds,
                }),
        };
        let evaluation = match ProfileEvaluation::task_admission(input) {
            Ok(evaluation) => evaluation,
            Err(_) => {
                self.metrics
                    .senku_task_admission_degraded
                    .fetch_add(1, Ordering::Relaxed);
                return;
            }
        };
        self.metrics
            .senku_task_admission_attempts
            .fetch_add(1, Ordering::Relaxed);
        match service.evaluate(evaluation).await {
            Ok(_advisory) => {
                self.metrics
                    .senku_task_admission_successes
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {
                // The classification is advisory. A missing or invalid answer
                // never changes Soyuz authorization or deterministic admission.
                self.metrics
                    .senku_task_admission_degraded
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    async fn claim_and_authorize(
        &self,
        envelope: QueueEnvelope,
        record: fossil_storage::RunRecord,
        attempts: u32,
    ) -> ProcessDecision {
        let run_id = envelope.run_id;
        let claim_callback_id = match record.claim_callback_id {
            Some(callback_id) => callback_id,
            None => {
                let callback_id = ClaimCallbackId::new();
                if self.store.begin_claim_intent(run_id, callback_id).is_err() {
                    return ProcessDecision::retry("claim_intent_persist_failed", attempts);
                }
                callback_id
            }
        };
        let claim_proof = match self
            .soyuz
            .claim(WorkerClaimRequest {
                run_id,
                callback_id: claim_callback_id,
                worker_id: self.worker_id.clone(),
                lease_seconds: None,
            })
            .await
        {
            Ok(proof) => proof,
            Err(error) => {
                self.metrics.claim_conflicts.fetch_add(1, Ordering::Relaxed);
                match self
                    .soyuz
                    .reconcile_claim(run_id, self.worker_id.clone(), claim_callback_id)
                    .await
                {
                    Ok(proof) => proof,
                    Err(_) => {
                        let action = if error.is_retryable() {
                            RecoveryAction::ReconcileWithSoyuz
                        } else {
                            RecoveryAction::ManualReview
                        };
                        return self.recover_with_action(
                            run_id,
                            attempts,
                            action,
                            "claim_failed_and_reconciliation_failed",
                        );
                    }
                }
            }
        };
        self.metrics.claim_successes.fetch_add(1, Ordering::Relaxed);
        if self
            .store
            .record_claim_authorization(run_id, claim_proof)
            .is_err()
        {
            return self.recover_with_action(
                run_id,
                attempts,
                RecoveryAction::ManualReview,
                "claim_authorization_persist_failed",
            );
        }
        let canonical = match self
            .soyuz
            .get_fenced_run(run_id, &self.worker_id, claim_callback_id)
            .await
        {
            Ok(run) if run.run_id == run_id => run,
            _ => return self.recover_and_retry(run_id, attempts, "claimed_run_lookup_failed"),
        };
        if canonical.cancellation_requested()
            || canonical.status == SoyuzRunStatus::CancelRequested
            || is_terminal(canonical.status)
        {
            return self.handle_cancellation_or_terminal(
                run_id,
                canonical.status,
                attempts,
                "claim_transition_found_cancellation_or_terminal_run",
            );
        }
        if canonical.status != SoyuzRunStatus::Claimed
            || canonical.worker_id.as_ref() != Some(&self.worker_id)
            || canonical.claim_callback_id != Some(claim_callback_id)
        {
            return self.recover_with_action(
                run_id,
                attempts,
                RecoveryAction::ManualReview,
                "claim_response_does_not_match_canonical_run",
            );
        }
        let record = match self.store.get_run(run_id) {
            Ok(record) => record,
            Err(_) => return ProcessDecision::retry("claimed_run_state_lookup_failed", attempts),
        };
        self.start_and_handoff(envelope, record, attempts).await
    }

    async fn reconcile_claim_and_authorize(
        &self,
        envelope: QueueEnvelope,
        record: fossil_storage::RunRecord,
        canonical: SoyuzRunRead,
        attempts: u32,
    ) -> ProcessDecision {
        let run_id = envelope.run_id;
        if canonical.worker_id.as_ref() != Some(&self.worker_id) {
            return ProcessDecision::retry("canonical_claim_owned_by_different_worker", attempts);
        }
        let Some(claim_callback_id) = record.claim_callback_id else {
            return self.recover_with_action(
                run_id,
                attempts,
                RecoveryAction::ManualReview,
                "claim_callback_missing_during_reconciliation",
            );
        };
        if canonical.claim_callback_id != Some(claim_callback_id) {
            return self.recover_with_action(
                run_id,
                attempts,
                RecoveryAction::ManualReview,
                "claim_callback_mismatch_during_reconciliation",
            );
        }
        if record.lifecycle_state == LocalLifecycleState::ClaimIntentPersisted {
            let proof = match self
                .soyuz
                .reconcile_claim(run_id, self.worker_id.clone(), claim_callback_id)
                .await
            {
                Ok(proof) => proof,
                Err(_) => {
                    return self.recover_and_retry(run_id, attempts, "claim_reconciliation_failed");
                }
            };
            if self
                .store
                .record_claim_authorization(run_id, proof)
                .is_err()
            {
                return self.recover_with_action(
                    run_id,
                    attempts,
                    RecoveryAction::ManualReview,
                    "reconciled_claim_authorization_persist_failed",
                );
            }
        } else if record.lifecycle_state != LocalLifecycleState::ClaimAuthorized
            && record.lifecycle_state != LocalLifecycleState::StartIntentPersisted
            && record.lifecycle_state != LocalLifecycleState::StartAuthorizationPersisted
        {
            return self.recover_with_action(
                run_id,
                attempts,
                RecoveryAction::ManualReview,
                "claim_lifecycle_state_unexpected",
            );
        }
        let record = match self.store.get_run(run_id) {
            Ok(record) => record,
            Err(_) => {
                return ProcessDecision::retry("reconciled_claim_state_lookup_failed", attempts);
            }
        };
        self.start_and_handoff(envelope, record, attempts).await
    }

    async fn start_and_handoff(
        &self,
        envelope: QueueEnvelope,
        record: fossil_storage::RunRecord,
        attempts: u32,
    ) -> ProcessDecision {
        let run_id = envelope.run_id;
        let Some(claim_callback_id) = record.claim_callback_id else {
            return self.recover_with_action(
                run_id,
                attempts,
                RecoveryAction::ManualReview,
                "start_claim_callback_missing",
            );
        };
        let start_callback_id = match record.start_callback_id {
            Some(callback_id) => callback_id,
            None => {
                let callback_id = EventId::new();
                if self.store.begin_start_intent(run_id, callback_id).is_err() {
                    return ProcessDecision::retry("start_intent_persist_failed", attempts);
                }
                callback_id
            }
        };
        let started = match self
            .soyuz
            .started(StartedRequest {
                run_id,
                callback_id: start_callback_id,
                worker_id: self.worker_id.clone(),
                claim_callback_id: Some(claim_callback_id),
                started_at: None,
                stage: None,
            })
            .await
        {
            Ok(proof) => proof,
            Err(_) => {
                self.metrics.start_failures.fetch_add(1, Ordering::Relaxed);
                match self
                    .soyuz
                    .reconcile_started(
                        run_id,
                        start_callback_id,
                        self.worker_id.clone(),
                        claim_callback_id,
                    )
                    .await
                {
                    Ok(proof) => proof,
                    Err(_) => {
                        return self.recover_and_retry(
                            run_id,
                            attempts,
                            "soyuz_start_and_reconciliation_failed",
                        );
                    }
                }
            }
        };
        self.metrics.start_successes.fetch_add(1, Ordering::Relaxed);
        if self
            .store
            .record_start_authorization(run_id, started.clone())
            .is_err()
        {
            return self.recover_with_action(
                run_id,
                attempts,
                RecoveryAction::ManualReview,
                "start_authorization_persist_failed",
            );
        }
        self.verify_and_reserve(envelope, started, attempts).await
    }

    async fn reconcile_started_and_handoff(
        &self,
        envelope: QueueEnvelope,
        record: fossil_storage::RunRecord,
        canonical: SoyuzRunRead,
        attempts: u32,
    ) -> ProcessDecision {
        let run_id = envelope.run_id;
        let Some(claim_callback_id) = record.claim_callback_id else {
            return self.recover_with_action(
                run_id,
                attempts,
                RecoveryAction::ManualReview,
                "reconciled_start_claim_callback_missing",
            );
        };
        let Some(start_callback_id) = record.start_callback_id else {
            return self.recover_with_action(
                run_id,
                attempts,
                RecoveryAction::ManualReview,
                "reconciled_start_callback_missing",
            );
        };
        if canonical.claim_callback_id != Some(claim_callback_id)
            || canonical.worker_id.as_ref() != Some(&self.worker_id)
        {
            return self.handle_terminal(record, "reconciled_running_owner_mismatch");
        }
        let started = match self
            .soyuz
            .reconcile_started(
                run_id,
                start_callback_id,
                self.worker_id.clone(),
                claim_callback_id,
            )
            .await
        {
            Ok(proof) => proof,
            Err(_) => {
                return self.recover_and_retry(
                    run_id,
                    attempts,
                    "soyuz_started_reconciliation_failed",
                );
            }
        };
        if matches!(
            record.lifecycle_state,
            LocalLifecycleState::ClaimAuthorized | LocalLifecycleState::StartIntentPersisted
        ) {
            if self
                .store
                .record_start_authorization(run_id, started.clone())
                .is_err()
            {
                return self.recover_with_action(
                    run_id,
                    attempts,
                    RecoveryAction::ManualReview,
                    "reconciled_start_authorization_persist_failed",
                );
            }
        } else if record.lifecycle_state != LocalLifecycleState::StartAuthorizationPersisted {
            return self.recover_with_action(
                run_id,
                attempts,
                RecoveryAction::ManualReview,
                "start_lifecycle_state_unexpected",
            );
        }
        self.verify_and_reserve(envelope, started, attempts).await
    }

    async fn verify_and_reserve(
        &self,
        envelope: QueueEnvelope,
        started: StartedAuthorization,
        attempts: u32,
    ) -> ProcessDecision {
        let run_id = envelope.run_id;
        let gate = match self.soyuz.verify_execution_gate(&started).await {
            Ok(proof) => proof,
            Err(_) => {
                let canonical = match self
                    .soyuz
                    .get_fenced_run(run_id, started.worker_id(), started.claim_callback_id())
                    .await
                {
                    Ok(run) if run.run_id == run_id => run,
                    _ => {
                        return self.recover_and_retry(
                            run_id,
                            attempts,
                            "execution_gate_failed_run_lookup_failed",
                        );
                    }
                };
                if canonical.cancellation_requested()
                    || canonical.status == SoyuzRunStatus::CancelRequested
                    || is_terminal(canonical.status)
                {
                    return self.handle_cancellation_or_terminal(
                        run_id,
                        canonical.status,
                        attempts,
                        "execution_gate_failed_canonical_run_terminal",
                    );
                }
                return self.recover_and_retry(
                    run_id,
                    attempts,
                    "execution_gate_verification_failed",
                );
            }
        };
        if gate.run_id() != run_id
            || gate.worker_id() != &self.worker_id
            || self
                .store
                .execution_descriptor(run_id)
                .ok()
                .flatten()
                .is_none()
        {
            return self.recover_with_action(
                run_id,
                attempts,
                RecoveryAction::ManualReview,
                "execution_gate_identity_or_descriptor_mismatch",
            );
        }
        match self.store.reserve_execution_slot(run_id) {
            Ok(_) => {
                if let Some(supervisor) = &self.supervisor_client
                    && supervisor.launch(run_id).await.is_err()
                {
                    // Keep the slot on an ambiguous IPC failure: the supervisor
                    // may have accepted launch before its response was lost.
                    // Re-delivery reuses the same run's reservation idempotently.
                    return ProcessDecision::retry("supervisor_launch_failed", attempts);
                }
                ProcessDecision::acknowledge(if self.supervisor_client.is_some() {
                    "supervisor_launch_accepted"
                } else {
                    "execution_authorized_without_configured_supervisor"
                })
            }
            Err(_) => self.recover_and_retry(run_id, attempts, "execution_slot_reservation_failed"),
        }
    }

    fn handle_cancellation(
        &self,
        record: fossil_storage::RunRecord,
        attempts: u32,
        reason: &'static str,
    ) -> ProcessDecision {
        if record.lifecycle_state == LocalLifecycleState::ExecutionActive {
            let _ = self
                .store
                .record_recovery_action(record.run_id, RecoveryAction::ManualReview);
            return ProcessDecision::acknowledge(
                "active_execution_cancellation_requires_manual_review",
            );
        }
        if let Some(claim_callback_id) = record.claim_callback_id {
            let callback = CallbackOutboxRecord::new(
                EventId::new(),
                record.run_id,
                CallbackPayload::Cancelled {
                    worker_id: record.worker_id.clone(),
                    claim_callback_id,
                    completed_at_ms: now_ms(),
                    exit_code: None,
                    reason: Some("cancelled before worker launch".to_owned()),
                    outcome_summary: None,
                },
            );
            if self
                .store
                .transition_terminal_with_callback(record.run_id, callback)
                .is_err()
            {
                return self.recover_with_action(
                    record.run_id,
                    attempts,
                    RecoveryAction::ManualReview,
                    "cancellation_terminal_record_persist_failed",
                );
            }
            QueueEvidenceEvent::RunTerminal {
                run_id: record.run_id,
            }
            .log();
            let _ = self.store.release_execution_slot(record.run_id);
            return ProcessDecision::acknowledge("cancellation_recorded_before_worker_launch");
        }
        self.handle_terminal(record, reason)
    }

    fn handle_cancellation_or_terminal(
        &self,
        run_id: RunId,
        status: SoyuzRunStatus,
        attempts: u32,
        reason: &'static str,
    ) -> ProcessDecision {
        let record = match self.store.get_run(run_id) {
            Ok(record) => record,
            Err(_) => {
                return ProcessDecision::retry("canonical_terminal_run_lookup_failed", attempts);
            }
        };
        if status == SoyuzRunStatus::CancelRequested
            || record.lifecycle_state == LocalLifecycleState::ExecutionActive
        {
            return self.handle_cancellation(record, attempts, reason);
        }
        self.handle_terminal(record, reason)
    }

    fn handle_terminal(
        &self,
        record: fossil_storage::RunRecord,
        reason: &'static str,
    ) -> ProcessDecision {
        if record.lifecycle_state != LocalLifecycleState::ExecutionTerminal {
            if self
                .store
                .transition(record.run_id, LocalLifecycleState::ExecutionTerminal)
                .is_err()
            {
                return ProcessDecision::retry_after(
                    "terminal_state_persist_failed",
                    retry_delay_seconds(1),
                );
            }
            QueueEvidenceEvent::RunTerminal {
                run_id: record.run_id,
            }
            .log();
        }
        let _ = self.store.release_execution_slot(record.run_id);
        ProcessDecision::acknowledge(reason)
    }

    fn handle_owned_elsewhere(
        &self,
        record: fossil_storage::RunRecord,
        attempts: u32,
        reason: &'static str,
    ) -> ProcessDecision {
        if matches!(
            record.lifecycle_state,
            LocalLifecycleState::ExecutionActive | LocalLifecycleState::CancellationRequested
        ) {
            return self.require_manual_review(
                record.run_id,
                attempts,
                "owned_elsewhere_but_execution_is_active",
            );
        }
        match self.store.supersede_run_owned_elsewhere(record.run_id) {
            Ok(()) => ProcessDecision::acknowledge(reason),
            Err(_) => self.require_manual_review(
                record.run_id,
                attempts,
                "owned_elsewhere_state_persist_failed",
            ),
        }
    }

    fn require_manual_review(
        &self,
        run_id: RunId,
        _attempts: u32,
        reason: &'static str,
    ) -> ProcessDecision {
        self.metrics
            .recovery_operations
            .fetch_add(1, Ordering::Relaxed);
        let _ = self
            .store
            .record_recovery_action(run_id, RecoveryAction::ManualReview);
        ProcessDecision::acknowledge(reason)
    }

    fn recover_and_retry(
        &self,
        run_id: RunId,
        attempts: u32,
        reason: &'static str,
    ) -> ProcessDecision {
        self.recover_with_action(run_id, attempts, RecoveryAction::ReconcileWithSoyuz, reason)
    }

    fn recover_with_action(
        &self,
        run_id: RunId,
        attempts: u32,
        action: RecoveryAction,
        reason: &'static str,
    ) -> ProcessDecision {
        self.metrics
            .recovery_operations
            .fetch_add(1, Ordering::Relaxed);
        let _ = self.store.record_recovery_action(run_id, action);
        if matches!(
            action,
            RecoveryAction::ManualReview | RecoveryAction::AmbiguousExecution
        ) {
            ProcessDecision::acknowledge(reason)
        } else {
            ProcessDecision::retry(reason, attempts)
        }
    }
}

fn testacoda_pilot_request_matches(request: &SoyuzRunRequest) -> bool {
    request.repo_url.as_str() == TESTACODA_REPOSITORY_URL
        && request.git_ref == "main"
        && request.task_mode == TaskMode::Patch
        && request.publish_mode == PublishMode::None
        && request.task_prompt.as_deref() == Some(TESTACODA_TASK_PROMPT)
}

#[cfg(feature = "test-support")]
fn test_pilot_request_matches(
    request: &SoyuzRunRequest,
    repository_url: &str,
    task_prompt: &str,
    publish_mode: &PublishMode,
) -> bool {
    matches!(
        repository_url,
        fossil_workspace::TEST_PI_FIXTURE_REPOSITORY_URL
            | fossil_workspace::TESTACODA_FIXTURE_REPOSITORY_URL
    ) && request.repo_url.as_str() == repository_url
        && request.git_ref == "main"
        && request.task_mode == TaskMode::Patch
        && &request.publish_mode == publish_mode
        && request.task_prompt.as_deref() == Some(task_prompt)
}

/// Runs durable reconciliation independently from Queue deliveries. It is
/// supervised alongside the opt-in Queue poller and can also be invoked
/// directly by deterministic tests and maintenance tools inside the crate.
pub struct RecoveryManager {
    coordinator: Arc<AuthorizationCoordinator>,
}

impl RecoveryManager {
    pub fn new(coordinator: Arc<AuthorizationCoordinator>) -> Self {
        Self { coordinator }
    }

    pub async fn reconcile_pending(&self) -> RecoverySummary {
        let _ = self.coordinator.store.purge_expired_records(now_ms());
        let candidates = match self.coordinator.store.recovery_candidates() {
            Ok(candidates) => candidates,
            Err(_) => return RecoverySummary::default(),
        };
        let mut summary = RecoverySummary::default();
        for record in candidates {
            summary.inspected += 1;
            let outcome = self.reconcile_run(record.run_id).await;
            match outcome {
                RecoveryOutcome::Recovered => summary.recovered += 1,
                RecoveryOutcome::AwaitingSoyuz => summary.awaiting_soyuz += 1,
                RecoveryOutcome::OwnedElsewhere => summary.owned_elsewhere += 1,
                RecoveryOutcome::CancellationPending => summary.cancellation_pending += 1,
                RecoveryOutcome::TerminalReconciled => summary.terminal_reconciled += 1,
                RecoveryOutcome::AmbiguousExecution => summary.ambiguous_execution += 1,
                RecoveryOutcome::ManualReviewRequired => summary.manual_review_required += 1,
            }
        }
        summary
    }

    pub async fn reconcile_run(&self, run_id: RunId) -> RecoveryOutcome {
        let _guard = self.coordinator.processing_lock.lock().await;
        let record = match self.coordinator.store.get_run(run_id) {
            Ok(record) => record,
            Err(_) => return RecoveryOutcome::ManualReviewRequired,
        };
        if record.expires_at_ms <= now_ms() {
            let _ = self.coordinator.store.purge_expired_records(now_ms());
            return RecoveryOutcome::ManualReviewRequired;
        }
        if record.lifecycle_state == LocalLifecycleState::ExecutionTerminal {
            return if record.recovery_action == RecoveryAction::OwnedElsewhere {
                RecoveryOutcome::OwnedElsewhere
            } else {
                let _ = self
                    .coordinator
                    .store
                    .set_recovery_action(run_id, RecoveryAction::TerminalReconciled);
                RecoveryOutcome::TerminalReconciled
            };
        }
        match record.recovery_action {
            RecoveryAction::ManualReview => return RecoveryOutcome::ManualReviewRequired,
            RecoveryAction::AmbiguousExecution => return RecoveryOutcome::AmbiguousExecution,
            _ => {}
        }
        if record.lifecycle_state == LocalLifecycleState::ExecutionActive {
            let _ = self
                .coordinator
                .store
                .record_recovery_action(run_id, RecoveryAction::AmbiguousExecution);
            return RecoveryOutcome::AmbiguousExecution;
        }
        if record.lifecycle_state == LocalLifecycleState::CancellationRequested {
            let _ = self
                .coordinator
                .store
                .record_recovery_action(run_id, RecoveryAction::AwaitingSoyuz);
            return RecoveryOutcome::CancellationPending;
        }
        let descriptor = match self.coordinator.store.execution_descriptor(run_id) {
            Ok(Some(descriptor)) => descriptor,
            _ => {
                let _ = self
                    .coordinator
                    .store
                    .record_recovery_action(run_id, RecoveryAction::ManualReview);
                return RecoveryOutcome::ManualReviewRequired;
            }
        };
        let envelope = QueueEnvelope {
            contract_version: descriptor.contract_version,
            run_id: descriptor.run_id,
            created_at: descriptor.created_at,
            correlation_id: descriptor.correlation_id,
            request_id: descriptor.request_id,
            request: descriptor.request,
        };
        #[cfg(feature = "test-support")]
        let managed_assignment = if self.coordinator.managed_fleet_synthetic_fixture_enabled {
            descriptor
                .managed_assignment_provenance
                .as_ref()
                .and_then(|provenance| {
                    let claim_expires_at =
                        OffsetDateTime::parse(&provenance.claim_expires_at, &Rfc3339).ok()?;
                    Some(ManagedQueueAssignment {
                        envelope: envelope.clone(),
                        claim_callback_id: provenance.claim_callback_id,
                        claim_expires_at,
                    })
                })
        } else {
            None
        };
        #[cfg(not(feature = "test-support"))]
        let managed_assignment = None;
        let disposition = self
            .coordinator
            .process_envelope(
                envelope,
                record.recovery_attempts,
                EnvelopeSource::Recovery,
                managed_assignment,
            )
            .await;
        if disposition.reason == "managed_fleet_fixture_scope_mismatch" {
            let _ = self
                .coordinator
                .store
                .record_recovery_action(run_id, RecoveryAction::ManualReview);
            return RecoveryOutcome::ManualReviewRequired;
        }
        let latest = match self.coordinator.store.get_run(run_id) {
            Ok(record) => record,
            Err(_) => return RecoveryOutcome::ManualReviewRequired,
        };
        match latest.recovery_action {
            RecoveryAction::OwnedElsewhere => RecoveryOutcome::OwnedElsewhere,
            RecoveryAction::ManualReview => RecoveryOutcome::ManualReviewRequired,
            RecoveryAction::AmbiguousExecution => RecoveryOutcome::AmbiguousExecution,
            _ if latest.lifecycle_state == LocalLifecycleState::ExecutionTerminal => {
                let _ = self
                    .coordinator
                    .store
                    .set_recovery_action(run_id, RecoveryAction::TerminalReconciled);
                RecoveryOutcome::TerminalReconciled
            }
            _ if latest.lifecycle_state == LocalLifecycleState::CancellationRequested => {
                let _ = self
                    .coordinator
                    .store
                    .set_recovery_action(run_id, RecoveryAction::AwaitingSoyuz);
                RecoveryOutcome::CancellationPending
            }
            _ if latest.lifecycle_state == LocalLifecycleState::StartAuthorizationPersisted
                && disposition.disposition == QueueDisposition::Acknowledge =>
            {
                let _ = self
                    .coordinator
                    .store
                    .set_recovery_action(run_id, RecoveryAction::Recovered);
                RecoveryOutcome::Recovered
            }
            _ => {
                let _ = self
                    .coordinator
                    .store
                    .set_recovery_action(run_id, RecoveryAction::AwaitingSoyuz);
                RecoveryOutcome::AwaitingSoyuz
            }
        }
    }

    pub async fn run(self, interval: Duration, mut shutdown: watch::Receiver<bool>) {
        let interval = interval.max(Duration::from_millis(100));
        loop {
            if *shutdown.borrow() {
                return;
            }
            let summary = self.reconcile_pending().await;
            let callbacks = self.coordinator.replay_pending_callbacks(100).await;
            tracing::info!(
                inspected = summary.inspected,
                recovered = summary.recovered,
                awaiting_soyuz = summary.awaiting_soyuz,
                owned_elsewhere = summary.owned_elsewhere,
                manual_review = summary.manual_review_required,
                ambiguous_execution = summary.ambiguous_execution,
                callbacks_attempted = callbacks.attempted,
                callbacks_delivered = callbacks.delivered,
                callbacks_blocked = callbacks.blocked,
                "recovery reconciliation cycle completed"
            );
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return;
                    }
                }
                _ = tokio::time::sleep(interval) => {}
            }
        }
    }
}

fn is_terminal(status: SoyuzRunStatus) -> bool {
    matches!(
        status,
        SoyuzRunStatus::Completed
            | SoyuzRunStatus::Failed
            | SoyuzRunStatus::Cancelled
            | SoyuzRunStatus::AdmissionFailed
    )
}

fn retry_for(attempts: u32) -> QueueDisposition {
    QueueDisposition::Retry {
        delay_seconds: retry_delay_seconds(attempts),
    }
}

fn format_timestamp_ms(timestamp_ms: i64) -> Result<String, SoyuzClientError> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(timestamp_ms) * 1_000_000)
        .map_err(|_| SoyuzClientError::InvalidRequest)?
        .format(&Rfc3339)
        .map_err(|_| SoyuzClientError::InvalidRequest)
}

fn callback_error_class(error: &SoyuzClientError) -> &'static str {
    match error {
        SoyuzClientError::Timeout | SoyuzClientError::Network | SoyuzClientError::Unavailable => {
            "soyuz_unavailable"
        }
        SoyuzClientError::RateLimited => "soyuz_rate_limited",
        SoyuzClientError::StaleClaim | SoyuzClientError::Conflict => "stale_claim",
        SoyuzClientError::Unauthorized | SoyuzClientError::Forbidden => "soyuz_auth_rejected",
        SoyuzClientError::NotFound => "soyuz_run_not_found",
        SoyuzClientError::InvalidRequest => "invalid_callback",
        SoyuzClientError::Protocol => "soyuz_protocol_error",
        SoyuzClientError::Remote { .. } => "soyuz_remote_error",
        SoyuzClientError::InvalidConfiguration => "invalid_soyuz_configuration",
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

fn gateway_cost_report_timestamp_ms(
    now: std::time::SystemTime,
) -> Result<i64, GatewayCostReportError> {
    let duration = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| GatewayCostReportError::ClockUnavailable)?;
    i64::try_from(duration.as_millis()).map_err(|_| GatewayCostReportError::ClockUnavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use fossil_core::queue::{CloudflarePullResponse, CloudflareQueueMessage};
    use fossil_senku::{
        DecisionAnswer, DecisionError, ProfileId, ProviderUsage, ValidatedDecision,
    };
    use fossil_soyuz::{SoyuzClient, SoyuzClientConfig};
    use secrecy::SecretString;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Mutex, OnceLock};
    use tempfile::tempdir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;
    use wiremock::matchers::{method, path};

    fn coordinator_for_profile_test() -> (tempfile::TempDir, AuthorizationCoordinator) {
        let directory = tempdir().unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let store = SqliteStore::open(directory.path().join("state.sqlite3")).unwrap();
        let config = SoyuzClientConfig::new(
            url::Url::parse("http://127.0.0.1:1").unwrap(),
            SecretString::from("test-worker-token".to_owned()),
            Duration::from_millis(100),
        )
        .unwrap();
        let coordinator = AuthorizationCoordinator::new(
            Arc::new(SoyuzClient::new(config).unwrap()),
            store,
            WorkerId::parse("test-worker").unwrap(),
        );
        (directory, coordinator)
    }

    #[test]
    #[should_panic(expected = "testacoda_pr and testacoda_pilot are mutually exclusive")]
    fn pr_profile_rejects_an_enabled_pilot() {
        let (_directory, coordinator) = coordinator_for_profile_test();
        let _ = coordinator.with_testacoda_pilot().with_testacoda_pr();
    }

    #[test]
    #[should_panic(expected = "testacoda_pr and testacoda_pilot are mutually exclusive")]
    fn pilot_profile_rejects_an_enabled_pr_profile() {
        let (_directory, coordinator) = coordinator_for_profile_test();
        let _ = coordinator.with_testacoda_pr().with_testacoda_pilot();
    }

    #[test]
    fn testacoda_pilot_request_is_fixed_to_the_operator_owned_task() {
        let mut request: SoyuzRunRequest = serde_json::from_value(serde_json::json!({
            "repoUrl": TESTACODA_REPOSITORY_URL,
            "ref": "main",
            "taskPrompt": TESTACODA_TASK_PROMPT,
            "taskMode": "patch",
            "publishMode": "none"
        }))
        .unwrap();
        assert!(testacoda_pilot_request_matches(&request));

        request.repo_url = url::Url::parse("https://github.com/CyanAutomation/other").unwrap();
        assert!(!testacoda_pilot_request_matches(&request));
        request.repo_url = url::Url::parse(TESTACODA_REPOSITORY_URL).unwrap();

        request.git_ref = "release".to_owned();
        assert!(!testacoda_pilot_request_matches(&request));
        request.git_ref = "main".to_owned();

        request.task_prompt = Some("Choose any repository and publish it".to_owned());
        assert!(!testacoda_pilot_request_matches(&request));
        request.task_prompt = Some(TESTACODA_TASK_PROMPT.to_owned());

        request.publish_mode = PublishMode::Pr;
        assert!(!testacoda_pilot_request_matches(&request));
        request.publish_mode = PublishMode::None;

        request.task_mode = TaskMode::Inspect;
        assert!(!testacoda_pilot_request_matches(&request));
    }
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    const RUN_ID_TEXT: &str = "f8a0c4c5-d628-7b93-a7cf-4b4629a28853";

    #[cfg(feature = "test-support")]
    #[test]
    fn test_pilot_gate_accepts_the_configured_testacoda_fixture() {
        let request: SoyuzRunRequest = serde_json::from_value(serde_json::json!({
            "repoUrl": fossil_workspace::TESTACODA_FIXTURE_REPOSITORY_URL,
            "ref": "main",
            "taskMode": "patch",
            "publishMode": "none",
            "taskPrompt": "Edit README.md only using the test fixture."
        }))
        .unwrap();

        assert!(test_pilot_request_matches(
            &request,
            fossil_workspace::TESTACODA_FIXTURE_REPOSITORY_URL,
            "Edit README.md only using the test fixture.",
            &PublishMode::None,
        ));

        let mut unallowlisted_repository = request.clone();
        unallowlisted_repository.repo_url =
            url::Url::parse("https://github.com/CyanAutomation/other").unwrap();
        assert!(!test_pilot_request_matches(
            &unallowlisted_repository,
            "https://github.com/CyanAutomation/other",
            "Edit README.md only using the test fixture.",
            &PublishMode::None,
        ));

        let mut wrong_prompt = request.clone();
        wrong_prompt.task_prompt = Some("a different prompt".to_owned());
        assert!(!test_pilot_request_matches(
            &wrong_prompt,
            fossil_workspace::TESTACODA_FIXTURE_REPOSITORY_URL,
            "Edit README.md only using the test fixture.",
            &PublishMode::None,
        ));

        let mut publication_enabled = request.clone();
        publication_enabled.publish_mode = PublishMode::Pr;
        assert!(!test_pilot_request_matches(
            &publication_enabled,
            fossil_workspace::TESTACODA_FIXTURE_REPOSITORY_URL,
            "Edit README.md only using the test fixture.",
            &PublishMode::None,
        ));
    }

    #[test]
    fn gateway_cost_report_timestamp_rejects_clock_errors() {
        assert!(matches!(
            gateway_cost_report_timestamp_ms(
                std::time::UNIX_EPOCH - std::time::Duration::from_millis(1)
            ),
            Err(GatewayCostReportError::ClockUnavailable)
        ));
        assert_eq!(
            gateway_cost_report_timestamp_ms(
                std::time::UNIX_EPOCH + std::time::Duration::from_millis(1)
            )
            .unwrap(),
            1
        );
    }

    struct FixedDecisionService {
        response: Result<ValidatedDecision, DecisionError>,
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl DecisionService for FixedDecisionService {
        async fn evaluate(
            &self,
            _request: ProfileEvaluation,
        ) -> Result<ValidatedDecision, DecisionError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.response.clone()
        }
    }

    fn favourable_admission() -> ValidatedDecision {
        let mut answers = std::collections::BTreeMap::new();
        answers.insert(
            "contains_credentials".to_owned(),
            DecisionAnswer::Noul {
                noul: 0.01,
                probabilities: [("false".to_owned(), 0.99), ("true".to_owned(), 0.01)].into(),
            },
        );
        answers.insert(
            "changes_permissions".to_owned(),
            DecisionAnswer::Noul {
                noul: 0.01,
                probabilities: [("false".to_owned(), 0.99), ("true".to_owned(), 0.01)].into(),
            },
        );
        answers.insert(
            "crosses_security_boundary".to_owned(),
            DecisionAnswer::Noul {
                noul: 0.01,
                probabilities: [("false".to_owned(), 0.99), ("true".to_owned(), 0.01)].into(),
            },
        );
        for (answer_id, value) in [
            ("risk_level", "low"),
            ("task_type", "feature"),
            ("validation_focus", "integration_tests"),
        ] {
            answers.insert(
                answer_id.to_owned(),
                DecisionAnswer::Choice {
                    choice: value.to_owned(),
                    probabilities: [(value.to_owned(), 1.0)].into(),
                    confidence: Some(1.0),
                },
            );
        }
        ValidatedDecision {
            profile_id: ProfileId::TaskAdmission,
            profile_version: "1".to_owned(),
            request_id: "test-advisory".to_owned(),
            provider: "jev".to_owned(),
            model: "test/mock".to_owned(),
            answers,
            usage: Some(ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
                cost_micros: None,
            }),
            duration_ms: 1,
            attempt_count: 1,
            correlation_id: "test-advisory".to_owned(),
        }
    }

    struct RunReadSequence {
        reads: AtomicUsize,
        statuses: Vec<(&'static str, Option<&'static str>)>,
        claim_callback_id: Arc<Mutex<Option<String>>>,
    }

    impl Respond for RunReadSequence {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            let index = self.reads.fetch_add(1, Ordering::SeqCst);
            let (status, cancel_requested_at) = self
                .statuses
                .get(index)
                .or_else(|| self.statuses.last())
                .copied()
                .expect("test run read sequence is not empty");
            let claim_callback_id = self
                .claim_callback_id
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| "d744c5a2-1d8f-4a2e-bc4d-6813d6fc0133".to_owned());
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "runId": RUN_ID_TEXT,
                    "displayId": "soyuz-213",
                    "status": status,
                    "cancelRequestedAt": cancel_requested_at,
                    "claimExpiresAt": "2026-10-02T12:02:00.000Z",
                    "workerId": "fossil-host-01",
                    "claimCallbackId": claim_callback_id,
                    "stage": "running",
                    "updatedAt": "2026-10-02T12:00:00.000Z",
                    "lastHeartbeatAt": "2026-10-02T12:00:00.000Z",
                    "operationalHealth": "healthy"
                },
                "requestId": format!("read-{index}")
            }))
        }
    }

    struct RecoverAfterOutageResponder {
        reads: AtomicUsize,
        claim_callback_id: Arc<Mutex<Option<String>>>,
    }

    impl Respond for RecoverAfterOutageResponder {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            let index = self.reads.fetch_add(1, Ordering::SeqCst);
            if index == 0 {
                return ResponseTemplate::new(503).set_body_string("temporarily unavailable");
            }
            let status = ["queued", "claimed", "running"]
                .get(index.saturating_sub(1))
                .copied()
                .unwrap_or("running");
            let claim_callback_id = self
                .claim_callback_id
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| "d744c5a2-1d8f-4a2e-bc4d-6813d6fc0133".to_owned());
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "runId": RUN_ID_TEXT,
                    "displayId": "soyuz-213",
                    "status": status,
                    "cancelRequestedAt": null,
                    "claimExpiresAt": "2026-12-02T12:02:00.000Z",
                    "workerId": "fossil-host-01",
                    "claimCallbackId": claim_callback_id,
                    "stage": "running",
                    "updatedAt": "2026-12-02T12:00:00.000Z",
                    "lastHeartbeatAt": "2026-12-02T12:00:00.000Z",
                    "operationalHealth": "healthy"
                },
                "requestId": format!("recovery-read-{index}")
            }))
        }
    }

    fn queue_message() -> CloudflareQueueMessage {
        static QUEUE_TIMESTAMP: OnceLock<(String, u64)> = OnceLock::new();
        let response: CloudflarePullResponse = serde_json::from_slice(include_bytes!(
            "../../fossil-core/tests/fixtures/cloudflare-pull-v1.json"
        ))
        .unwrap();
        let mut message = response
            .result
            .unwrap()
            .messages
            .into_iter()
            .next()
            .unwrap();
        let mut envelope = message.decode_envelope().unwrap();
        let (created_at, timestamp_ms) = QUEUE_TIMESTAMP.get_or_init(|| {
            let now = OffsetDateTime::now_utc();
            (
                now.format(&Rfc3339).unwrap(),
                u64::try_from(now.unix_timestamp_nanos() / 1_000_000).unwrap(),
            )
        });
        envelope.created_at = created_at.clone();
        message.timestamp_ms = Some(*timestamp_ms);
        message.body = base64::engine::general_purpose::STANDARD
            .encode(serde_json::to_vec(&envelope).unwrap());
        message
    }

    #[test]
    fn coordinator_test_queue_message_is_inside_its_retention_window() {
        let envelope = queue_message().decode_envelope().unwrap();
        let redelivery = queue_message().decode_envelope().unwrap();
        assert!(
            !envelope.is_expired_at(now_ms()),
            "coordinator test queue fixture must use a current createdAt"
        );
        assert_eq!(envelope.created_at, redelivery.created_at);
    }

    #[tokio::test]
    async fn unsupported_pi_queue_work_retries_before_observation_or_claim() {
        let directory = tempdir().unwrap();
        let store_path = directory.path().join("state/fossil.sqlite3");
        let store = SqliteStore::open(store_path).unwrap();
        let soyuz = MockServer::start().await;
        let supervisor = SupervisorIpcClient::new(
            "/tmp/rusty-fossil-unsupported-pi-test.sock",
            "test-supervisor-token-32-bytes-long",
        )
        .unwrap();
        let coordinator = AuthorizationCoordinator::new(
            soyuz_client(&soyuz),
            store.clone(),
            WorkerId::parse("fossil-host-01").unwrap(),
        )
        .with_supervisor_client(supervisor);

        assert!(matches!(
            coordinator.process(queue_message()).await,
            QueueDisposition::Retry { .. }
        ));
        assert!(matches!(
            store.get_run(RunId::parse(RUN_ID_TEXT).unwrap()),
            Err(StoreError::RunNotFound)
        ));
    }

    fn soyuz_client(server: &MockServer) -> Arc<dyn SoyuzApi> {
        let config = SoyuzClientConfig::new(
            url::Url::parse(&server.uri()).unwrap(),
            SecretString::from("test-worker-token".to_owned()),
            Duration::from_secs(1),
        )
        .unwrap();
        Arc::new(SoyuzClient::new(config).unwrap())
    }

    async fn configure_success(server: &MockServer, final_status: &'static str) {
        let claim_callback_id = Arc::new(Mutex::new(None));
        let sequence = if final_status == "running" {
            vec![("queued", None), ("claimed", None), ("running", None)]
        } else {
            vec![
                ("queued", None),
                ("claimed", None),
                (final_status, Some("2026-10-02T12:00:01.000Z")),
            ]
        };
        Mock::given(method("GET"))
            .and(path(format!("/v1/worker/runs/{RUN_ID_TEXT}")))
            .respond_with(RunReadSequence {
                reads: AtomicUsize::new(0),
                statuses: sequence,
                claim_callback_id: Arc::clone(&claim_callback_id),
            })
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/worker/runs/{RUN_ID_TEXT}/claim")))
            .respond_with(move |request: &Request| {
                if let Ok(body) = serde_json::from_slice::<serde_json::Value>(&request.body)
                    && let Some(callback_id) =
                        body.get("callbackId").and_then(|value| value.as_str())
                {
                    *claim_callback_id.lock().unwrap() = Some(callback_id.to_owned());
                }
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": {"accepted": true},
                    "requestId": "claim-request"
                }))
            })
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/worker/runs/{RUN_ID_TEXT}/started")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {},
                "requestId": "start-request"
            })))
            .expect(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn recovery_reconciles_a_transient_soyuz_outage_without_queue_redelivery() {
        let server = MockServer::start().await;
        let claim_callback_id = Arc::new(Mutex::new(None));
        Mock::given(method("GET"))
            .and(path(format!("/v1/worker/runs/{RUN_ID_TEXT}")))
            .respond_with(RecoverAfterOutageResponder {
                reads: AtomicUsize::new(0),
                claim_callback_id: Arc::clone(&claim_callback_id),
            })
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/worker/runs/{RUN_ID_TEXT}/claim")))
            .respond_with(move |request: &Request| {
                if let Ok(body) = serde_json::from_slice::<serde_json::Value>(&request.body)
                    && let Some(callback_id) = body.get("callbackId").and_then(|v| v.as_str())
                {
                    *claim_callback_id.lock().unwrap() = Some(callback_id.to_owned());
                }
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "data": {"accepted": true},
                    "requestId": "claim-request"
                }))
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/worker/runs/{RUN_ID_TEXT}/started")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {},
                "requestId": "start-request"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let directory = tempdir().unwrap();
        let store =
            SqliteStore::open(directory.path().join("private-state/state.sqlite3")).unwrap();
        let coordinator = Arc::new(AuthorizationCoordinator::new(
            soyuz_client(&server),
            store.clone(),
            WorkerId::parse("fossil-host-01").unwrap(),
        ));
        assert!(matches!(
            coordinator.process(queue_message()).await,
            QueueDisposition::Retry { .. }
        ));
        assert_eq!(
            store
                .get_run(RunId::parse(RUN_ID_TEXT).unwrap())
                .unwrap()
                .lifecycle_state,
            LocalLifecycleState::MessageValidated
        );

        let recovery = RecoveryManager::new(Arc::clone(&coordinator));
        assert_eq!(
            recovery
                .reconcile_run(RunId::parse(RUN_ID_TEXT).unwrap())
                .await,
            RecoveryOutcome::Recovered
        );
        let record = store.get_run(RunId::parse(RUN_ID_TEXT).unwrap()).unwrap();
        assert_eq!(
            record.lifecycle_state,
            LocalLifecycleState::StartAuthorizationPersisted
        );
        assert!(record.start_authorized);
        assert_eq!(coordinator.metrics().duplicate_deliveries, 0);
    }

    #[tokio::test]
    async fn senku_outage_stays_advisory_and_cannot_authorize_without_soyuz() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/worker/runs/{RUN_ID_TEXT}")))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        let directory = tempdir().unwrap();
        let store =
            SqliteStore::open(directory.path().join("private-state/state.sqlite3")).unwrap();
        let senku = Arc::new(FixedDecisionService {
            response: Err(DecisionError::Timeout),
            calls: AtomicUsize::new(0),
        });
        let coordinator = AuthorizationCoordinator::new(
            soyuz_client(&server),
            store.clone(),
            WorkerId::parse("fossil-host-01").unwrap(),
        )
        .with_decision_service(senku.clone());

        assert!(matches!(
            coordinator.process(queue_message()).await,
            QueueDisposition::Retry { .. }
        ));
        let record = store.get_run(RunId::parse(RUN_ID_TEXT).unwrap()).unwrap();
        assert_eq!(
            record.lifecycle_state,
            LocalLifecycleState::MessageValidated
        );
        assert!(record.claim_callback_id.is_none());
        assert!(!record.start_authorized);
        assert_eq!(senku.calls.load(Ordering::SeqCst), 0);
        assert_eq!(coordinator.metrics().senku_task_admission_degraded, 0);
    }

    #[tokio::test]
    async fn redelivery_preserves_manual_review_and_does_not_resume_authorization() {
        let directory = tempdir().unwrap();
        let store =
            SqliteStore::open(directory.path().join("private-state/state.sqlite3")).unwrap();
        store
            .observe_run(
                RunId::parse(RUN_ID_TEXT).unwrap(),
                WorkerId::parse("fossil-host-01").unwrap(),
            )
            .unwrap();
        store
            .record_recovery_action(
                RunId::parse(RUN_ID_TEXT).unwrap(),
                RecoveryAction::ManualReview,
            )
            .unwrap();
        let config = SoyuzClientConfig::new(
            url::Url::parse("http://127.0.0.1:1").unwrap(),
            SecretString::from("test-worker-token".to_owned()),
            Duration::from_millis(100),
        )
        .unwrap();
        let coordinator = AuthorizationCoordinator::new(
            Arc::new(SoyuzClient::new(config).unwrap()),
            store.clone(),
            WorkerId::parse("fossil-host-01").unwrap(),
        );

        assert_eq!(
            coordinator.process(queue_message()).await,
            QueueDisposition::Acknowledge
        );
        let record = store.get_run(RunId::parse(RUN_ID_TEXT).unwrap()).unwrap();
        assert_eq!(record.recovery_action, RecoveryAction::ManualReview);
        assert_eq!(record.recovery_attempts, 1);
        assert!(record.claim_callback_id.is_none());
        assert_eq!(coordinator.metrics().duplicate_deliveries, 1);
    }

    #[tokio::test]
    async fn canonical_other_worker_ownership_releases_local_capacity_without_callback() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/worker/runs/{RUN_ID_TEXT}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "runId": RUN_ID_TEXT,
                    "displayId": "soyuz-213",
                    "status": "running",
                    "cancelRequestedAt": null,
                    "claimExpiresAt": "2026-12-02T12:02:00.000Z",
                    "workerId": "another-host",
                    "claimCallbackId": "d744c5a2-1d8f-4a2e-bc4d-6813d6fc0133",
                    "stage": "running",
                    "updatedAt": "2026-12-02T12:00:00.000Z",
                    "lastHeartbeatAt": "2026-12-02T12:00:00.000Z",
                    "operationalHealth": "healthy"
                },
                "requestId": "other-owner-read"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let directory = tempdir().unwrap();
        let store =
            SqliteStore::open(directory.path().join("private-state/state.sqlite3")).unwrap();
        let senku = Arc::new(FixedDecisionService {
            response: Ok(favourable_admission()),
            calls: AtomicUsize::new(0),
        });
        let coordinator = AuthorizationCoordinator::new(
            soyuz_client(&server),
            store.clone(),
            WorkerId::parse("fossil-host-01").unwrap(),
        )
        .with_decision_service(senku.clone());
        assert_eq!(
            coordinator.process(queue_message()).await,
            QueueDisposition::Acknowledge
        );
        let record = store.get_run(RunId::parse(RUN_ID_TEXT).unwrap()).unwrap();
        assert_eq!(
            record.lifecycle_state,
            LocalLifecycleState::ExecutionTerminal
        );
        assert_eq!(record.recovery_action, RecoveryAction::OwnedElsewhere);
        assert!(store.pending_callbacks().unwrap().is_empty());
        assert!(store.intake_capacity_available().unwrap());
        assert_eq!(senku.calls.load(Ordering::SeqCst), 0);
        assert_eq!(coordinator.metrics().senku_task_admission_successes, 0);
    }

    #[tokio::test]
    // Soyuz requirements: QUEUE-MESSAGE-01, WORKER-CLAIM-01, WORKER-START-01.
    async fn supervisor_launch_failure_retries_same_run_then_accepts_after_launch() {
        let server = MockServer::start().await;
        configure_success(&server, "running").await;
        let directory = tempdir().unwrap();
        let store =
            SqliteStore::open(directory.path().join("private-state/state.sqlite3")).unwrap();
        let socket_path = directory.path().join("supervisor.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        let launch_count = Arc::new(AtomicUsize::new(0));
        let server_launch_count = Arc::clone(&launch_count);
        let supervisor_server = tokio::spawn(async move {
            let responses = [
                None,
                Some(b"{\"ok\":true,\"result\":\"accepted\"}\n".as_slice()),
            ];
            for response in responses {
                let (stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
                    .await
                    .expect("coordinator did not retry supervisor launch")
                    .unwrap();
                let mut reader = BufReader::new(stream);
                let mut request_line = String::new();
                reader.read_line(&mut request_line).await.unwrap();
                let request: serde_json::Value = serde_json::from_str(&request_line).unwrap();
                assert_eq!(request["command"], "launch");
                assert_eq!(request["runId"], RUN_ID_TEXT);
                server_launch_count.fetch_add(1, Ordering::SeqCst);
                if let Some(response) = response {
                    reader.get_mut().write_all(response).await.unwrap();
                }
            }
        });
        let supervisor =
            SupervisorIpcClient::new(socket_path, "test-supervisor-token-32-bytes-long").unwrap();
        let mut coordinator = AuthorizationCoordinator::new(
            soyuz_client(&server),
            store.clone(),
            WorkerId::parse("fossil-host-01").unwrap(),
        );
        coordinator.workload_kind = WorkloadKind::Synthetic;
        let coordinator = coordinator.with_supervisor_client(supervisor);

        let failed_launch = coordinator.process_with_reason(queue_message()).await;
        assert!(matches!(
            failed_launch.disposition,
            QueueDisposition::Retry { .. }
        ));
        assert_eq!(failed_launch.reason, "supervisor_launch_failed");
        let record = store.get_run(RunId::parse(RUN_ID_TEXT).unwrap()).unwrap();
        assert_eq!(
            record.lifecycle_state,
            LocalLifecycleState::StartAuthorizationPersisted
        );
        assert!(record.start_authorized);
        assert!(store.execution_descriptor(record.run_id).unwrap().is_some());
        assert!(!store.execution_capacity_available().unwrap());

        let accepted_launch = coordinator.process_with_reason(queue_message()).await;
        assert_eq!(accepted_launch.disposition, QueueDisposition::Acknowledge);
        assert_eq!(accepted_launch.reason, "supervisor_launch_accepted");
        supervisor_server.await.unwrap();
        assert_eq!(launch_count.load(Ordering::SeqCst), 2);
        let record = store.get_run(RunId::parse(RUN_ID_TEXT).unwrap()).unwrap();
        assert_eq!(
            record.lifecycle_state,
            LocalLifecycleState::StartAuthorizationPersisted
        );
        assert!(record.start_authorized);
        assert!(store.execution_descriptor(record.run_id).unwrap().is_some());
        assert!(!store.execution_capacity_available().unwrap());
        assert_eq!(coordinator.metrics().claim_successes, 1);
        assert_eq!(coordinator.metrics().start_successes, 1);
    }

    #[tokio::test]
    // Soyuz requirements: WORKER-START-01 and CANCEL-RUNNING-01.
    async fn canonical_cancellation_after_started_keeps_the_execution_gate_closed() {
        let server = MockServer::start().await;
        configure_success(&server, "cancel_requested").await;
        let directory = tempdir().unwrap();
        let store =
            SqliteStore::open(directory.path().join("private-state/state.sqlite3")).unwrap();
        let coordinator = AuthorizationCoordinator::new(
            soyuz_client(&server),
            store.clone(),
            WorkerId::parse("fossil-host-01").unwrap(),
        );

        assert_eq!(
            coordinator.process(queue_message()).await,
            QueueDisposition::Acknowledge
        );
        assert_eq!(
            store
                .get_run(RunId::parse(RUN_ID_TEXT).unwrap())
                .unwrap()
                .lifecycle_state,
            LocalLifecycleState::ExecutionTerminal
        );
        let callbacks = store.pending_callbacks().unwrap();
        assert_eq!(callbacks.len(), 1);
        assert!(matches!(
            callbacks[0].payload,
            CallbackPayload::Cancelled { .. }
        ));
        assert!(store.execution_capacity_available().unwrap());
    }

    #[tokio::test]
    // Soyuz requirements: CALLBACK-IDEMPOTENCY-01 and WORKER-FAIL-01.
    async fn persisted_failure_callback_replays_the_same_fenced_request() {
        let server = MockServer::start().await;
        configure_success(&server, "running").await;
        let directory = tempdir().unwrap();
        let store =
            SqliteStore::open(directory.path().join("private-state/state.sqlite3")).unwrap();
        let worker = WorkerId::parse("fossil-host-01").unwrap();
        let coordinator =
            AuthorizationCoordinator::new(soyuz_client(&server), store.clone(), worker.clone());
        assert_eq!(
            coordinator.process(queue_message()).await,
            QueueDisposition::Acknowledge
        );

        let run_id = RunId::parse(RUN_ID_TEXT).unwrap();
        let claim_callback_id = store.get_run(run_id).unwrap().claim_callback_id.unwrap();
        let event_id = EventId::parse("ea870068-6723-4b70-9e9f-53b8271e032d").unwrap();
        let callback = CallbackOutboxRecord::new(
            event_id,
            run_id,
            CallbackPayload::Failed {
                worker_id: worker,
                claim_callback_id,
                completed_at_ms: 1_798_000_000_000,
                exit_code: Some(17),
                failure_class: "worker_runtime".to_owned(),
                failure_message: "Worker exited unexpectedly".to_owned(),
                outcome_summary: None,
            },
        );
        store
            .transition_terminal_with_callback(run_id, callback)
            .unwrap();
        Mock::given(method("POST"))
            .and(path(format!("/v1/worker/runs/{RUN_ID_TEXT}/failed")))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "contractVersion": "1",
                "callbackId": event_id.to_string(),
                "workerId": "fossil-host-01",
                "claimCallbackId": claim_callback_id.to_string(),
                "completedAt": "2026-12-23T04:26:40Z",
                "exitCode": 17,
                "failureClass": "worker_runtime",
                "failureMessage": "Worker exited unexpectedly"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {"status": "failed"},
                "requestId": "failure-request"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let result = coordinator.replay_pending_callbacks(10).await;
        assert_eq!(result.attempted, 1);
        assert_eq!(result.delivered, 1);
        assert_eq!(result.retried, 0);
        assert_eq!(result.blocked, 0);
        assert!(store.pending_callbacks().unwrap().is_empty());
    }

    #[tokio::test]
    // Soyuz requirements: CALLBACK-IDEMPOTENCY-01 and WORKER-CLAIM-FENCE-01.
    async fn stale_claim_callback_is_blocked_for_operator_review() {
        let server = MockServer::start().await;
        configure_success(&server, "running").await;
        let directory = tempdir().unwrap();
        let store =
            SqliteStore::open(directory.path().join("private-state/state.sqlite3")).unwrap();
        let worker = WorkerId::parse("fossil-host-01").unwrap();
        let coordinator =
            AuthorizationCoordinator::new(soyuz_client(&server), store.clone(), worker.clone());
        assert_eq!(
            coordinator.process(queue_message()).await,
            QueueDisposition::Acknowledge
        );
        let run_id = RunId::parse(RUN_ID_TEXT).unwrap();
        let claim_callback_id = store.get_run(run_id).unwrap().claim_callback_id.unwrap();
        let event_id = EventId::parse("ec870068-6723-4b70-9e9f-53b8271e032d").unwrap();
        let callback = CallbackOutboxRecord::new(
            event_id,
            run_id,
            CallbackPayload::Cancelled {
                worker_id: worker,
                claim_callback_id,
                completed_at_ms: 1_798_000_000_000,
                exit_code: None,
                reason: Some("Cancellation confirmed".to_owned()),
                outcome_summary: None,
            },
        );
        store
            .transition_terminal_with_callback(run_id, callback)
            .unwrap();
        Mock::given(method("POST"))
            .and(path(format!("/v1/worker/runs/{RUN_ID_TEXT}/cancelled")))
            .respond_with(ResponseTemplate::new(409).set_body_json(serde_json::json!({
                "error": {
                    "code": "STALE_CLAIM",
                    "message": "claim is stale",
                    "requestId": "stale-request"
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let result = coordinator.replay_pending_callbacks(10).await;
        assert_eq!(result.attempted, 1);
        assert_eq!(result.blocked, 1);
        assert_eq!(store.callback_outbox_counts().unwrap(), (0, 1));
        assert_eq!(
            store.get_run(run_id).unwrap().callback_delivery,
            fossil_core::lifecycle::CallbackDeliveryState::Blocked
        );
    }
}
