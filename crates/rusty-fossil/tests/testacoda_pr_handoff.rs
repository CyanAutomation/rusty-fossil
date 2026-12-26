//! Offline tests of the production trusted handoff. No external repository or service.
#![cfg(feature = "test-support")]
#[allow(dead_code)]
mod support;

use base64::Engine;
use fossil_core::ids::{ClaimCallbackId, EventId, QueueLeaseId, QueueMessageId, RunId, WorkerId};
use fossil_core::lifecycle::LocalLifecycleState;
use fossil_core::queue::{CloudflarePullResponse, PublishMode, TaskMode};
use fossil_queue::QueueDisposition;
use fossil_soyuz::{SoyuzApi, SoyuzClient, SoyuzClientConfig, StartedRequest, WorkerClaimRequest};
use fossil_storage::{CallbackOutboxRecord, CallbackPayload, ExecutionDescriptor, SqliteStore};
use fossil_supervisor::SupervisorIpcClient;
use fossil_supervisor::publication_handoff::handoff_validated_testacoda_pr_for;
use fossil_workspace::{
    RepositoryPolicy, TESTACODA_API_TASK_PROMPT, TESTACODA_PORTFOLIO_NEW_LINE,
    TESTACODA_PORTFOLIO_OLD_LINE, TESTACODA_PORTFOLIO_TASK_PROMPT, TESTACODA_README_NEW_LINE,
    TESTACODA_README_OLD_LINE, TESTACODA_REPOSITORY_URL, TESTACODA_TASK_PROMPT, TestacodaPrPolicy,
    WorkspaceIdentity,
};
use rusty_fossil::coordinator::AuthorizationCoordinator;
use secrecy::SecretString;
use std::sync::Arc;
use std::{fs, path::Path, process::Command, time::Duration};
use support::soyuz_simulator::SoyuzSimulator;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use url::Url;
use uuid::Uuid;

fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(path)
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[tokio::test]
async fn trusted_metrics_pr_handoff_replays_once_and_rejects_failed_validation() {
    exercise_handoff(TestacodaPrPolicy::MetricsV1).await;
}

#[tokio::test]
async fn trusted_api_pr_handoff_replays_once_and_rejects_failed_validation() {
    exercise_handoff(TestacodaPrPolicy::ApiV2).await;
}

#[tokio::test]
async fn trusted_task_approved_api_pr_handoff_replays_once_and_rejects_failed_validation() {
    exercise_handoff(TestacodaPrPolicy::ApiV3).await;
}

#[tokio::test]
async fn trusted_portfolio_pr_handoff_replays_once_and_rejects_unapproved_runs() {
    exercise_handoff(TestacodaPrPolicy::PortfolioV4).await;
}

async fn exercise_handoff(pr_policy: TestacodaPrPolicy) {
    let temp = tempfile::tempdir().unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let source = temp.path().join("source");
    let roots = temp.path().join("workspaces");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&roots).unwrap();
    fs::set_permissions(&roots, fs::Permissions::from_mode(0o700)).unwrap();
    git(&source, &["init", "--quiet", "-b", "main"]);
    git(&source, &["config", "user.name", "Fixture"]);
    git(
        &source,
        &["config", "user.email", "fixture@example.invalid"],
    );
    let (old_line, new_line, prompt) = match pr_policy {
        TestacodaPrPolicy::MetricsV1 => (
            TESTACODA_README_OLD_LINE,
            TESTACODA_README_NEW_LINE,
            TESTACODA_TASK_PROMPT,
        ),
        TestacodaPrPolicy::ApiV2 | TestacodaPrPolicy::ApiV3 => (
            "See docs/api.md for response details.",
            "See [docs/api.md](docs/api.md) for response details.",
            TESTACODA_API_TASK_PROMPT,
        ),
        TestacodaPrPolicy::PortfolioV4 => (
            TESTACODA_PORTFOLIO_OLD_LINE,
            TESTACODA_PORTFOLIO_NEW_LINE,
            TESTACODA_PORTFOLIO_TASK_PROMPT,
        ),
    };
    let original = format!("# Testacoda\n\n{old_line}\n");
    fs::write(source.join("README.md"), &original).unwrap();
    git(&source, &["add", "README.md"]);
    git(&source, &["commit", "--quiet", "-m", "fixture"]);
    let base = git(&source, &["rev-parse", "HEAD"]);
    let policy = RepositoryPolicy::new(&roots, [TESTACODA_REPOSITORY_URL]).unwrap();

    let raw: CloudflarePullResponse = serde_json::from_slice(include_bytes!(
        "../../fossil-core/tests/fixtures/cloudflare-pull-v1.json"
    ))
    .unwrap();
    let mut envelope = raw.result.as_ref().unwrap().messages[0]
        .decode_envelope()
        .unwrap();
    let run_uuid = Uuid::now_v7();
    let run_id = RunId::parse(&run_uuid.to_string()).unwrap();
    let worker_id = WorkerId::parse("testacoda-pr-fixture").unwrap();
    let claim_id = ClaimCallbackId::parse(&Uuid::new_v4().to_string()).unwrap();
    let start_id = EventId::parse(&Uuid::now_v7().to_string()).unwrap();
    envelope.run_id = run_id;
    envelope.created_at = OffsetDateTime::now_utc().format(&Rfc3339).unwrap();
    envelope.request.repo_url = Url::parse(TESTACODA_REPOSITORY_URL).unwrap();
    envelope.request.git_ref = "main".to_owned();
    envelope.request.task_mode = TaskMode::Patch;
    envelope.request.publish_mode = PublishMode::Pr;
    envelope.request.task_prompt = Some(prompt.to_owned());
    envelope.request.changed_files_allowlist = Some(vec!["README.md".to_owned()]);
    envelope.request.allowlist = None;
    envelope.request.validation_commands = None;
    envelope.request.validation = None;
    envelope.request.auto_lint_cleanup = None;
    envelope.request.max_diff_bytes = Some(8192);
    assert!(pr_policy.matches(&envelope.request));
    for change in 0..5 {
        let mut denied = envelope.request.clone();
        match change {
            0 => denied.publish_mode = PublishMode::None,
            1 => denied.git_ref = "other".to_owned(),
            2 => denied.changed_files_allowlist = Some(vec!["README.md".into(), "other".into()]),
            3 => denied.validation_commands = Some(vec!["arbitrary".into()]),
            _ => denied.max_diff_bytes = Some(8193),
        }
        assert!(!pr_policy.matches(&denied));
    }
    let mut preparation = envelope.request.clone();
    preparation.publish_mode = PublishMode::None;
    let workspace = policy
        .prepare_local_fixture_for_test(&preparation, &source, &base, WorkspaceIdentity::new())
        .await
        .unwrap();
    if pr_policy == TestacodaPrPolicy::PortfolioV4 {
        let blob = git(&source, &["rev-parse", "HEAD:README.md"]);
        assert!(
            policy
                .verify_testacoda_pr_base_for(&workspace, &base, &blob, pr_policy)
                .await
                .is_ok()
        );
        assert!(
            policy
                .verify_testacoda_pr_base_for(&workspace, &"a".repeat(40), &blob, pr_policy)
                .await
                .is_err()
        );
        assert!(
            policy
                .verify_testacoda_pr_base_for(&workspace, &base, &"b".repeat(40), pr_policy)
                .await
                .is_err()
        );
        assert!(
            policy
                .verify_testacoda_api_base_for(&workspace, &base, &blob)
                .await
                .is_err()
        );
    }
    let readme = workspace.path().join("README.md");

    let sim = SoyuzSimulator::start("offline-testacoda-pr-only")
        .await
        .unwrap();
    sim.seed_queued_run_with_request(run_id, worker_id.as_str(), envelope.request.clone())
        .await;
    sim.configure_publication_policy_for_test(
        run_id,
        TESTACODA_REPOSITORY_URL,
        "main",
        &base,
        &["pr"],
    )
    .await;
    let client = SoyuzClient::new(
        SoyuzClientConfig::new(
            Url::parse(&sim.uri()).unwrap(),
            SecretString::from(sim.token().to_owned()),
            Duration::from_secs(3),
        )
        .unwrap(),
    )
    .unwrap();
    let store = SqliteStore::open(temp.path().join("state.sqlite3")).unwrap();
    store.observe_run(run_id, worker_id.clone()).unwrap();
    store
        .persist_execution_descriptor(ExecutionDescriptor::from(&envelope))
        .unwrap();
    store
        .transition(run_id, LocalLifecycleState::MessageValidated)
        .unwrap();
    store
        .transition(run_id, LocalLifecycleState::CanonicalRunChecked)
        .unwrap();
    store.begin_claim_intent(run_id, claim_id).unwrap();
    let claim = client
        .claim(WorkerClaimRequest {
            run_id,
            callback_id: claim_id,
            worker_id: worker_id.clone(),
            lease_seconds: Some(120),
        })
        .await
        .unwrap();
    store.record_claim_authorization(run_id, claim).unwrap();
    store.begin_start_intent(run_id, start_id).unwrap();
    let start = client
        .started(StartedRequest {
            run_id,
            callback_id: start_id,
            worker_id: worker_id.clone(),
            claim_callback_id: Some(claim_id),
            started_at: None,
            stage: Some("execute".into()),
        })
        .await
        .unwrap();
    store
        .record_start_authorization(run_id, start.clone())
        .unwrap();
    assert!(store.reserve_execution_slot(run_id).unwrap());
    let gate = client.verify_execution_gate(&start).await.unwrap();
    store.mark_execution_active(run_id, gate.clone()).unwrap();

    // A wrong or additional edit must produce no upload, evidence or intent.
    fs::write(&readme, format!("{original}unexpected\n")).unwrap();
    assert!(
        handoff_validated_testacoda_pr_for(&store, &client, &gate, &policy, &workspace, pr_policy)
            .await
            .is_err()
    );
    let rejected = sim.snapshot(run_id).await.unwrap();
    assert_eq!(rejected.request_count("publication-manifests"), 0);
    assert_eq!(rejected.publication_evidence_count, 0);
    assert_eq!(rejected.eligible_publication_intent_count(), 0);
    assert!(store.publication_artifact(run_id).unwrap().is_none());

    fs::write(&readme, format!("# Testacoda\n\n{new_line}\n")).unwrap();
    // Each lost response occurs after the simulator committed the side effect.
    sim.fail_after_commit_once(run_id, "publication-manifests")
        .await;
    assert!(
        handoff_validated_testacoda_pr_for(&store, &client, &gate, &policy, &workspace, pr_policy)
            .await
            .is_err()
    );
    let artifact = store.publication_artifact(run_id).unwrap().unwrap();
    sim.fail_after_commit_once(run_id, "events").await;
    assert!(
        handoff_validated_testacoda_pr_for(&store, &client, &gate, &policy, &workspace, pr_policy)
            .await
            .is_err()
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    sim.fail_after_commit_once(run_id, "publication-intents")
        .await;
    // Hold the supervisor's replay response after Soyuz has committed it.
    // A concurrent controller relay must respect the in-flight deadline.
    let pause = sim.pause_next_event_response(run_id).await;
    let relay =
        AuthorizationCoordinator::new(Arc::new(client.clone()), store.clone(), worker_id.clone());
    let (handoff, ()) = tokio::join!(
        handoff_validated_testacoda_pr_for(&store, &client, &gate, &policy, &workspace, pr_policy),
        async {
            tokio::time::timeout(Duration::from_secs(2), pause.wait_committed())
                .await
                .expect("event response was not reached");
            assert_eq!(relay.replay_pending_callbacks(100).await.attempted, 0);
            pause.release();
        }
    );
    // The intent committed but its response was lost.
    assert!(handoff.is_err());
    handoff_validated_testacoda_pr_for(&store, &client, &gate, &policy, &workspace, pr_policy)
        .await
        .unwrap();
    let once = sim.snapshot(run_id).await.unwrap();
    let publication_id = once
        .publication_intent
        .as_ref()
        .unwrap()
        .publication_id
        .clone();
    assert_eq!(once.publication_evidence_count, 1);
    assert_eq!(once.callback_count("events"), 1);
    assert_eq!(once.request_count("events"), 2);
    assert_eq!(once.eligible_publication_intent_count(), 1);
    assert_eq!(
        store
            .publication_artifact(run_id)
            .unwrap()
            .unwrap()
            .artifact_id,
        artifact.artifact_id
    );

    // A duplicate handoff after restart/re-delivery reuses the durable identity.
    let reopened = SqliteStore::open(temp.path().join("state.sqlite3")).unwrap();
    handoff_validated_testacoda_pr_for(&reopened, &client, &gate, &policy, &workspace, pr_policy)
        .await
        .unwrap();
    let duplicate = sim.snapshot(run_id).await.unwrap();
    assert_eq!(
        duplicate
            .publication_intent
            .as_ref()
            .unwrap()
            .publication_id,
        publication_id
    );
    assert_eq!(duplicate.publication_evidence_count, 1);
    assert_eq!(duplicate.callback_count("events"), 1);
    assert_eq!(
        duplicate.request_count("publication-manifests"),
        once.request_count("publication-manifests")
    );
    assert_eq!(
        duplicate.request_count("publication-intents"),
        once.request_count("publication-intents")
    );

    // Persist the terminal result, then deliver the same logical run under a
    // new Queue message and lease after a controller restart. No IPC launch
    // or additional publication request is permitted.
    let terminal_id = EventId::parse(&Uuid::now_v7().to_string()).unwrap();
    reopened
        .transition_terminal_with_callback(
            run_id,
            CallbackOutboxRecord::new(
                terminal_id,
                run_id,
                CallbackPayload::Completed {
                    worker_id: worker_id.clone(),
                    claim_callback_id: claim_id,
                    completed_at_ms: 1_000,
                    exit_code: Some(0),
                    summary: None,
                    published_url: None,
                    changed_file_count: Some(1),
                    outcome_summary: None,
                },
            ),
        )
        .unwrap();
    let ipc = SupervisorIpcClient::new(temp.path().join("unused.sock"), "x".repeat(32)).unwrap();
    let coordinator = AuthorizationCoordinator::new(Arc::new(client), reopened, worker_id);
    let coordinator = match pr_policy {
        TestacodaPrPolicy::MetricsV1 => coordinator.with_testacoda_pr(),
        TestacodaPrPolicy::ApiV2 => coordinator.with_testacoda_pr_v2(),
        TestacodaPrPolicy::ApiV3 | TestacodaPrPolicy::PortfolioV4 => {
            let approval = temp.path().join("task-approval.json");
            let blob = git(&source, &["rev-parse", "HEAD:README.md"]);
            fs::write(
                &approval,
                serde_json::to_vec(&serde_json::json!({
                    "schemaVersion": if pr_policy == TestacodaPrPolicy::PortfolioV4 { 2 } else { 1 },
                    "runId": run_id, "commit": base, "readmeBlob": blob
                }))
                .unwrap(),
            )
            .unwrap();
            fs::set_permissions(&approval, fs::Permissions::from_mode(0o600)).unwrap();
            if pr_policy == TestacodaPrPolicy::PortfolioV4 {
                coordinator.with_testacoda_pr_v4(approval)
            } else {
                coordinator.with_testacoda_pr_v3(approval)
            }
        }
    }
    .with_supervisor_client(ipc.clone());
    let mut message = raw.result.unwrap().messages.remove(0);
    message.id = QueueMessageId::parse(format!("duplicate-{}", Uuid::now_v7())).unwrap();
    message.lease_id = QueueLeaseId::parse(format!("lease-{}", Uuid::now_v7())).unwrap();
    message.body =
        base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&envelope).unwrap());
    assert_eq!(
        coordinator.process(message).await,
        QueueDisposition::Acknowledge
    );
    assert_eq!(coordinator.metrics().duplicate_deliveries, 1);
    assert_eq!(ipc.metrics().requests, 0);
    let replay = sim.snapshot(run_id).await.unwrap();
    assert_eq!(
        replay.request_count("publication-intents"),
        once.request_count("publication-intents")
    );
    assert_eq!(replay.publication_evidence_count, 1);

    if matches!(
        pr_policy,
        TestacodaPrPolicy::ApiV3 | TestacodaPrPolicy::PortfolioV4
    ) {
        // A valid v2-shaped request for a different run must never reach Soyuz claim/start.
        let other_run = RunId::parse(&Uuid::now_v7().to_string()).unwrap();
        sim.seed_queued_run_with_request(
            other_run,
            "testacoda-pr-fixture",
            envelope.request.clone(),
        )
        .await;
        envelope.run_id = other_run;
        let mut message = serde_json::from_slice::<CloudflarePullResponse>(include_bytes!(
            "../../fossil-core/tests/fixtures/cloudflare-pull-v1.json"
        ))
        .unwrap()
        .result
        .unwrap()
        .messages
        .remove(0);
        message.body = base64::engine::general_purpose::STANDARD
            .encode(serde_json::to_vec(&envelope).unwrap());
        let disposition = coordinator.process(message.clone()).await;
        let rejected = sim.snapshot(other_run).await.unwrap();
        assert_eq!(
            rejected.request_count("claim"),
            0,
            "unapproved run reached claim"
        );
        assert_eq!(
            rejected.request_count("started"),
            0,
            "unapproved run reached start"
        );
        assert_eq!(disposition, QueueDisposition::Acknowledge);

        // Loss of the approval must retry without claiming the run.
        fs::remove_file(temp.path().join("task-approval.json")).unwrap();
        assert!(matches!(
            coordinator.process(message.clone()).await,
            QueueDisposition::Retry { .. }
        ));
        let unavailable = sim.snapshot(other_run).await.unwrap();
        assert_eq!(unavailable.request_count("claim"), 0);
        assert_eq!(unavailable.request_count("started"), 0);

        // A new operator approval permits the matching run to reach claim/start.
        let approval = temp.path().join("task-approval.json");
        let blob = git(&source, &["rev-parse", "HEAD:README.md"]);
        fs::write(
            &approval,
            serde_json::to_vec(&serde_json::json!({
                "schemaVersion": if pr_policy == TestacodaPrPolicy::PortfolioV4 { 2 } else { 1 },
                "runId": other_run, "commit": base, "readmeBlob": blob
            }))
            .unwrap(),
        )
        .unwrap();
        fs::set_permissions(&approval, fs::Permissions::from_mode(0o600)).unwrap();
        sim.configure_publication_policy_for_test(
            other_run,
            TESTACODA_REPOSITORY_URL,
            "main",
            &base,
            &["pr"],
        )
        .await;
        let _ = coordinator.process(message).await;
        let approved = sim.snapshot(other_run).await.unwrap();
        assert_eq!(approved.request_count("claim"), 1);
        assert_eq!(approved.request_count("started"), 1);
    }
}
