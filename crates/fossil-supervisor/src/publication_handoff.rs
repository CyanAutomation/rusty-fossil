use crate::SupervisorError;
use fossil_core::contract::OperationalEventType;
use fossil_core::ids::EventId;
use fossil_soyuz::{
    ExecutionGateAuthorization, OperationalEvent, PublicationIntentRequest, PublicationMode,
    SoyuzApi,
};
use fossil_storage::{CallbackPayload, SqliteStore};
use fossil_workspace::{PreparedWorkspace, RepositoryPolicy, TestacodaPrPolicy};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

fn now_ms() -> Result<i64, SupervisorError> {
    (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| SupervisorError::StateUnavailable)?
        .as_millis())
    .try_into()
    .map_err(|_| SupervisorError::StateUnavailable)
}

async fn verify_gate(
    soyuz: &dyn SoyuzApi,
    gate: &ExecutionGateAuthorization,
) -> Result<(), SupervisorError> {
    let started = soyuz
        .reconcile_started(
            gate.run_id(),
            gate.start_callback_id(),
            gate.worker_id().clone(),
            gate.claim_callback_id(),
        )
        .await
        .map_err(|_| SupervisorError::SoyuzUnavailable)?;
    let fresh = soyuz
        .verify_execution_gate(&started)
        .await
        .map_err(|_| SupervisorError::AuthorizationRejected)?;
    if &fresh != gate {
        return Err(SupervisorError::AuthorizationRejected);
    }
    Ok(())
}

/// Construct and deliver a trusted artifact and intent under a fresh Soyuz gate.
/// The caller must first verify the durable supervisor launch and operator profile.
#[cfg(feature = "test-support")]
pub async fn handoff_validated_testacoda_pr(
    store: &SqliteStore,
    soyuz: &dyn SoyuzApi,
    gate: &ExecutionGateAuthorization,
    policy: &RepositoryPolicy,
    workspace: &PreparedWorkspace,
) -> Result<(), SupervisorError> {
    handoff_validated_testacoda_pr_for(
        store,
        soyuz,
        gate,
        policy,
        workspace,
        TestacodaPrPolicy::MetricsV1,
    )
    .await
}

pub async fn handoff_validated_testacoda_pr_for(
    store: &SqliteStore,
    soyuz: &dyn SoyuzApi,
    gate: &ExecutionGateAuthorization,
    policy: &RepositoryPolicy,
    workspace: &PreparedWorkspace,
    pr_policy: TestacodaPrPolicy,
) -> Result<(), SupervisorError> {
    verify_gate(soyuz, gate).await?;
    let run_id = gate.run_id();
    let worker_id = gate.worker_id().clone();
    let claim_id = gate.claim_callback_id();
    let descriptor = store
        .execution_descriptor(run_id)
        .map_err(|_| SupervisorError::StateUnavailable)?
        .ok_or(SupervisorError::AuthorizationRejected)?;
    if !pr_policy.matches(&descriptor.request) {
        return Err(SupervisorError::AuthorizationRejected);
    }
    policy
        .validate_testacoda_readme_change_for(workspace, pr_policy)
        .await
        .map_err(|_| SupervisorError::AuthorizationRejected)?;
    let expected = policy
        .expected_testacoda_readme_for(workspace, pr_policy)
        .await
        .map_err(|_| SupervisorError::AuthorizationRejected)?;
    let expected_digest = ring::digest::digest(&ring::digest::SHA256, &expected)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let existing = store
        .publication_artifact(run_id)
        .map_err(|_| SupervisorError::StateUnavailable)?;
    let artifact_id = existing
        .as_ref()
        .map_or_else(Uuid::now_v7, |record| record.artifact_id);
    let validation_event_id = match existing.as_ref() {
        Some(record) => record.validation_event_id,
        None => EventId::parse(&Uuid::now_v7().to_string())
            .map_err(|_| SupervisorError::StateUnavailable)?,
    };
    let built = fossil_publication::build_artifact(
        policy,
        workspace,
        artifact_id,
        run_id.as_uuid(),
        descriptor.request.changed_files_allowlist.as_deref(),
        descriptor.request.max_diff_bytes,
    )
    .await
    .map_err(|_| SupervisorError::AuthorizationRejected)?;
    // Bind the uploaded content to the independently computed, validated base
    // bytes even if the worktree changed between validation and inspection.
    if built.artifact.base_sha != workspace.resolved_commit()
        || built.artifact.file_count != 1
        || !built.artifact.files.first().is_some_and(|file| {
            file.path == "README.md"
                && file.operation == "modify"
                && file
                    .content
                    .as_ref()
                    .is_some_and(|content| content.sha256 == expected_digest)
        })
    {
        return Err(SupervisorError::AuthorizationRejected);
    }
    let reserved = store
        .reserve_publication_artifact(
            run_id,
            worker_id.clone(),
            claim_id,
            artifact_id,
            validation_event_id,
            built.canonical_json,
        )
        .map_err(|_| SupervisorError::StateUnavailable)?;
    if !reserved.manifest_uploaded {
        let receipt = soyuz
            .upload_publication_manifest(
                run_id,
                &worker_id,
                claim_id,
                reserved.artifact_id,
                reserved.canonical_manifest.clone(),
            )
            .await
            .map_err(|_| SupervisorError::SoyuzUnavailable)?;
        if receipt.artifact_digest != reserved.artifact_digest {
            return Err(SupervisorError::AuthorizationRejected);
        }
        store
            .mark_publication_manifest_uploaded(run_id, artifact_id, &reserved.artifact_digest)
            .map_err(|_| SupervisorError::StateUnavailable)?;
    }
    store
        .enqueue_publication_validation_evidence(run_id, worker_id.clone(), claim_id)
        .map_err(|_| SupervisorError::StateUnavailable)?;

    if !store
        .publication_validation_delivered(run_id)
        .map_err(|_| SupervisorError::StateUnavailable)?
    {
        let callback = store
            .pending_callbacks()
            .map_err(|_| SupervisorError::StateUnavailable)?
            .into_iter()
            .find(|callback| callback.event_id == validation_event_id && callback.run_id == run_id)
            .ok_or(SupervisorError::StateUnavailable)?;
        let CallbackPayload::Event {
            event_type,
            worker_id: event_worker_id,
            claim_callback_id: event_claim_id,
            stage,
            step,
            timestamp_ms,
            payload,
        } = callback.payload
        else {
            return Err(SupervisorError::StateUnavailable);
        };
        if event_type != OperationalEventType::ValidationCompleted
            || event_worker_id != worker_id
            || event_claim_id != claim_id
        {
            return Err(SupervisorError::AuthorizationRejected);
        }
        let now = now_ms()?;
        // Fence the outbox while this request is in flight. A controller relay
        // may also replay it after the deadline if the sender crashes.
        store
            .begin_callback_attempt(validation_event_id, now, now.saturating_add(30_000))
            .map_err(|_| SupervisorError::StateUnavailable)?;
        let timestamp =
            OffsetDateTime::from_unix_timestamp_nanos(i128::from(timestamp_ms) * 1_000_000)
                .ok()
                .and_then(|time| time.format(&Rfc3339).ok())
                .ok_or(SupervisorError::StateUnavailable)?;
        let event = OperationalEvent {
            run_id,
            event_id: validation_event_id,
            worker_id: event_worker_id,
            claim_callback_id: Some(event_claim_id),
            event_type,
            stage,
            step,
            timestamp: Some(timestamp),
            payload: Some(payload),
        };
        match soyuz.event(event).await {
            Ok(authorization) => store
                .mark_callback_delivered(authorization)
                .map_err(|_| SupervisorError::StateUnavailable)?,
            Err(error) => {
                if error.is_retryable() {
                    // The request has returned. Release the in-flight delay and
                    // schedule a short retry from now. Both senders reuse the
                    // same durable event ID and payload if Soyuz already committed.
                    let _ = store.defer_callback(
                        validation_event_id,
                        "publication_evidence_retry",
                        now_ms()?.saturating_add(1_000),
                    );
                } else {
                    let _ =
                        store.block_callback(validation_event_id, "publication_evidence_rejected");
                }
                return Err(SupervisorError::SoyuzUnavailable);
            }
        }
    }
    if reserved.publication_id.is_some() {
        return Ok(());
    }
    verify_gate(soyuz, gate).await?;
    let receipt = soyuz
        .register_publication_intent(
            run_id,
            &worker_id,
            claim_id,
            PublicationIntentRequest {
                artifact_id,
                artifact_digest: reserved.artifact_digest,
                mode: PublicationMode::Pr,
                title: Some(
                    match pr_policy {
                        TestacodaPrPolicy::MetricsV1 => "Link source count methodology",
                        TestacodaPrPolicy::ApiV2 | TestacodaPrPolicy::ApiV3 => {
                            "Link API response documentation"
                        }
                        TestacodaPrPolicy::PortfolioV4 => "Link portfolio backup in README",
                    }
                    .to_owned(),
                ),
                body: Some(
                    match pr_policy {
                        TestacodaPrPolicy::MetricsV1 => {
                            "The trusted validator verified the README-only methodology link."
                        }
                        TestacodaPrPolicy::ApiV2 | TestacodaPrPolicy::ApiV3 => {
                            "The trusted validator verified the README-only API response link."
                        }
                        TestacodaPrPolicy::PortfolioV4 => {
                            "The trusted validator verified the README-only portfolio backup link."
                        }
                    }
                    .to_owned(),
                ),
            },
        )
        .await
        .map_err(|_| SupervisorError::SoyuzUnavailable)?;
    store
        .mark_publication_intent_registered(run_id, artifact_id, receipt.publication_id)
        .map_err(|_| SupervisorError::StateUnavailable)?;
    Ok(())
}
