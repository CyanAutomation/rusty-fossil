#[allow(dead_code)]
mod support;

use async_trait::async_trait;
use fossil_core::contract::{ContractVersion, SoyuzRunStatus};
use fossil_core::ids::{ClaimCallbackId, RunId, WorkerId};
use fossil_core::queue::QueueEnvelope;
#[cfg(feature = "managed-fleet-qualification")]
use fossil_core::queue::{PublishMode, TaskMode};
use fossil_soyuz::{
    FleetAssignment, FleetAssignmentScope, ManagedFleetAssignmentApi, ManagedFleetClaimResponse,
    SoyuzApi, SoyuzClient, SoyuzClientConfig, SoyuzClientError, WorkerClaimRequest,
};
#[cfg(feature = "managed-fleet-qualification")]
use fossil_storage::ExecutionDescriptor;
use fossil_storage::{ManagedClaimOutboxState, SqliteStore};
use rusty_fossil::coordinator::AuthorizationCoordinator;
#[cfg(feature = "managed-fleet-qualification")]
use rusty_fossil::coordinator::{RecoveryManager, RecoveryOutcome};
use rusty_fossil::managed_fleet::ManagedFleetRuntime;
use secrecy::SecretString;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use support::soyuz_simulator::SoyuzSimulator;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use url::Url;
use uuid::Uuid;

const SOYUZ_TOKEN: &str = "managed-fleet-offline-simulator-token";

struct LostReplyAssignmentApi {
    simulator: SoyuzSimulator,
    soyuz: SoyuzClient,
    envelope: QueueEnvelope,
    worker_id: WorkerId,
    callback_id: ClaimCallbackId,
    response: tokio::sync::Mutex<Option<FleetAssignment>>,
    calls: AtomicUsize,
    request_ids: tokio::sync::Mutex<Vec<Uuid>>,
}

struct SharedFleetReservation {
    owner: WorkerId,
    assignment: FleetAssignment,
}

struct SimulatedFleetNodeApi {
    simulator: SoyuzSimulator,
    soyuz: SoyuzClient,
    envelope: QueueEnvelope,
    worker_id: WorkerId,
    reservation: Arc<tokio::sync::Mutex<Option<SharedFleetReservation>>>,
}

#[async_trait]
impl ManagedFleetAssignmentApi for SimulatedFleetNodeApi {
    async fn claim_assignment(
        &self,
        _request_id: Uuid,
    ) -> Result<ManagedFleetClaimResponse, SoyuzClientError> {
        let mut reservation = self.reservation.lock().await;
        if let Some(current) = reservation.as_ref() {
            return if current.owner == self.worker_id {
                Ok(ManagedFleetClaimResponse {
                    assignment: Some(current.assignment.clone()),
                    retry_after: None,
                })
            } else {
                Ok(ManagedFleetClaimResponse {
                    assignment: None,
                    retry_after: Some(Duration::from_secs(2)),
                })
            };
        }

        let callback_id = ClaimCallbackId::new();
        self.soyuz
            .claim(WorkerClaimRequest {
                run_id: self.envelope.run_id,
                callback_id,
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
            .clone()
            .ok_or(SoyuzClientError::Protocol)?;
        let request = self.envelope.request.clone();
        let assignment = FleetAssignment {
            run_id: self.envelope.run_id,
            contract_version: ContractVersion::V1,
            created_at: self.envelope.created_at.clone(),
            correlation_id: self.envelope.correlation_id.clone(),
            request_id: self.envelope.request_id.clone(),
            request_hash: FleetAssignment::canonical_request_hash(&request)?,
            claim_callback_id,
            claim_expires_at,
            scope: FleetAssignmentScope {
                repo_url: request.repo_url.clone(),
                git_ref: request.git_ref.clone(),
                task_mode: request.task_mode.clone(),
                publish_mode: request.publish_mode.clone(),
            },
            request,
        };
        *reservation = Some(SharedFleetReservation {
            owner: self.worker_id.clone(),
            assignment: assignment.clone(),
        });
        Ok(ManagedFleetClaimResponse {
            assignment: Some(assignment),
            retry_after: None,
        })
    }

    async fn managed_heartbeat(&self, _active: u16) -> Result<String, SoyuzClientError> {
        Ok("enabled".to_owned())
    }
}

impl LostReplyAssignmentApi {
    fn new(
        simulator: SoyuzSimulator,
        soyuz: SoyuzClient,
        envelope: QueueEnvelope,
        worker_id: WorkerId,
    ) -> Self {
        Self {
            simulator,
            soyuz,
            envelope,
            worker_id,
            callback_id: ClaimCallbackId::new(),
            response: tokio::sync::Mutex::new(None),
            calls: AtomicUsize::new(0),
            request_ids: tokio::sync::Mutex::new(Vec::new()),
        }
    }

    async fn reserve_once(&self) -> Result<FleetAssignment, SoyuzClientError> {
        self.soyuz
            .claim(WorkerClaimRequest {
                run_id: self.envelope.run_id,
                callback_id: self.callback_id,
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
            .clone()
            .ok_or(SoyuzClientError::Protocol)?;
        let request = self.envelope.request.clone();
        Ok(FleetAssignment {
            run_id: self.envelope.run_id,
            contract_version: ContractVersion::V1,
            created_at: self.envelope.created_at.clone(),
            correlation_id: self.envelope.correlation_id.clone(),
            request_id: self.envelope.request_id.clone(),
            request_hash: FleetAssignment::canonical_request_hash(&request)?,
            claim_callback_id,
            claim_expires_at,
            scope: FleetAssignmentScope {
                repo_url: request.repo_url.clone(),
                git_ref: request.git_ref.clone(),
                task_mode: request.task_mode.clone(),
                publish_mode: request.publish_mode.clone(),
            },
            request,
        })
    }
}

#[async_trait]
impl ManagedFleetAssignmentApi for LostReplyAssignmentApi {
    async fn claim_assignment(
        &self,
        request_id: Uuid,
    ) -> Result<ManagedFleetClaimResponse, SoyuzClientError> {
        self.request_ids.lock().await.push(request_id);
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(assignment) = self.response.lock().await.clone() {
            return Ok(ManagedFleetClaimResponse {
                assignment: Some(assignment),
                retry_after: None,
            });
        }
        let assignment = self.reserve_once().await?;
        *self.response.lock().await = Some(assignment.clone());
        if attempt == 0 {
            // Model Soyuz committing the reservation followed by a lost HTTP reply.
            return Err(SoyuzClientError::Timeout);
        }
        Ok(ManagedFleetClaimResponse {
            assignment: Some(assignment),
            retry_after: None,
        })
    }

    async fn managed_heartbeat(&self, _active: u16) -> Result<String, SoyuzClientError> {
        Ok("enabled".to_owned())
    }
}

#[tokio::test]
async fn lost_assignment_reply_reuses_durable_request_and_never_claims_twice() {
    let directory = tempfile::tempdir().unwrap();
    let store_path = directory.path().join("node/state.sqlite3");
    let store = SqliteStore::open(&store_path).unwrap();
    let envelope = fresh_envelope();
    let run_id = envelope.run_id;
    let simulator = SoyuzSimulator::start(SOYUZ_TOKEN).await.unwrap();
    simulator
        .seed_queued_run_with_request(
            envelope.run_id,
            "managed-offline-1",
            envelope.request.clone(),
        )
        .await;
    let worker_id = WorkerId::parse("managed_node_a").unwrap();
    let soyuz = SoyuzClient::new(
        SoyuzClientConfig::new(
            Url::parse(&simulator.uri()).unwrap(),
            SecretString::from(SOYUZ_TOKEN),
            Duration::from_secs(2),
        )
        .unwrap(),
    )
    .unwrap();
    let adapter = Arc::new(LostReplyAssignmentApi::new(
        simulator.clone(),
        soyuz.clone(),
        envelope,
        worker_id.clone(),
    ));

    let request_id = store.prepare_managed_claim().unwrap().request_id;
    assert!(matches!(
        adapter.claim_assignment(request_id).await,
        Err(SoyuzClientError::Timeout)
    ));
    assert_eq!(
        store.prepare_managed_claim().unwrap().request_id,
        request_id
    );

    // Reopen the durable store to exercise process restart between the lost reply and replay.
    let reopened = SqliteStore::open(&store_path).unwrap();
    let pending = reopened.prepare_managed_claim().unwrap();
    assert_eq!(pending.request_id, request_id);
    let response = adapter.claim_assignment(pending.request_id).await.unwrap();
    let assigned = reopened
        .record_managed_claim_response(pending.request_id, response.assignment, None)
        .unwrap();
    assert_eq!(assigned.state, ManagedClaimOutboxState::Assigned);
    assert_eq!(
        *adapter.request_ids.lock().await,
        vec![request_id, request_id]
    );

    let assignment = assigned.assignment.unwrap().into_queue_envelope().unwrap();
    let coordinator = AuthorizationCoordinator::new(Arc::new(soyuz), reopened.clone(), worker_id);
    let (first_disposition, racing_disposition) = tokio::join!(
        coordinator.process_managed_assignment(assignment.clone()),
        coordinator.process_managed_assignment(assignment.clone())
    );
    assert_eq!(
        first_disposition,
        fossil_queue::QueueDisposition::Acknowledge
    );
    assert_eq!(
        racing_disposition,
        fossil_queue::QueueDisposition::Acknowledge
    );
    let first = simulator
        .snapshot(assignment.envelope.run_id)
        .await
        .unwrap();
    assert_eq!(first.status, SoyuzRunStatus::Running);
    assert_eq!(first.request_count("claim"), 1);
    assert_eq!(first.request_count("started"), 1);

    // Racing/replaying the persisted assignment only reconciles existing fences.
    let replay = simulator.snapshot(run_id).await.unwrap();
    assert_eq!(replay.request_count("claim"), 1);
    assert_eq!(replay.request_count("started"), 1);
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 2);
}

struct HeldOutboxProbe {
    claim_calls: AtomicUsize,
}

#[async_trait]
impl ManagedFleetAssignmentApi for HeldOutboxProbe {
    async fn claim_assignment(
        &self,
        _request_id: Uuid,
    ) -> Result<ManagedFleetClaimResponse, SoyuzClientError> {
        self.claim_calls.fetch_add(1, Ordering::SeqCst);
        Err(SoyuzClientError::Protocol)
    }

    async fn managed_heartbeat(&self, _active: u16) -> Result<String, SoyuzClientError> {
        Ok("enabled".to_owned())
    }
}

#[tokio::test]
async fn held_assigned_outbox_survives_restart_without_claim_or_launch() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("node/state.sqlite3");
    let worker_id = WorkerId::parse("fleet_node_held").unwrap();
    let store = SqliteStore::open(&path).unwrap();
    let pending = store.prepare_managed_claim().unwrap();
    let envelope = fresh_envelope();
    let claim_callback_id = ClaimCallbackId::new();
    let assignment = FleetAssignment {
        run_id: envelope.run_id,
        contract_version: ContractVersion::V1,
        created_at: envelope.created_at.clone(),
        correlation_id: envelope.correlation_id.clone(),
        request_id: envelope.request_id.clone(),
        request_hash: FleetAssignment::canonical_request_hash(&envelope.request).unwrap(),
        claim_callback_id,
        claim_expires_at: (OffsetDateTime::now_utc() + time::Duration::minutes(2))
            .format(&Rfc3339)
            .unwrap(),
        scope: FleetAssignmentScope {
            repo_url: envelope.request.repo_url.clone(),
            git_ref: envelope.request.git_ref.clone(),
            task_mode: envelope.request.task_mode.clone(),
            publish_mode: envelope.request.publish_mode.clone(),
        },
        request: envelope.request,
    };
    store
        .record_managed_claim_response(pending.request_id, Some(assignment), None)
        .unwrap();
    drop(store);

    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "PRAGMA ignore_check_constraints = ON;
             UPDATE managed_claim_outbox SET assignment_json = NULL WHERE singleton = 1;",
        )
        .unwrap();
    drop(connection);

    let restarted_store = SqliteStore::open(&path).unwrap();
    let held = restarted_store.managed_claim_outbox().unwrap().unwrap();
    assert_eq!(held.request_id, pending.request_id);
    assert_eq!(held.state, ManagedClaimOutboxState::Held);
    assert!(
        restarted_store
            .managed_claim_reconciliation_required()
            .unwrap()
    );
    assert!(!restarted_store.intake_capacity_available().unwrap());

    let simulator = SoyuzSimulator::start(SOYUZ_TOKEN).await.unwrap();
    let soyuz = SoyuzClient::new(
        SoyuzClientConfig::new(
            Url::parse(&simulator.uri()).unwrap(),
            SecretString::from(SOYUZ_TOKEN),
            Duration::from_secs(2),
        )
        .unwrap(),
    )
    .unwrap();
    let coordinator = Arc::new(AuthorizationCoordinator::new(
        Arc::new(soyuz),
        restarted_store.clone(),
        worker_id.clone(),
    ));
    let api = Arc::new(HeldOutboxProbe {
        claim_calls: AtomicUsize::new(0),
    });
    let runtime = ManagedFleetRuntime::new(
        worker_id,
        api.clone(),
        coordinator,
        restarted_store.clone(),
        Duration::from_secs(15),
    );
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let runtime_task = tokio::spawn(runtime.run(shutdown_rx));
    tokio::time::sleep(Duration::from_millis(25)).await;
    shutdown_tx.send(true).unwrap();
    runtime_task.await.unwrap();

    assert_eq!(api.claim_calls.load(Ordering::SeqCst), 0);
    assert_eq!(restarted_store.run_count().unwrap(), 0);
    let still_held = restarted_store.prepare_managed_claim().unwrap();
    assert_eq!(still_held.request_id, pending.request_id);
    assert_eq!(still_held.state, ManagedClaimOutboxState::Held);
}

#[tokio::test]
#[cfg(feature = "managed-fleet-qualification")]
async fn managed_fixture_rejects_non_fixture_assignment_before_claim_or_start() {
    let directory = tempfile::tempdir().unwrap();
    let worker_id = WorkerId::parse("fleet_fixture_node").unwrap();
    let store = SqliteStore::open(directory.path().join("state.sqlite3")).unwrap();
    let simulator = SoyuzSimulator::start(SOYUZ_TOKEN).await.unwrap();
    let soyuz = SoyuzClient::new(
        SoyuzClientConfig::new(
            Url::parse(&simulator.uri()).unwrap(),
            SecretString::from(SOYUZ_TOKEN),
            Duration::from_secs(2),
        )
        .unwrap(),
    )
    .unwrap();
    let coordinator = AuthorizationCoordinator::new(Arc::new(soyuz), store.clone(), worker_id)
        .with_managed_fleet_synthetic_fixture_for_test();

    for mismatch in ["repository", "prompt", "publish_mode"] {
        let mut envelope = fixture_envelope();
        match mismatch {
            "repository" => {
                envelope.request.repo_url =
                    Url::parse("https://github.com/other/repository").unwrap();
            }
            "prompt" => envelope.request.task_prompt = Some("a different task".to_owned()),
            "publish_mode" => envelope.request.publish_mode = PublishMode::Pr,
            _ => unreachable!(),
        }
        let run_id = envelope.run_id;
        simulator
            .seed_queued_run_with_request(
                run_id,
                format!("managed-fixture-denied-{mismatch}"),
                envelope.request.clone(),
            )
            .await;
        let assignment = FleetAssignment {
            run_id,
            contract_version: ContractVersion::V1,
            created_at: envelope.created_at.clone(),
            correlation_id: envelope.correlation_id.clone(),
            request_id: envelope.request_id.clone(),
            request_hash: FleetAssignment::canonical_request_hash(&envelope.request).unwrap(),
            claim_callback_id: ClaimCallbackId::new(),
            claim_expires_at: (OffsetDateTime::now_utc() + time::Duration::minutes(2))
                .format(&Rfc3339)
                .unwrap(),
            scope: FleetAssignmentScope {
                repo_url: envelope.request.repo_url.clone(),
                git_ref: envelope.request.git_ref.clone(),
                task_mode: envelope.request.task_mode.clone(),
                publish_mode: envelope.request.publish_mode.clone(),
            },
            request: envelope.request,
        }
        .into_queue_envelope()
        .unwrap();

        assert_eq!(
            coordinator.process_managed_assignment(assignment).await,
            fossil_queue::QueueDisposition::Acknowledge,
            "{mismatch} scope must be rejected before managed admission"
        );
        let canonical = simulator.snapshot(run_id).await.unwrap();
        assert_eq!(canonical.status, SoyuzRunStatus::Queued);
        assert_eq!(canonical.request_count("claim"), 0);
        assert_eq!(canonical.request_count("started"), 0);
        assert_eq!(canonical.callback_count("completed"), 0);
        assert_eq!(canonical.request_count("publication-intents"), 0);
        assert_eq!(store.run_count().unwrap(), 0);
        assert!(store.container_launch(run_id).unwrap().is_none());
    }
}

#[tokio::test]
#[cfg(feature = "managed-fleet-qualification")]
async fn managed_fixture_recovers_persisted_assignment_after_restart_without_duplicate_start() {
    let directory = tempfile::tempdir().unwrap();
    let store_path = directory.path().join("node/state.sqlite3");
    let store = SqliteStore::open(&store_path).unwrap();
    let worker_id = WorkerId::parse("fleet_fixture_recovery_node").unwrap();
    let envelope = fixture_envelope();
    let run_id = envelope.run_id;
    let simulator = SoyuzSimulator::start(SOYUZ_TOKEN).await.unwrap();
    simulator
        .seed_queued_run_with_request(run_id, "managed-fixture-recovery", envelope.request.clone())
        .await;
    let soyuz = SoyuzClient::new(
        SoyuzClientConfig::new(
            Url::parse(&simulator.uri()).unwrap(),
            SecretString::from(SOYUZ_TOKEN),
            Duration::from_secs(2),
        )
        .unwrap(),
    )
    .unwrap();
    let assignment = claim_fixture_assignment(&simulator, &soyuz, &envelope, &worker_id).await;
    let coordinator =
        AuthorizationCoordinator::new(Arc::new(soyuz.clone()), store.clone(), worker_id.clone())
            .with_managed_fleet_synthetic_fixture_for_test();

    assert_eq!(
        coordinator.process_managed_assignment(assignment).await,
        fossil_queue::QueueDisposition::Acknowledge
    );
    let first = simulator.snapshot(run_id).await.unwrap();
    assert_eq!(first.status, SoyuzRunStatus::Running);
    assert_eq!(first.callback_count("started"), 1);
    assert_eq!(
        store.get_run(run_id).unwrap().lifecycle_state,
        fossil_core::lifecycle::LocalLifecycleState::StartAuthorizationPersisted
    );
    let persisted = store.execution_descriptor(run_id).unwrap().unwrap();
    assert!(persisted.managed_assignment_provenance.is_some());
    drop(coordinator);

    // Reopen state exactly as a controller restart would. Recovery must derive
    // its narrow managed scope from durable trusted assignment provenance.
    let restarted_store = SqliteStore::open(&store_path).unwrap();
    let restarted = Arc::new(
        AuthorizationCoordinator::new(Arc::new(soyuz), restarted_store.clone(), worker_id)
            .with_managed_fleet_synthetic_fixture_for_test(),
    );
    let reads_before = first.request_count("read");
    let outcome = RecoveryManager::new(restarted.clone())
        .reconcile_run(run_id)
        .await;
    assert_eq!(
        outcome,
        RecoveryOutcome::Recovered,
        "record={:?}, descriptor={:?}, canonical={:?}",
        restarted_store.get_run(run_id),
        restarted_store.execution_descriptor(run_id),
        simulator.snapshot(run_id).await.unwrap().audit_json()
    );

    let recovered = simulator.snapshot(run_id).await.unwrap();
    assert_eq!(recovered.request_count("read"), reads_before + 3);
    assert_eq!(recovered.request_count("claim"), 1);
    assert_eq!(recovered.callback_count("started"), 1);
    assert_eq!(recovered.callback_count("completed"), 0);
    assert_eq!(recovered.request_count("publication-intents"), 0);
    assert_eq!(recovered.request_count("publication-manifests"), 0);
}

#[tokio::test]
#[cfg(feature = "managed-fleet-qualification")]
async fn managed_fixture_recovery_rejects_a_non_managed_stored_record() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(directory.path().join("state.sqlite3")).unwrap();
    let worker_id = WorkerId::parse("fleet_fixture_unmanaged_node").unwrap();
    let envelope = fixture_envelope();
    let created_at_ms = envelope.created_at_unix_ms().unwrap();
    store
        .observe_run_at(envelope.run_id, worker_id.clone(), created_at_ms)
        .unwrap();
    store
        .transition(
            envelope.run_id,
            fossil_core::lifecycle::LocalLifecycleState::MessageValidated,
        )
        .unwrap();
    store
        .persist_execution_descriptor(ExecutionDescriptor::from(&envelope))
        .unwrap();

    let simulator = SoyuzSimulator::start(SOYUZ_TOKEN).await.unwrap();
    simulator
        .seed_queued_run_with_request(
            envelope.run_id,
            "unmanaged-fixture-record",
            envelope.request,
        )
        .await;
    let soyuz = SoyuzClient::new(
        SoyuzClientConfig::new(
            Url::parse(&simulator.uri()).unwrap(),
            SecretString::from(SOYUZ_TOKEN),
            Duration::from_secs(2),
        )
        .unwrap(),
    )
    .unwrap();
    let coordinator = Arc::new(
        AuthorizationCoordinator::new(Arc::new(soyuz), store, worker_id)
            .with_managed_fleet_synthetic_fixture_for_test(),
    );

    assert_eq!(
        RecoveryManager::new(coordinator)
            .reconcile_run(envelope.run_id)
            .await,
        RecoveryOutcome::ManualReviewRequired
    );
    let canonical = simulator.snapshot(envelope.run_id).await.unwrap();
    assert_eq!(canonical.request_count("read"), 0);
    assert_eq!(canonical.callback_count("claim"), 0);
    assert_eq!(canonical.callback_count("started"), 0);
    assert_eq!(canonical.callback_count("completed"), 0);
    assert_eq!(canonical.request_count("publication-intents"), 0);
}

#[tokio::test]
#[cfg(feature = "managed-fleet-qualification")]
async fn managed_fixture_recovery_rejects_persisted_scope_tampering() {
    let directory = tempfile::tempdir().unwrap();
    let worker_id = WorkerId::parse("fleet_fixture_tamper_node").unwrap();
    let simulator = SoyuzSimulator::start(SOYUZ_TOKEN).await.unwrap();

    for mismatch in ["repository", "prompt", "publish_mode"] {
        let store_path = directory.path().join(format!("{mismatch}.sqlite3"));
        let store = SqliteStore::open(&store_path).unwrap();
        let envelope = fixture_envelope();
        let run_id = envelope.run_id;
        simulator
            .seed_queued_run_with_request(
                run_id,
                format!("managed-fixture-tamper-{mismatch}"),
                envelope.request.clone(),
            )
            .await;
        let soyuz = SoyuzClient::new(
            SoyuzClientConfig::new(
                Url::parse(&simulator.uri()).unwrap(),
                SecretString::from(SOYUZ_TOKEN),
                Duration::from_secs(2),
            )
            .unwrap(),
        )
        .unwrap();
        let assignment = claim_fixture_assignment(&simulator, &soyuz, &envelope, &worker_id).await;
        let coordinator = AuthorizationCoordinator::new(
            Arc::new(soyuz.clone()),
            store.clone(),
            worker_id.clone(),
        )
        .with_managed_fleet_synthetic_fixture_for_test();
        assert_eq!(
            coordinator.process_managed_assignment(assignment).await,
            fossil_queue::QueueDisposition::Acknowledge
        );
        let before = simulator.snapshot(run_id).await.unwrap();
        assert_eq!(before.callback_count("started"), 1);
        assert!(
            store
                .execution_descriptor(run_id)
                .unwrap()
                .unwrap()
                .managed_assignment_provenance
                .is_some()
        );
        drop(coordinator);
        drop(store);

        let connection = rusqlite::Connection::open(&store_path).unwrap();
        let mut descriptor: serde_json::Value = connection
            .query_row(
                "SELECT descriptor_json FROM execution_handoffs WHERE run_id = ?1",
                [run_id.to_string()],
                |row| row.get(0),
            )
            .map(|json: String| serde_json::from_str(&json).unwrap())
            .unwrap();
        let request = descriptor["request"].as_object_mut().unwrap();
        match mismatch {
            "repository" => {
                request.insert(
                    "repoUrl".to_owned(),
                    serde_json::json!("https://github.com/other/repository"),
                );
            }
            "prompt" => {
                request.insert(
                    "taskPrompt".to_owned(),
                    serde_json::json!("different prompt"),
                );
            }
            "publish_mode" => {
                request.insert("publishMode".to_owned(), serde_json::json!("pr"));
            }
            _ => unreachable!(),
        }
        connection
            .execute(
                "UPDATE execution_handoffs SET descriptor_json = ?1 WHERE run_id = ?2",
                rusqlite::params![descriptor.to_string(), run_id.to_string()],
            )
            .unwrap();
        drop(connection);

        let restarted_store = SqliteStore::open(&store_path).unwrap();
        let restarted = Arc::new(
            AuthorizationCoordinator::new(Arc::new(soyuz), restarted_store, worker_id.clone())
                .with_managed_fleet_synthetic_fixture_for_test(),
        );
        assert_eq!(
            RecoveryManager::new(restarted).reconcile_run(run_id).await,
            RecoveryOutcome::ManualReviewRequired,
            "tampered {mismatch} scope must not enter fixture recovery"
        );
        let after = simulator.snapshot(run_id).await.unwrap();
        assert_eq!(after.request_count("read"), before.request_count("read"));
        assert_eq!(after.callback_count("claim"), 1);
        assert_eq!(after.callback_count("started"), 1);
        assert_eq!(after.callback_count("completed"), 0);
        assert_eq!(after.request_count("publication-intents"), 0);
        assert_eq!(after.request_count("publication-manifests"), 0);
    }
}

#[tokio::test]
async fn two_independent_nodes_race_for_one_assignment_and_only_winner_starts() {
    let directory = tempfile::tempdir().unwrap();
    let node_a = WorkerId::parse("fleet_node_a").unwrap();
    let node_b = WorkerId::parse("fleet_node_b").unwrap();
    let identity_a = open_identity(directory.path(), "a", node_a.clone());
    let identity_b = open_identity(directory.path(), "b", node_b.clone());
    assert_ne!(identity_a.public_key(), identity_b.public_key());

    let store_a = SqliteStore::open(directory.path().join("a/state.sqlite3")).unwrap();
    let store_b = SqliteStore::open(directory.path().join("b/state.sqlite3")).unwrap();
    let request_a = store_a.prepare_managed_claim().unwrap().request_id;
    let request_b = store_b.prepare_managed_claim().unwrap().request_id;
    assert_ne!(request_a, request_b);
    let envelope = fresh_envelope();
    let run_id = envelope.run_id;
    let simulator = SoyuzSimulator::start(SOYUZ_TOKEN).await.unwrap();
    simulator
        .seed_queued_run_with_request(run_id, "managed-two-node-race", envelope.request.clone())
        .await;
    let soyuz = SoyuzClient::new(
        SoyuzClientConfig::new(
            Url::parse(&simulator.uri()).unwrap(),
            SecretString::from(SOYUZ_TOKEN),
            Duration::from_secs(2),
        )
        .unwrap(),
    )
    .unwrap();
    let reservation = Arc::new(tokio::sync::Mutex::new(None));
    let api_a = SimulatedFleetNodeApi {
        simulator: simulator.clone(),
        soyuz: soyuz.clone(),
        envelope: envelope.clone(),
        worker_id: node_a.clone(),
        reservation: Arc::clone(&reservation),
    };
    let api_b = SimulatedFleetNodeApi {
        simulator: simulator.clone(),
        soyuz: soyuz.clone(),
        envelope,
        worker_id: node_b.clone(),
        reservation,
    };
    let (response_a, response_b) = tokio::join!(
        api_a.claim_assignment(request_a),
        api_b.claim_assignment(request_b)
    );
    let response_a = response_a.unwrap();
    let response_b = response_b.unwrap();
    let assigned_a = store_a
        .record_managed_claim_response(
            request_a,
            response_a.assignment,
            response_a
                .retry_after
                .map(|duration| duration.as_secs().clamp(1, 300) as u16),
        )
        .unwrap();
    let assigned_b = store_b
        .record_managed_claim_response(
            request_b,
            response_b.assignment,
            response_b
                .retry_after
                .map(|duration| duration.as_secs().clamp(1, 300) as u16),
        )
        .unwrap();
    assert_ne!(
        assigned_a.assignment.is_some(),
        assigned_b.assignment.is_some()
    );

    let (winner_store, winner_id, assignment) = if let Some(assignment) = assigned_a.assignment {
        (store_a, node_a, assignment.into_queue_envelope().unwrap())
    } else {
        (
            store_b,
            node_b,
            assigned_b
                .assignment
                .unwrap()
                .into_queue_envelope()
                .unwrap(),
        )
    };
    let coordinator = AuthorizationCoordinator::new(Arc::new(soyuz), winner_store, winner_id);
    assert_eq!(
        coordinator.process_managed_assignment(assignment).await,
        fossil_queue::QueueDisposition::Acknowledge
    );
    let canonical = simulator.snapshot(run_id).await.unwrap();
    assert_eq!(canonical.status, SoyuzRunStatus::Running);
    assert_eq!(canonical.request_count("claim"), 1);
    assert_eq!(canonical.request_count("started"), 1);
}

fn open_identity(
    directory: &Path,
    suffix: &str,
    worker_id: WorkerId,
) -> fossil_soyuz::fleet::Identity {
    let identity_dir = directory.join(format!("identity-{suffix}"));
    std::fs::create_dir(&identity_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&identity_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = identity_dir.join("node.pk8");
    fossil_soyuz::fleet::Identity::open(&path, worker_id, 1).unwrap()
}

fn fresh_envelope() -> QueueEnvelope {
    let fixture = QueueEnvelope::parse(include_bytes!(
        "../../fossil-core/tests/fixtures/queue-v1-valid.json"
    ))
    .unwrap();
    let now = OffsetDateTime::now_utc();
    let run_id = RunId::parse(&Uuid::now_v7().to_string()).unwrap();
    let trace_id = Uuid::now_v7().to_string();
    QueueEnvelope {
        contract_version: ContractVersion::V1,
        run_id,
        created_at: now.format(&Rfc3339).unwrap(),
        correlation_id: trace_id.clone(),
        request_id: Uuid::now_v7().to_string(),
        request: fixture.request,
    }
}

#[cfg(feature = "managed-fleet-qualification")]
fn fixture_envelope() -> QueueEnvelope {
    let mut envelope = fresh_envelope();
    envelope.request.repo_url =
        Url::parse(fossil_workspace::TEST_PI_FIXTURE_REPOSITORY_URL).unwrap();
    envelope.request.git_ref = "main".to_owned();
    envelope.request.task_mode = TaskMode::Patch;
    envelope.request.task_prompt = Some(fossil_workspace::TEST_PI_FIXTURE_TASK_PROMPT.to_owned());
    envelope.request.publish_mode = PublishMode::None;
    envelope
}

#[cfg(feature = "managed-fleet-qualification")]
async fn claim_fixture_assignment(
    simulator: &SoyuzSimulator,
    soyuz: &SoyuzClient,
    envelope: &QueueEnvelope,
    worker_id: &WorkerId,
) -> fossil_soyuz::ManagedQueueAssignment {
    let claim_callback_id = ClaimCallbackId::new();
    soyuz
        .claim(WorkerClaimRequest {
            run_id: envelope.run_id,
            callback_id: claim_callback_id,
            worker_id: worker_id.clone(),
            lease_seconds: Some(120),
        })
        .await
        .unwrap();
    let canonical = simulator.snapshot(envelope.run_id).await.unwrap();
    FleetAssignment {
        run_id: envelope.run_id,
        contract_version: ContractVersion::V1,
        created_at: envelope.created_at.clone(),
        correlation_id: envelope.correlation_id.clone(),
        request_id: envelope.request_id.clone(),
        request_hash: FleetAssignment::canonical_request_hash(&envelope.request).unwrap(),
        claim_callback_id,
        claim_expires_at: canonical.claim_expires_at.unwrap(),
        scope: FleetAssignmentScope {
            repo_url: envelope.request.repo_url.clone(),
            git_ref: envelope.request.git_ref.clone(),
            task_mode: envelope.request.task_mode.clone(),
            publish_mode: envelope.request.publish_mode.clone(),
        },
        request: envelope.request.clone(),
    }
    .into_queue_envelope()
    .unwrap()
}
