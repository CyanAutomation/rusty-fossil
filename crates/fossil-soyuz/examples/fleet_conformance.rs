//! Loopback-only, synthetic cross-repository contract test. No executor is launched.
use fossil_core::ids::{EventId, RunId, WorkerId};
use fossil_soyuz::{
    CompletedCallback, ManagedFleetAssignmentApi, SoyuzApi, SoyuzClient, StartedRequest,
    fleet::Identity,
};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use std::{env, error::Error, fs, path::PathBuf, time::Duration};
use url::Url;
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Fixture {
    origin: Url,
    ca: Vec<u8>,
    identities: PathBuf,
    control: String,
    http: Client,
}

impl Fixture {
    fn from_env() -> Result<Self> {
        let origin = Url::parse(&env::var("RF_FIXTURE_ORIGIN")?)?;
        if origin.scheme() != "https"
            || origin.host_str() != Some("127.0.0.1")
            || origin.path() != "/"
            || origin.query().is_some()
            || origin.fragment().is_some()
            || !origin.username().is_empty()
            || origin.password().is_some()
        {
            return Err("fixture must use HTTPS loopback".into());
        }
        let ca = fs::read(env::var("RF_FIXTURE_CA")?)?;
        let http = Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .add_root_certificate(reqwest::Certificate::from_pem(&ca)?)
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            origin,
            ca,
            http,
            identities: env::var("RF_FIXTURE_IDENTITIES")?.into(),
            control: env::var("RF_FIXTURE_CONTROL")?,
        })
    }

    fn identity(&self, node: &str, generation: u32) -> Result<Identity> {
        Ok(Identity::open(
            &self.identities.join(format!("{node}-{generation}.pk8")),
            WorkerId::parse(node)?,
            generation,
        )?)
    }

    async fn control(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let mut request = self
            .http
            .request(method, self.origin.join(path)?)
            .header("x-rf-fixture-control", &self.control);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await?;
        let status = response.status();
        let bytes = response.bytes().await?;
        if !status.is_success() {
            return Err(format!(
                "local fixture {path} returned {status}: {}",
                String::from_utf8_lossy(&bytes)
            )
            .into());
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn action(&self, node: &str, mut action: Value) -> Result<Value> {
        if action.get("expectedFingerprint").is_none() {
            let identity = Identity::open_existing(
                &self.identities.join(format!("{node}-1.pk8")),
                WorkerId::parse(node)?,
                1,
            )?;
            action["expectedFingerprint"] = json!(identity.fingerprint());
        }
        self.control(
            Method::POST,
            &format!("/__rf/operator/{node}"),
            Some(action),
        )
        .await
    }

    async fn metrics(&self) -> Result<Value> {
        self.control(Method::GET, "/__rf/metrics", None).await
    }

    async fn enroll(&self, node: &str) -> Result<SoyuzClient> {
        let identity = self.identity(node, 1)?;
        let fingerprint = identity.fingerprint();
        let client =
            SoyuzClient::signed_for_local_conformance(self.origin.clone(), identity, &self.ca)?;
        assert_eq!(client.enroll().await?, "pending");
        self.action(
            node,
            json!({"action":"approve","expectedFingerprint":fingerprint,
            "capacity":1,"capabilities":["task:patch"]}),
        )
        .await?;
        self.action(
            node,
            json!({"action":"enable","expectedFingerprint":fingerprint}),
        )
        .await?;
        assert_eq!(client.heartbeat(0).await?, "enabled");
        Ok(client)
    }

    async fn submit(&self, reference: &str) -> Result<RunId> {
        let result = self
            .control(
                Method::POST,
                "/__rf/submit",
                Some(json!({
                    "repoUrl":"https://github.com/example/project", "ref":reference,
                    "taskPrompt":"Update synthetic fixture documentation only.",
                    "taskMode":"patch", "publishMode":"none"
                })),
            )
            .await?;
        let id = RunId::parse(result["data"]["id"].as_str().ok_or("missing run ID")?)?;
        for _ in 0..100 {
            let receipt = self
                .control(Method::GET, &format!("/__rf/receipt/{id}"), None)
                .await?;
            if receipt["received"] == true {
                return Ok(id);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Err("local Queue did not deliver the run receipt".into())
    }

    async fn assert_replay_and_tamper(&self, node: &str) -> Result<()> {
        let identity = self.identity(node, 1)?;
        let url = self.origin.join("/v1/worker/fleet/heartbeat")?;
        let mut request = self.http.post(url).json(&json!({"active":0})).build()?;
        identity.sign_local_conformance(&mut request)?;
        let replay = request.try_clone().ok_or("request cannot be cloned")?;
        assert_eq!(self.http.execute(request).await?.status(), StatusCode::OK);
        assert_eq!(
            self.http.execute(replay).await?.status(),
            StatusCode::UNAUTHORIZED
        );
        let mut tampered = self
            .http
            .post(self.origin.join("/v1/worker/fleet/heartbeat")?)
            .json(&json!({"active":0}))
            .build()?;
        identity.sign_local_conformance(&mut tampered)?;
        *tampered.body_mut() = Some(reqwest::Body::from(r#"{"active":1}"#));
        assert_eq!(
            self.http.execute(tampered).await?.status(),
            StatusCode::UNAUTHORIZED
        );
        Ok(())
    }
}

async fn finish(
    client: &SoyuzClient,
    node: &str,
    run: RunId,
    claim: fossil_core::ids::ClaimCallbackId,
) -> Result<()> {
    let worker = WorkerId::parse(node)?;
    client.reconcile_claim(run, worker.clone(), claim).await?;
    let start = EventId::new();
    client
        .started(StartedRequest {
            run_id: run,
            callback_id: start,
            worker_id: worker.clone(),
            claim_callback_id: Some(claim),
            started_at: None,
            stage: None,
        })
        .await?;
    let authorization = client
        .reconcile_started(run, start, worker.clone(), claim)
        .await?;
    client.verify_execution_gate(&authorization).await?;
    let completed = CompletedCallback {
        run_id: run,
        callback_id: EventId::new(),
        worker_id: worker,
        claim_callback_id: Some(claim),
        completed_at: None,
        exit_code: Some(0),
        summary: Some("Synthetic conformance completion".into()),
        published_url: None,
        changed_file_count: Some(0),
        outcome_summary: None,
    };
    client.completed(completed.clone()).await?;
    client.completed(completed).await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let fixture = Fixture::from_env()?;
    let a = fixture.enroll("rf-node-a").await?;
    let b = fixture.enroll("rf-node-b").await?;
    fixture.assert_replay_and_tamper("rf-node-a").await?;
    let first = fixture.submit("qualification/a").await?;
    let second = fixture.submit("qualification/b").await?;
    let _third = fixture.submit("qualification/c").await?;
    let (ra, rb) = (Uuid::new_v4(), Uuid::new_v4());
    let (aa, bb) = tokio::join!(a.claim_assignment(ra), b.claim_assignment(rb));
    let aa = aa?
        .assignment
        .ok_or("node A did not receive an assignment")?;
    let bb = bb?
        .assignment
        .ok_or("node B did not receive an assignment")?;
    assert_ne!(aa.run_id, bb.run_id);
    assert!([first, second].contains(&aa.run_id) && [first, second].contains(&bb.run_id));
    assert_eq!(a.claim_assignment(ra).await?.assignment, Some(aa.clone()));
    assert!(
        a.claim_assignment(Uuid::new_v4())
            .await?
            .assignment
            .is_none()
    );
    assert!(
        b.claim_assignment(Uuid::new_v4())
            .await?
            .assignment
            .is_none()
    );
    let aa = aa.into_queue_envelope()?;
    let bb = bb.into_queue_envelope()?;
    fixture
        .action("rf-node-a", json!({"action":"drain"}))
        .await?;
    finish(&a, "rf-node-a", aa.envelope.run_id, aa.claim_callback_id).await?;
    finish(&b, "rf-node-b", bb.envelope.run_id, bb.claim_callback_id).await?;
    for run in [aa.envelope.run_id, bb.envelope.run_id] {
        let receipt = fixture
            .control(Method::GET, &format!("/__rf/receipt/{run}"), None)
            .await?;
        let events = receipt["events"].as_array().ok_or("missing event counts")?;
        for kind in ["run.claimed", "run.started", "run.completed"] {
            let count = events
                .iter()
                .find(|e| e["type"] == kind)
                .and_then(|e| e["count"].as_u64());
            assert_eq!(count, Some(1), "{kind} must occur exactly once");
        }
    }
    fixture
        .action("rf-node-a", json!({"action":"pause"}))
        .await?;
    let next_identity = fixture.identity("rf-node-a", 2)?;
    let fingerprint = next_identity.fingerprint();
    let next = SoyuzClient::signed_for_local_conformance(
        fixture.origin.clone(),
        next_identity,
        &fixture.ca,
    )?;
    let receipt = next.request_rotation().await?;
    assert_eq!(receipt.generation, 2);
    assert_eq!(receipt.fingerprint, fingerprint);
    fixture
        .control(Method::POST, "/__rf/expire-rotation/rf-node-a", None)
        .await?;
    let expired = fixture
        .http
        .post(fixture.origin.join("/__rf/operator/rf-node-a")?)
        .header("x-rf-fixture-control", &fixture.control)
        .json(&json!({"action":"rotate","expectedFingerprint":fingerprint}))
        .send()
        .await?;
    assert_eq!(expired.status(), StatusCode::CONFLICT);
    next.request_rotation().await?;
    fixture
        .action(
            "rf-node-a",
            json!({"action":"rotate","expectedFingerprint":fingerprint}),
        )
        .await?;
    assert!(a.heartbeat(0).await.is_err());
    assert_eq!(next.heartbeat(0).await?, "paused");
    fixture
        .action(
            "rf-node-a",
            json!({"action":"enable","expectedFingerprint":fingerprint}),
        )
        .await?;
    assert_eq!(next.heartbeat(0).await?, "enabled");
    fixture
        .action("rf-node-b", json!({"action":"revoke"}))
        .await?;
    assert!(b.heartbeat(0).await.is_err());

    let expired_request = Uuid::new_v4();
    let expired = next
        .claim_assignment(expired_request)
        .await?
        .assignment
        .ok_or("missing expiry test assignment")?;
    fixture
        .control(
            Method::POST,
            &format!("/__rf/expire-claim/{}", expired.run_id),
            None,
        )
        .await?;
    assert!(next.claim_assignment(expired_request).await.is_err());
    assert!(
        next.started(StartedRequest {
            run_id: expired.run_id,
            callback_id: EventId::new(),
            worker_id: WorkerId::parse("rf-node-a")?,
            claim_callback_id: Some(expired.claim_callback_id),
            started_at: None,
            stage: None,
        })
        .await
        .is_err()
    );
    fixture
        .control(Method::POST, "/__rf/reconcile", None)
        .await?;
    let mut replacement = None;
    for _ in 0..100 {
        if let Some(assignment) = next.claim_assignment(Uuid::new_v4()).await?.assignment {
            replacement = Some(assignment);
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let replacement = replacement.ok_or("expired claim was not readmitted")?;
    assert_eq!(replacement.run_id, expired.run_id);
    assert_ne!(replacement.claim_callback_id, expired.claim_callback_id);
    finish(
        &next,
        "rf-node-a",
        replacement.run_id,
        replacement.claim_callback_id,
    )
    .await?;
    let receipt = fixture
        .control(
            Method::GET,
            &format!("/__rf/receipt/{}", replacement.run_id),
            None,
        )
        .await?;
    for kind in ["run.started", "run.completed"] {
        let count = receipt["events"]
            .as_array()
            .ok_or("missing event counts")?
            .iter()
            .find(|e| e["type"] == kind)
            .and_then(|e| e["count"].as_u64());
        assert_eq!(count, Some(1), "expired claim must not duplicate {kind}");
    }

    // Roll back the identity through a new generation. Retired keys remain rejected.
    fixture
        .action(
            "rf-node-a",
            json!({"action":"pause","expectedFingerprint":fingerprint}),
        )
        .await?;
    let rollback_identity = fixture.identity("rf-node-a", 3)?;
    let rollback_fingerprint = rollback_identity.fingerprint();
    let rollback = SoyuzClient::signed_for_local_conformance(
        fixture.origin.clone(),
        rollback_identity,
        &fixture.ca,
    )?;
    rollback.request_rotation().await?;
    fixture
        .action(
            "rf-node-a",
            json!({"action":"rotate","expectedFingerprint":rollback_fingerprint}),
        )
        .await?;
    assert!(next.heartbeat(0).await.is_err());
    assert_eq!(rollback.heartbeat(0).await?, "paused");
    println!(
        "Instrumented local Worker fixture metrics: {}",
        fixture.metrics().await?
    );
    println!(
        "Local signed HTTPS conformance passed: two slots, replay and tamper rejection, fenced lifecycle, expiry, rotation, drain and revoke."
    );
    Ok(())
}
