//! Test-only signed admission controls for the combined managed-fleet fixture.
use fossil_core::ids::WorkerId;
use fossil_soyuz::fleet::Identity;
use reqwest::{Client, Method, StatusCode};
use serde_json::json;
use std::{
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn identity(path: &Path, generation: u32) -> Result<Identity> {
    Ok(Identity::open_existing(
        path,
        WorkerId::parse("lab_arm_1")?,
        generation,
    )?)
}

async fn signed_status(
    client: &Client,
    origin: &Url,
    path: &Path,
    generation: u32,
    available: u8,
    tamper_after_signing: bool,
) -> Result<StatusCode> {
    let identity = identity(path, generation)?;
    let request_id = Uuid::new_v4();
    let mut request = client
        .request(Method::POST, origin.join("v1/worker/assignments/claim")?)
        .header("idempotency-key", request_id.to_string())
        .json(&json!({"requestId": request_id, "available": available}))
        .build()?;
    identity.sign_local_conformance(&mut request)?;
    if tamper_after_signing {
        let tampered_request_id = Uuid::new_v4();
        *request.body_mut() = Some(reqwest::Body::from(
            json!({"requestId": tampered_request_id, "available": 1}).to_string(),
        ));
    }
    Ok(client.execute(request).await?.status())
}

#[tokio::main]
async fn main() -> Result<()> {
    let mode = env::args()
        .nth(1)
        .ok_or("expected pending, invalid, or busy mode")?;
    let origin = Url::parse(&env::var("RF_FIXTURE_ORIGIN")?)?;
    if origin.scheme() != "https"
        || !matches!(origin.host_str(), Some("localhost" | "127.0.0.1"))
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
        || !origin.username().is_empty()
        || origin.password().is_some()
    {
        return Err("fixture must use a localhost HTTPS origin".into());
    }
    let identity_path = PathBuf::from(env::var("RF_FIXTURE_IDENTITY")?);
    let ca = fs::read(env::var("RF_FIXTURE_CA")?)?;
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .add_root_certificate(reqwest::Certificate::from_pem(&ca)?)
        .timeout(Duration::from_secs(10))
        .build()?;

    match mode.as_str() {
        "pending" => {
            let pending = signed_status(&client, &origin, &identity_path, 1, 1, false).await?;
            let stale = signed_status(&client, &origin, &identity_path, 2, 1, false).await?;
            if pending != StatusCode::UNAUTHORIZED || stale != StatusCode::UNAUTHORIZED {
                return Err(format!(
                    "signed admission controls returned unexpected statuses: pending={pending}, stale={stale}"
                )
                .into());
            }
            println!(
                "{{\"signed_pending_admission_denied\":1,\"signed_stale_generation_denied\":1}}"
            );
        }
        "invalid" => {
            let invalid = signed_status(&client, &origin, &identity_path, 1, 0, false).await?;
            let tampered = signed_status(&client, &origin, &identity_path, 1, 1, true).await?;
            if invalid != StatusCode::UNPROCESSABLE_ENTITY || tampered != StatusCode::UNAUTHORIZED {
                return Err(format!(
                    "signed invalid controls returned unexpected statuses: invalid={invalid}, tampered={tampered}"
                )
                .into());
            }
            println!("{{\"signed_invalid_claim_denied\":1,\"signed_tampered_claim_denied\":1}}");
        }
        "busy" => {
            let occupied = signed_status(&client, &origin, &identity_path, 1, 1, false).await?;
            if occupied != StatusCode::NO_CONTENT {
                return Err(format!(
                    "signed claim while the single slot was occupied returned {occupied}"
                )
                .into());
            }
            println!("{{\"signed_busy_slot_denied\":1}}");
        }
        _ => return Err("expected pending, invalid, or busy mode".into()),
    }
    Ok(())
}
