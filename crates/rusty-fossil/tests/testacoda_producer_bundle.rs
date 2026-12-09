//! Opt-in, offline producer-handoff fixture. No Pi, Docker or production services.
#![cfg(feature = "test-support")]

#[allow(dead_code)]
mod support;

use fossil_core::ids::{ClaimCallbackId, EventId, RunId, WorkerId};
use fossil_core::lifecycle::LocalLifecycleState;
use fossil_core::queue::{CloudflarePullResponse, PublishMode};
use fossil_soyuz::{SoyuzApi, SoyuzClient, SoyuzClientConfig, StartedRequest, WorkerClaimRequest};
use fossil_storage::{CallbackPayload, ExecutionDescriptor, SqliteStore};
use fossil_workspace::{RepositoryPolicy, WorkspaceIdentity};
use ring::digest::{SHA256, digest};
use secrecy::SecretString;
use serde_json::json;
use std::{env, fs, path::Path, process::Command, time::Duration};
use support::soyuz_simulator::SoyuzSimulator;
use url::Url;
use uuid::Uuid;

const BASE: &str = "4b744aa54afb1d5acfc9436b8b9865febcb48127";
const BLOB: &str = "98b66347ab5b709095e62e5d827e3ae9b901f7ac";
const TARGET: &str = "https://github.com/CyanAutomation/testacoda";
const OLD: &str =
    "These source counts are estimates. See docs/metrics.md for the scan limits and methodology.";
const NEW: &str = "These source counts are estimates. See [docs/metrics.md](docs/metrics.md) for the scan limits and methodology.";
const MAX_DIFF_BYTES: u64 = 8192;
const VALIDATION: &str = "fixture:readme-exact-v1";

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .env_clear()
        .env("PATH", env::var_os("PATH").expect("PATH"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "core.hooksPath=/dev/null"])
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(output.status.success(), "local git failed: {args:?}");
    output.stdout
}

fn check_git_id(actual: &[u8], expected: &str) {
    assert_eq!(std::str::from_utf8(actual).unwrap().trim_end(), expected);
}

fn replacement(old: &str) -> Result<String, &'static str> {
    if old.lines().filter(|line| *line == OLD).count() != 1 || old.matches(OLD).count() != 1 {
        return Err("expected exactly one approved source line");
    }
    Ok(old.replacen(OLD, NEW, 1))
}

fn sha256(bytes: &[u8]) -> String {
    format!(
        "sha256:{}",
        digest(&SHA256, bytes)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}

#[test]
fn exact_line_replacement_preserves_every_other_byte() {
    assert_eq!(
        replacement(&format!("before\n{OLD}\nafter\n")).unwrap(),
        format!("before\n{NEW}\nafter\n")
    );
    assert!(replacement(&format!("prefix {OLD}\n")).is_err());
    assert!(replacement(&format!("{OLD}\n{OLD}\n")).is_err());
    assert!(replacement(NEW).is_err());
}

#[tokio::test]
#[ignore = "requires a separately staged, exact Testacoda local Git checkout and a private output directory"]
async fn export_verified_testacoda_producer_bundle() {
    let source = fs::canonicalize(
        env::var_os("FOSSIL_TESTACODA_SOURCE").expect("set local Testacoda checkout path"),
    )
    .unwrap();
    let output = env::var_os("FOSSIL_TESTACODA_BUNDLE").expect("set unused absolute bundle path");
    let output = Path::new(&output);
    assert!(
        output.is_absolute() && !output.exists(),
        "bundle output must be a new absolute path"
    );
    let parent = fs::canonicalize(output.parent().unwrap()).unwrap();
    assert!(
        !parent.starts_with(&source),
        "bundle must not be written into the source checkout"
    );
    let output = parent.join(output.file_name().unwrap());
    check_git_id(&git(&source, &["rev-parse", "--verify", "HEAD"]), BASE);
    check_git_id(
        &git(&source, &["rev-parse", "--verify", "HEAD:README.md"]),
        BLOB,
    );
    let original = git(&source, &["show", "HEAD:README.md"]);
    let expected = replacement(std::str::from_utf8(&original).unwrap()).unwrap();
    let producer_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let producer_revision = String::from_utf8(git(&producer_root, &["rev-parse", "HEAD"])).unwrap();
    assert!(
        git(
            &producer_root,
            &["status", "--porcelain", "--untracked-files=normal"]
        )
        .is_empty(),
        "run the exporter from a clean reviewed producer checkout"
    );

    let run_uuid = Uuid::now_v7();
    let run_id = RunId::parse(&run_uuid.to_string()).unwrap();
    let worker_id = WorkerId::parse("testacoda-fixture-worker").unwrap();
    let claim_id = ClaimCallbackId::parse(&Uuid::new_v4().to_string()).unwrap();
    let start_id = EventId::parse(&Uuid::now_v7().to_string()).unwrap();
    let artifact_id = Uuid::now_v7();
    let event_id = EventId::parse(&Uuid::now_v7().to_string()).unwrap();
    let raw = serde_json::from_slice::<CloudflarePullResponse>(include_bytes!(
        "../../fossil-core/tests/fixtures/cloudflare-pull-v1.json"
    ))
    .unwrap();
    let mut envelope = raw.result.unwrap().messages[0].decode_envelope().unwrap();
    envelope.run_id = run_id;
    envelope.request.repo_url = Url::parse(TARGET).unwrap();
    envelope.request.git_ref = "main".to_owned();
    envelope.request.task_mode = fossil_core::queue::TaskMode::Patch;
    envelope.request.publish_mode = PublishMode::Pr;
    envelope.request.task_prompt =
        Some("Apply the approved Testacoda README methodology link only.".to_owned());
    envelope.request.changed_files_allowlist = Some(vec!["README.md".to_owned()]);
    envelope.request.validation_commands = Some(vec![VALIDATION.to_owned()]);
    envelope.request.max_diff_bytes = Some(MAX_DIFF_BYTES);

    let temp = tempfile::tempdir().unwrap();
    let workspaces = temp.path().join("workspaces");
    fs::create_dir(&workspaces).unwrap();
    let policy = RepositoryPolicy::new(&workspaces, [TARGET]).unwrap();
    let mut preparation = envelope.request.clone();
    preparation.publish_mode = PublishMode::None;
    let workspace = policy
        .prepare_local_fixture_for_test(&preparation, &source, BASE, WorkspaceIdentity::new())
        .await
        .unwrap();
    let readme = workspace.path().join("README.md");
    assert_eq!(fs::read(&readme).unwrap(), original);
    fs::write(&readme, expected.as_bytes()).unwrap();

    let changes = policy.inspect_changes(&workspace).await.unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, "README.md");
    assert_eq!(changes[0].status, 'M');
    assert_eq!(changes[0].old_blob_sha, BLOB);
    assert_eq!(changes[0].old_mode, "100644");
    assert_eq!(changes[0].new_mode, "100644");
    assert_eq!(fs::read(&readme).unwrap(), expected.as_bytes());
    let diff = git(
        workspace.path(),
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "HEAD",
            "--",
            "README.md",
        ],
    );
    assert!(!diff.is_empty());
    let built = fossil_publication::build_artifact(
        &policy,
        &workspace,
        artifact_id,
        run_uuid,
        envelope.request.changed_files_allowlist.as_deref(),
        Some(MAX_DIFF_BYTES),
    )
    .await
    .unwrap();
    assert_eq!(built.artifact.base_sha, BASE);
    assert_eq!(built.artifact.base_ref, "main");
    assert_eq!(built.artifact.repository.owner, "cyanautomation");
    assert_eq!(built.artifact.repository.name, "testacoda");
    assert_eq!(built.artifact.file_count, 1);
    assert_eq!(built.digest, sha256(&built.canonical_json));

    // Exercise the same reservation and outbox producer as the native Pi fixture.
    // The local simulator is the only HTTP peer, never the real Soyuz Worker.
    let sim = SoyuzSimulator::start("fixture-testacoda-loopback-only")
        .await
        .unwrap();
    sim.seed_queued_run_with_request(
        run_id,
        "testacoda-producer-fixture",
        envelope.request.clone(),
    )
    .await;
    sim.configure_publication_policy_for_test(run_id, TARGET, "main", BASE, &["pr"])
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
            stage: Some("execute".to_owned()),
        })
        .await
        .unwrap();
    store
        .record_start_authorization(run_id, start.clone())
        .unwrap();
    assert!(store.reserve_execution_slot(run_id).unwrap());
    let gate = client.verify_execution_gate(&start).await.unwrap();
    store.mark_execution_active(run_id, gate).unwrap();

    let artifact = store
        .reserve_publication_artifact(
            run_id,
            worker_id.clone(),
            claim_id,
            artifact_id,
            event_id,
            built.canonical_json.clone(),
        )
        .unwrap();
    let receipt = client
        .upload_publication_manifest(
            run_id,
            &worker_id,
            claim_id,
            artifact_id,
            artifact.canonical_manifest.clone(),
        )
        .await
        .unwrap();
    assert_eq!(receipt.artifact_digest, built.digest);
    store
        .mark_publication_manifest_uploaded(run_id, artifact_id, &built.digest)
        .unwrap();
    store
        .enqueue_publication_validation_evidence(run_id, worker_id.clone(), claim_id)
        .unwrap();
    let pending = store.pending_callbacks().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].event_id, event_id);
    let payload = match &pending[0].payload {
        CallbackPayload::Event {
            payload,
            claim_callback_id,
            worker_id: callback_worker,
            ..
        } => {
            assert_eq!(claim_callback_id, &claim_id);
            assert_eq!(callback_worker, &worker_id);
            payload
        }
        _ => panic!("expected the producer's validation evidence"),
    };
    assert_eq!(
        payload["publicationEvidence"]["artifactDigest"],
        built.digest
    );
    let replay = rusty_fossil::coordinator::AuthorizationCoordinator::new(
        std::sync::Arc::new(client),
        store.clone(),
        worker_id.clone(),
    )
    .replay_pending_callbacks(1)
    .await;
    assert_eq!(replay.delivered, 1);
    let observed = sim.snapshot(run_id).await.unwrap();
    assert_eq!(observed.publication_evidence_count, 1);
    assert_eq!(observed.event_payloads.last().unwrap(), payload);

    let evidence = serde_json::to_vec(payload).unwrap();
    let entries = [
        ("manifest.json", artifact.canonical_manifest.as_slice()),
        ("change.diff", diff.as_slice()),
        ("validation-evidence.json", evidence.as_slice()),
    ];
    let hashes = entries
        .iter()
        .map(|(name, bytes)| ((*name).to_owned(), sha256(bytes)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let index = json!({
        "bundleVersion": 1, "producerRevision": producer_revision.trim_end(),
        "producerArch": env::consts::ARCH, "contractVersion": "1",
        "repository": TARGET, "baseRef": "main", "baseSha": BASE, "readmeBlob": BLOB,
        "runId": run_uuid, "claimCallbackId": claim_id, "startCallbackId": start_id,
        "workerId": worker_id, "artifactId": artifact_id, "validationEventId": event_id,
        "validation": {"id": VALIDATION, "outcome": "passed"},
        "artifactDigest": built.digest, "files": hashes,
        "fixture": "deterministic edit; real publication producer and storage; local Soyuz simulator"
    });

    // Only export the fixed, allowlisted payloads, not the workspace, DB or logs.
    // Expensive/failed runs leave no bundle; index.json is the completion marker.
    let staging = tempfile::tempdir_in(&parent).unwrap();
    for (name, bytes) in entries {
        fs::write(staging.path().join(name), bytes).unwrap();
    }
    fs::write(
        staging.path().join("index.json"),
        serde_json::to_vec_pretty(&index).unwrap(),
    )
    .unwrap();
    assert!(!output.exists(), "bundle output already exists");
    fs::rename(staging.path(), &output).unwrap();
}
