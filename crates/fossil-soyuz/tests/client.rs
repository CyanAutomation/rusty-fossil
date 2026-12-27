use fossil_core::ids::{ClaimCallbackId, EventId, RunId, WorkerId};
use fossil_soyuz::{
    CompletedCallback, FleetAssignment, OperationalEvent, PublicationIntentRequest,
    PublicationMode, SoyuzApi, SoyuzClient, SoyuzClientConfig, SoyuzClientError, SoyuzRunRead,
    StartAuthorizationSource, StartedRequest, WorkerClaimRequest,
};
use secrecy::SecretString;
use serde_json::json;
use std::time::Duration;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use wiremock::matchers::{body_json, body_string, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[path = "../../../tests/support/http_faults.rs"]
mod http_faults;

const RUN_ID: &str = "f8a0c4c5-d628-7b93-a7cf-4b4629a28853";
const WORKER_ID: &str = "fossil-host-01";
const CLAIM_ID: &str = "d744c5a2-1d8f-4a2e-bc4d-6813d6fc0133";
const EVENT_ID: &str = "15870068-6723-4b70-9e9f-53b8271e032d";
const ARTIFACT_ID: &str = "019a6000-0000-7000-8000-000000000003";
const TOKEN: &str = "secret-worker-token";

fn run_id() -> RunId {
    RunId::parse(RUN_ID).unwrap()
}

fn worker_id() -> WorkerId {
    WorkerId::parse(WORKER_ID).unwrap()
}

fn claim_id() -> ClaimCallbackId {
    ClaimCallbackId::parse(CLAIM_ID).unwrap()
}

fn event_id() -> EventId {
    EventId::parse(EVENT_ID).unwrap()
}

fn client_config(server: &MockServer, timeout: Duration) -> SoyuzClientConfig {
    SoyuzClientConfig::new(
        url::Url::parse(&server.uri()).unwrap(),
        SecretString::from(TOKEN.to_owned()),
        timeout,
    )
    .unwrap()
}

#[tokio::test]
async fn canonical_reconciliation_reads_with_the_current_claim_fence() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/worker/runs/{RUN_ID}")))
        .and(header("x-soyuz-worker-id", WORKER_ID))
        .and(header("x-soyuz-claim-callback-id", CLAIM_ID))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "runId": RUN_ID, "displayId": "soyuz-213", "status": "claimed",
                "workerId": WORKER_ID, "claimCallbackId": CLAIM_ID,
                "updatedAt": "2026-10-02T12:00:01.000Z", "operationalHealth": "unknown"
            },
            "requestId": "request-1"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = SoyuzClient::new(client_config(&server, Duration::from_secs(1))).unwrap();
    client
        .reconcile_claim(run_id(), worker_id(), claim_id())
        .await
        .unwrap();
}

#[tokio::test]
// Soyuz requirements: AUTH-REST-01 and WORKER-READ-01.
async fn worker_read_deserializes_canonical_and_display_ids_and_cancellation() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/worker/runs/{RUN_ID}")))
        .and(header("authorization", format!("Bearer {TOKEN}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "runId": RUN_ID,
                "displayId": "soyuz-213",
                "status": "cancel_requested",
                "cancelRequestedAt": "2026-10-02T12:00:00.000Z",
                "claimExpiresAt": null,
                "workerId": WORKER_ID,
                "claimCallbackId": CLAIM_ID,
                "stage": "test",
                "updatedAt": "2026-10-02T12:00:01.000Z",
                "lastHeartbeatAt": null,
                "operationalHealth": "unknown"
            },
            "requestId": "request-1"
        })))
        .mount(&server)
        .await;

    let client = SoyuzClient::new(client_config(&server, Duration::from_secs(1))).unwrap();
    let run: SoyuzRunRead = client.get_run(run_id()).await.unwrap();
    assert_eq!(run.run_id.to_string(), RUN_ID);
    assert_eq!(run.display_id.as_str(), "soyuz-213");
    assert!(run.cancellation_requested());
}

#[tokio::test]
// Soyuz requirement: WORKER-CLAIM-01.
async fn claim_request_uses_stable_worker_and_claim_fencing_identifiers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/worker/runs/{RUN_ID}/claim")))
        .and(header("authorization", format!("Bearer {TOKEN}")))
        .and(body_json(json!({
            "contractVersion": "1",
            "callbackId": CLAIM_ID,
            "workerId": WORKER_ID,
            "leaseSeconds": 120
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"accepted": true},
            "requestId": "request-2"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = SoyuzClient::new(client_config(&server, Duration::from_secs(1))).unwrap();
    client
        .claim(WorkerClaimRequest {
            run_id: run_id(),
            callback_id: claim_id(),
            worker_id: worker_id(),
            lease_seconds: Some(120),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn publication_manifest_upload_preserves_bytes_and_claim_fencing() {
    let server = MockServer::start().await;
    let manifest = b"{\"a\":1}";
    let digest = format!("sha256:{}", "a".repeat(64));
    Mock::given(method("PUT"))
        .and(path(format!(
            "/v1/worker/runs/{RUN_ID}/publication-manifests/{ARTIFACT_ID}"
        )))
        .and(header("authorization", format!("Bearer {TOKEN}")))
        .and(header("x-soyuz-worker-id", WORKER_ID))
        .and(header("x-soyuz-claim-callback-id", CLAIM_ID))
        .and(header("content-type", "application/json; charset=utf-8"))
        .and(body_string("{\"a\":1}"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "data": {
                "artifactId": ARTIFACT_ID,
                "runId": RUN_ID,
                "artifactDigest": digest,
                "size": manifest.len(),
                "expiresAt": "2027-01-01T00:00:00.000Z"
            },
            "requestId": "request-manifest"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = SoyuzClient::new(client_config(&server, Duration::from_secs(1))).unwrap();
    let receipt = client
        .upload_publication_manifest(
            run_id(),
            &worker_id(),
            claim_id(),
            uuid::Uuid::parse_str(ARTIFACT_ID).unwrap(),
            manifest.to_vec(),
        )
        .await
        .unwrap();
    assert_eq!(receipt.artifact_id.to_string(), ARTIFACT_ID);
    assert_eq!(receipt.size, manifest.len());
}

#[tokio::test]
async fn publication_intent_is_registered_only_through_claim_fenced_soyuz_route() {
    let server = MockServer::start().await;
    let digest = format!("sha256:{}", "b".repeat(64));
    Mock::given(method("POST"))
        .and(path(format!(
            "/v1/worker/runs/{RUN_ID}/publication-intents"
        )))
        .and(header("authorization", format!("Bearer {TOKEN}")))
        .and(header("x-soyuz-worker-id", WORKER_ID))
        .and(header("x-soyuz-claim-callback-id", CLAIM_ID))
        .and(body_json(json!({
            "contractVersion": "1",
            "artifactId": ARTIFACT_ID,
            "artifactDigest": digest,
            "mode": "pr",
            "title": "Improve the example service",
            "body": "Add a safe text change."
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "data": {
                "publicationId": "019a6000-0000-7000-8000-000000000001",
                "runId": RUN_ID,
                "state": "authorized",
                "mode": "pr",
                "artifactDigest": digest
            },
            "requestId": "request-intent"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = SoyuzClient::new(client_config(&server, Duration::from_secs(1))).unwrap();
    let receipt = client
        .register_publication_intent(
            run_id(),
            &worker_id(),
            claim_id(),
            PublicationIntentRequest {
                artifact_id: uuid::Uuid::parse_str(ARTIFACT_ID).unwrap(),
                artifact_digest: digest,
                mode: PublicationMode::Pr,
                title: Some("Improve the example service".to_owned()),
                body: Some("Add a safe text change.".to_owned()),
            },
        )
        .await
        .unwrap();
    assert_eq!(receipt.run_id, run_id());
    assert_eq!(receipt.mode, PublicationMode::Pr);
}

#[tokio::test]
// Soyuz requirement: WORKER-CLAIM-FENCE-02.
async fn stale_claim_errors_are_classified_without_exposing_remote_messages() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/worker/runs/{RUN_ID}/claim")))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error": {
                "code": "STALE_CLAIM",
                "message": "private server details",
                "requestId": "request-3"
            }
        })))
        .mount(&server)
        .await;

    let client = SoyuzClient::new(client_config(&server, Duration::from_secs(1))).unwrap();
    let error = client
        .claim(WorkerClaimRequest {
            run_id: run_id(),
            callback_id: claim_id(),
            worker_id: worker_id(),
            lease_seconds: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(error, SoyuzClientError::StaleClaim));
    assert!(!error.to_string().contains("private server details"));
}

#[tokio::test]
// Soyuz requirement: WORKER-START-02.
async fn timeout_is_a_non_authorizing_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/worker/runs/{RUN_ID}/started")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(300))
                .set_body_json(json!({"data": {}, "requestId": "request-4"})),
        )
        .mount(&server)
        .await;

    let client = SoyuzClient::new(client_config(&server, Duration::from_millis(100))).unwrap();
    let error = client
        .started(fossil_soyuz::StartedRequest {
            run_id: run_id(),
            callback_id: event_id(),
            worker_id: worker_id(),
            claim_callback_id: Some(claim_id()),
            started_at: None,
            stage: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(error, SoyuzClientError::Timeout));
}

#[tokio::test]
async fn soyuz_http_faults_are_classified_without_retries_or_remote_body_leaks() {
    use http_faults::{HttpFaultScenario, mount_http_fault};

    let scenarios = [
        (
            HttpFaultScenario::Status(429),
            SoyuzClientError::RateLimited,
            true,
        ),
        (
            HttpFaultScenario::Status(503),
            SoyuzClientError::Unavailable,
            true,
        ),
        (
            HttpFaultScenario::MalformedJson,
            SoyuzClientError::Protocol,
            false,
        ),
        (
            HttpFaultScenario::Oversized {
                bytes: 96 * 1024 + 1,
            },
            SoyuzClientError::Protocol,
            false,
        ),
        (
            HttpFaultScenario::Delayed {
                duration: Duration::from_millis(250),
            },
            SoyuzClientError::Timeout,
            true,
        ),
    ];

    for (scenario, expected, retryable) in scenarios {
        let server = MockServer::start().await;
        mount_http_fault(
            &server,
            "GET",
            &format!("/v1/worker/runs/{RUN_ID}"),
            scenario,
        )
        .await;
        let timeout = if expected == SoyuzClientError::Timeout {
            Duration::from_millis(100)
        } else {
            Duration::from_secs(1)
        };
        let client = SoyuzClient::new(client_config(&server, timeout)).unwrap();

        let error = client.get_run(run_id()).await.unwrap_err();
        assert_eq!(error, expected);
        assert_eq!(error.is_retryable(), retryable);
        assert!(!error.to_string().contains("PRIVATE_UPSTREAM_DIAGNOSTIC"));
    }
}

#[tokio::test]
// Soyuz requirement: WORKER-START-01.
async fn successful_started_callback_returns_a_non_forgeable_authorization_proof() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/worker/runs/{RUN_ID}/started")))
        .and(body_json(json!({
            "contractVersion": "1",
            "callbackId": EVENT_ID,
            "workerId": WORKER_ID,
            "claimCallbackId": CLAIM_ID
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {},
            "requestId": "request-started"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = SoyuzClient::new(client_config(&server, Duration::from_secs(1))).unwrap();
    let proof = client
        .started(StartedRequest {
            run_id: run_id(),
            callback_id: event_id(),
            worker_id: worker_id(),
            claim_callback_id: Some(claim_id()),
            started_at: None,
            stage: None,
        })
        .await
        .unwrap();
    assert_eq!(proof.run_id(), run_id());
    assert_eq!(proof.claim_callback_id(), claim_id());
    assert_eq!(
        proof.source(),
        StartAuthorizationSource::StartedCallbackAccepted
    );
}

#[tokio::test]
// Soyuz requirements: WORKER-CLAIM-RECOVERY-01 and WORKER-START-02.
async fn uncertain_start_reconciliation_requires_matching_canonical_worker_and_claim() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/worker/runs/{RUN_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "runId": RUN_ID,
                "displayId": "soyuz-213",
                "status": "running",
                "cancelRequestedAt": null,
                "claimExpiresAt": "2026-10-02T12:02:00.000Z",
                "workerId": WORKER_ID,
                "claimCallbackId": CLAIM_ID,
                "stage": "running",
                "updatedAt": "2026-10-02T12:00:00.000Z",
                "lastHeartbeatAt": "2026-10-02T12:00:00.000Z",
                "operationalHealth": "healthy"
            },
            "requestId": "request-read"
        })))
        .expect(2)
        .mount(&server)
        .await;

    let client = SoyuzClient::new(client_config(&server, Duration::from_secs(1))).unwrap();
    let proof = client
        .reconcile_started(run_id(), event_id(), worker_id(), claim_id())
        .await
        .unwrap();
    assert_eq!(
        proof.source(),
        StartAuthorizationSource::CanonicalStateReconciled
    );

    let stale_claim = ClaimCallbackId::parse("b267af18-7536-48f9-9047-1e420f9b50d8").unwrap();
    assert!(matches!(
        client
            .reconcile_started(run_id(), event_id(), worker_id(), stale_claim)
            .await,
        Err(SoyuzClientError::Conflict)
    ));
}

#[tokio::test]
// Soyuz requirements: WORKER-START-01 and CANCEL-RUNNING-01.
async fn cancel_requested_canonical_state_never_reconciles_as_start_authorization() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/worker/runs/{RUN_ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "runId": RUN_ID,
                "displayId": "soyuz-213",
                "status": "cancel_requested",
                "cancelRequestedAt": "2026-10-02T12:00:01.000Z",
                "claimExpiresAt": "2026-10-02T12:02:00.000Z",
                "workerId": WORKER_ID,
                "claimCallbackId": CLAIM_ID,
                "stage": "running",
                "updatedAt": "2026-10-02T12:00:01.000Z",
                "lastHeartbeatAt": "2026-10-02T12:00:00.000Z",
                "operationalHealth": "healthy"
            },
            "requestId": "request-cancelled"
        })))
        .mount(&server)
        .await;

    let client = SoyuzClient::new(client_config(&server, Duration::from_secs(1))).unwrap();
    assert!(matches!(
        client
            .reconcile_started(run_id(), event_id(), worker_id(), claim_id())
            .await,
        Err(SoyuzClientError::Conflict)
    ));
}

#[tokio::test]
// Soyuz requirements: WORKER-EVENT-01 and CALLBACK-IDEMPOTENCY-01.
async fn callback_retry_reuses_event_id_and_event_payload() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/worker/runs/{RUN_ID}/events")))
        .and(body_json(json!({
            "contractVersion": "1",
            "eventId": EVENT_ID,
            "workerId": WORKER_ID,
            "claimCallbackId": CLAIM_ID,
            "type": "progress.updated",
            "stage": "validation",
            "timestamp": "2026-10-02T12:00:00.000Z"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {},
            "requestId": "request-5"
        })))
        .expect(2)
        .mount(&server)
        .await;

    let client = SoyuzClient::new(client_config(&server, Duration::from_secs(1))).unwrap();
    let event = OperationalEvent {
        run_id: run_id(),
        event_id: event_id(),
        worker_id: worker_id(),
        claim_callback_id: Some(claim_id()),
        event_type: fossil_soyuz::OperationalEventType::ProgressUpdate,
        stage: Some("validation".to_owned()),
        step: None,
        timestamp: Some("2026-10-02T12:00:00.000Z".to_owned()),
        payload: None,
    };
    client.event(event.clone()).await.unwrap();
    client.event(event).await.unwrap();
}

#[tokio::test]
// Soyuz requirements: WORKER-COMPLETE-01 and CALLBACK-IDEMPOTENCY-01.
async fn completed_callback_sends_bounded_outcome_summary_with_stable_fence() {
    let server = MockServer::start().await;
    let outcome_summary = json!({
        "schemaVersion": 1,
        "evaluation": {
            "assessment": "good",
            "reviewerConfidence": "high",
            "taskCompletionScore": 4,
            "improvementCategories": []
        }
    });
    Mock::given(method("POST"))
        .and(path(format!("/v1/worker/runs/{RUN_ID}/completed")))
        .and(body_json(json!({
            "contractVersion": "1",
            "callbackId": EVENT_ID,
            "workerId": WORKER_ID,
            "claimCallbackId": CLAIM_ID,
            "completedAt": "2026-10-02T12:00:00.000Z",
            "exitCode": 0,
            "summary": "Changes validated",
            "publishedUrl": "https://example.test/pull/7",
            "changedFileCount": 3,
            "outcomeSummary": outcome_summary
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {"status": "completed"},
            "requestId": "completed-request"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let client = SoyuzClient::new(client_config(&server, Duration::from_secs(1))).unwrap();
    client
        .completed(CompletedCallback {
            run_id: run_id(),
            callback_id: event_id(),
            worker_id: worker_id(),
            claim_callback_id: Some(claim_id()),
            completed_at: Some("2026-10-02T12:00:00.000Z".to_owned()),
            exit_code: Some(0),
            summary: Some("Changes validated".to_owned()),
            published_url: Some(url::Url::parse("https://example.test/pull/7").unwrap()),
            changed_file_count: Some(3),
            outcome_summary: Some(outcome_summary),
        })
        .await
        .unwrap();
}

#[test]
fn outcome_summary_schema_rejects_unknown_fields_and_malformed_values() {
    assert!(fossil_soyuz::valid_outcome_summary(&json!({
        "schemaVersion": 1,
        "evaluation": {
            "assessment": "good",
            "reviewerConfidence": "high",
            "improvementCategories": []
        }
    })));
    assert!(!fossil_soyuz::valid_outcome_summary(&json!({
        "schemaVersion": 1,
        "evaluation": {
            "assessment": "good",
            "reviewerConfidence": "high",
            "improvementCategories": [],
            "ignoredControl": true
        }
    })));
    assert!(!fossil_soyuz::valid_outcome_summary(&json!({
        "schemaVersion": 1,
        "evaluation": {
            "assessment": "unrecognized",
            "reviewerConfidence": "high",
            "improvementCategories": []
        }
    })));
}

#[test]
fn managed_assignment_preserves_canonical_queue_identity_and_exact_scope() {
    let mut response = managed_assignment_response(&"a".repeat(64), "main");
    let request: fossil_core::queue::SoyuzRunRequest =
        serde_json::from_value(response["request"].clone()).unwrap();
    response["requestHash"] = json!(FleetAssignment::canonical_request_hash(&request).unwrap());
    let assignment: FleetAssignment = serde_json::from_value(response).unwrap();

    let managed_assignment = assignment.into_queue_envelope().unwrap();
    assert_eq!(
        managed_assignment.claim_expires_at,
        OffsetDateTime::parse("2026-10-02T12:02:00.000Z", &Rfc3339).unwrap()
    );
    let envelope = managed_assignment.envelope;
    assert_eq!(envelope.run_id.to_string(), RUN_ID);
    assert_eq!(envelope.request_id, "22222222-2222-4222-8222-222222222222");
    assert_eq!(envelope.request.git_ref, "main");
}

fn managed_assignment_response(request_hash: &str, scope_ref: &str) -> serde_json::Value {
    json!({
        "runId": RUN_ID,
        "contractVersion": "1",
        "createdAt": "2026-10-02T12:00:00.000Z",
        "correlationId": "11111111-1111-4111-8111-111111111111",
        "requestId": "22222222-2222-4222-8222-222222222222",
        "requestHash": request_hash,
        "claimCallbackId": CLAIM_ID,
        "claimExpiresAt": "2026-10-02T12:02:00.000Z",
        "request": {
            "repoUrl": "https://github.com/example/project",
            "ref": "main",
            "taskPrompt": "Run this bounded test task safely.",
            "taskMode": "patch",
            "publishMode": "none"
        },
        "scope": {
            "repoUrl": "https://github.com/example/project",
            "ref": scope_ref,
            "taskMode": "patch",
            "publishMode": "none"
        }
    })
}

#[test]
fn managed_assignment_rejects_scope_drift() {
    let mut response = managed_assignment_response(&"a".repeat(64), "other");
    let request: fossil_core::queue::SoyuzRunRequest =
        serde_json::from_value(response["request"].clone()).unwrap();
    response["requestHash"] = json!(FleetAssignment::canonical_request_hash(&request).unwrap());
    let assignment: FleetAssignment = serde_json::from_value(response).unwrap();
    assert!(assignment.into_queue_envelope().is_err());
}

#[test]
fn managed_assignment_rejects_non_hex_request_hash() {
    let response = managed_assignment_response(&"z".repeat(64), "main");
    let assignment: FleetAssignment = serde_json::from_value(response).unwrap();
    assert!(assignment.into_queue_envelope().is_err());
}
