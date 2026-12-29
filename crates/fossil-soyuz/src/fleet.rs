use super::{
    Auth, FleetAssignment, ManagedFleetAssignmentApi, ManagedFleetClaimResponse,
    SoyuzClientError as Error,
};
use async_trait::async_trait;
use ring::{
    digest::{SHA256, digest},
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use std::time::Duration;
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use uuid::Uuid;
fn hex(data: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    for b in data {
        write!(s, "{b:02x}").unwrap();
    }
    s
}
fn signature(key: &Ed25519KeyPair, req: &reqwest::Request) -> Result<String, Error> {
    let mut lines = vec!["soyuz-fleet-v1", req.method().as_str(), req.url().as_str()];
    for field in [
        "x-soyuz-worker-id",
        "x-fleet-generation",
        "x-fleet-time",
        "x-fleet-nonce",
        "x-soyuz-claim-callback-id",
        "content-type",
        "x-artifact-name",
        "x-artifact-kind",
        "idempotency-key",
    ] {
        lines.push(
            req.headers()
                .get(field)
                .map(|h| h.to_str())
                .transpose()
                .map_err(|_| Error::InvalidRequest)?
                .unwrap_or(""),
        );
    }
    let body = match req.body() {
        Some(b) => b.as_bytes().ok_or(Error::InvalidRequest)?,
        None => &[],
    };
    let hash = hex(digest(&SHA256, body).as_ref());
    lines.push(&hash);
    Ok(hex(key.sign(lines.join("\n").as_bytes()).as_ref()))
}

fn temporary_prefix(path: &Path) -> io::Result<String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(io::ErrorKind::InvalidInput)?;
    // Keep crash-recovery names private and specific to one identity file.
    Ok(format!(".{name}.fleet-"))
}

fn open_identity_file(path: &Path, owner_uid: u32) -> io::Result<fs::File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.mode() & 0o777 != 0o600 || metadata.uid() != owner_uid {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

fn open_single_link_identity(dir: &Path, path: &Path, owner_uid: u32) -> io::Result<fs::File> {
    let file = open_identity_file(path, owner_uid)?;
    let metadata = file.metadata()?;
    if metadata.nlink() == 1 {
        return Ok(file);
    }
    // A completed hard-link commit can have exactly one leftover temp link.
    // Any other hard-link count remains a fail-closed identity error.
    if metadata.nlink() != 2 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }

    let prefix = temporary_prefix(path)?;
    let mut temporary_link = None;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(&prefix) || !name.ends_with(".tmp") {
            continue;
        }

        let candidate = entry.path();
        let candidate_metadata = match fs::symlink_metadata(&candidate) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let matches_interrupted_link = candidate_metadata.is_file()
            && candidate_metadata.mode() & 0o777 == 0o600
            && candidate_metadata.uid() == owner_uid
            && candidate_metadata.dev() == metadata.dev()
            && candidate_metadata.ino() == metadata.ino()
            && candidate_metadata.nlink() == 2;
        if matches_interrupted_link && temporary_link.is_some() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if matches_interrupted_link {
            temporary_link = Some(candidate);
        }
    }

    let Some(temporary_link) = temporary_link else {
        // Another concurrent opener may have removed the temporary name after
        // our first metadata read but before the directory scan.
        let current = open_identity_file(path, owner_uid)?;
        let current_metadata = current.metadata()?;
        if current_metadata.dev() == metadata.dev()
            && current_metadata.ino() == metadata.ino()
            && current_metadata.nlink() == 1
        {
            return Ok(current);
        }
        return Err(io::ErrorKind::PermissionDenied.into());
    };

    if let Err(error) = fs::remove_file(temporary_link)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }

    let current = open_identity_file(path, owner_uid)?;
    let current_metadata = current.metadata()?;
    if current_metadata.dev() != metadata.dev()
        || current_metadata.ino() != metadata.ino()
        || current_metadata.nlink() != 1
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(current)
}

fn sync_identity_directory(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

fn identity_directory_metadata(dir: &Path) -> io::Result<fs::Metadata> {
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || meta.mode() & 0o777 != 0o700 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(meta)
}

fn load_or_create(path: &Path) -> io::Result<Ed25519KeyPair> {
    load_or_create_with_directory_sync(path, sync_identity_directory)
}

fn load_or_create_with_directory_sync(
    path: &Path,
    sync_directory: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<Ed25519KeyPair> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let meta = identity_directory_metadata(dir)?;
    if !path.try_exists()? {
        let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| io::ErrorKind::Other)?;
        let prefix = temporary_prefix(path)?;
        let tmp = dir.join(format!("{}{uuid}.tmp", prefix, uuid = uuid::Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let write_result = file.write_all(doc.as_ref()).and_then(|_| file.sync_all());
        drop(file);
        if let Err(error) = write_result {
            let _ = fs::remove_file(&tmp);
            return Err(error);
        }

        let linked = match fs::hard_link(&tmp, path) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
            Err(error) => {
                let _ = fs::remove_file(&tmp);
                return Err(error);
            }
        };
        let cleanup_result = fs::remove_file(&tmp);
        if let Err(error) = cleanup_result
            && error.kind() != io::ErrorKind::NotFound
            && !linked
        {
            return Err(error);
        }
    }
    load_from_directory_snapshot(path, &meta, sync_directory)
}

fn load_existing_with_directory_sync(
    path: &Path,
    sync_directory: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<Ed25519KeyPair> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let meta = identity_directory_metadata(dir)?;
    load_from_directory_snapshot(path, &meta, sync_directory)
}

fn verify_identity_directory_snapshot(dir: &Path, expected: &fs::Metadata) -> io::Result<()> {
    let current = identity_directory_metadata(dir)?;
    if current.dev() != expected.dev()
        || current.ino() != expected.ino()
        || current.uid() != expected.uid()
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn load_from_directory_snapshot(
    path: &Path,
    meta: &fs::Metadata,
    mut sync_directory: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<Ed25519KeyPair> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    // Retain the checked owner and directory identity across creation and
    // reopening. Path-based operations still require a trusted parent.
    verify_identity_directory_snapshot(dir, meta)?;
    let file = open_single_link_identity(dir, path, meta.uid())?;
    // Any opener may be the first to observe a single-link key while its
    // creator is still between unlink and directory fsync. Sync unconditionally
    // before exposing the loaded identity to enrollment.
    sync_directory(dir)?;
    verify_identity_directory_snapshot(dir, meta)?;
    let mut buf = Vec::new();
    file.take(256).read_to_end(&mut buf)?;
    Ed25519KeyPair::from_pkcs8(&buf).map_err(|_| io::ErrorKind::InvalidData.into())
}
use super::SoyuzClient;
use fossil_core::ids::WorkerId;
pub struct Identity {
    key: Ed25519KeyPair,
    node: WorkerId,
    generation: u32,
}
impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Identity([REDACTED])")
    }
}
impl Identity {
    pub fn open(path: &Path, node: WorkerId, generation: u32) -> Result<Self, Error> {
        if !(1..=999999999).contains(&generation) {
            return Err(Error::InvalidConfiguration);
        }
        Ok(Self {
            key: load_or_create(path).map_err(|_| Error::InvalidConfiguration)?,
            node,
            generation,
        })
    }
    pub fn public_key(&self) -> String {
        hex(self.key.public_key().as_ref())
    }
    /// Open an existing identity without creating a replacement on a missing file.
    pub fn open_existing(path: &Path, node: WorkerId, generation: u32) -> Result<Self, Error> {
        if !(1..=999999999).contains(&generation) {
            return Err(Error::InvalidConfiguration);
        }
        Ok(Self {
            key: load_existing_with_directory_sync(path, sync_identity_directory)
                .map_err(|_| Error::InvalidConfiguration)?,
            node,
            generation,
        })
    }
    pub fn fingerprint(&self) -> String {
        hex(digest(&SHA256, self.key.public_key().as_ref()).as_ref())
    }
    /// Sign a request for the loopback-only cross-repository conformance harness.
    #[cfg(feature = "conformance-test")]
    pub fn sign_local_conformance(&self, request: &mut reqwest::Request) -> Result<(), Error> {
        validate_local_conformance_url(request.url())?;
        self.sign(request)
    }
    pub(super) fn sign(&self, req: &mut reqwest::Request) -> Result<(), Error> {
        if req.url().scheme() != "https"
            || req.headers().contains_key("authorization")
            || req
                .headers()
                .get("x-soyuz-worker-id")
                .is_some_and(|v| v != self.node.as_str())
        {
            return Err(Error::InvalidRequest);
        }
        let now = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000000;
        for (name, value) in [
            ("x-soyuz-worker-id", self.node.as_str().to_owned()),
            ("x-fleet-generation", self.generation.to_string()),
            ("x-fleet-time", now.to_string()),
            ("x-fleet-nonce", uuid::Uuid::new_v4().simple().to_string()),
        ] {
            req.headers_mut()
                .insert(name, value.parse().map_err(|_| Error::InvalidRequest)?);
        }
        let sig = signature(&self.key, req)?;
        req.headers_mut().insert(
            "x-fleet-signature",
            sig.parse().map_err(|_| Error::InvalidRequest)?,
        );
        Ok(())
    }
}
impl SoyuzClient {
    /// Trust one explicitly supplied fixture CA for managed-fleet qualification.
    /// The resulting client is bound to this validated Soyuz origin, does not
    /// follow redirects, and is unavailable in normal builds.
    #[cfg(feature = "managed-fleet-qualification")]
    pub fn signed_with_fixture_ca(
        origin: url::Url,
        identity: Identity,
        ca_pem: &[u8],
        request_timeout: Duration,
    ) -> Result<Self, Error> {
        validate_fixture_origin(&origin)?;
        if !(Duration::from_millis(100)..=Duration::from_secs(300)).contains(&request_timeout)
            || ca_pem.is_empty()
            || ca_pem.len() > 64 * 1024
        {
            return Err(Error::InvalidConfiguration);
        }
        let ca = reqwest::Certificate::from_pem(ca_pem).map_err(|_| Error::InvalidConfiguration)?;
        Ok(Self {
            origin,
            client: reqwest::Client::builder()
                .https_only(true)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .add_root_certificate(ca)
                .timeout(request_timeout)
                .build()
                .map_err(|_| Error::InvalidConfiguration)?,
            auth: Auth::Fleet(std::sync::Arc::new(identity)),
        })
    }

    /// Trust a harness CA exclusively for loopback HTTPS conformance tests.
    #[cfg(feature = "conformance-test")]
    pub fn signed_for_local_conformance(
        origin: url::Url,
        identity: Identity,
        ca_pem: &[u8],
    ) -> Result<Self, Error> {
        validate_origin(&origin)?;
        validate_local_conformance_url(&origin)?;
        let ca = reqwest::Certificate::from_pem(ca_pem).map_err(|_| Error::InvalidConfiguration)?;
        let client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .add_root_certificate(ca)
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| Error::InvalidConfiguration)?;
        Ok(Self {
            origin,
            client,
            auth: Auth::Fleet(std::sync::Arc::new(identity)),
        })
    }
    pub fn signed(origin: url::Url, identity: Identity) -> Result<Self, Error> {
        Self::signed_with_timeout(origin, identity, Duration::from_secs(15))
    }

    /// Builds a signed client using the caller's bounded request timeout.
    /// The default signed constructor remains 15 seconds for enrollment and
    /// standalone callers that do not have an application timeout setting.
    pub fn signed_with_timeout(
        origin: url::Url,
        identity: Identity,
        request_timeout: Duration,
    ) -> Result<Self, Error> {
        validate_origin(&origin)?;
        if !(Duration::from_millis(100)..=Duration::from_secs(300)).contains(&request_timeout) {
            return Err(Error::InvalidConfiguration);
        }
        Ok(Self {
            origin,
            client: reqwest::Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(request_timeout)
                .build()
                .map_err(|_| Error::InvalidConfiguration)?,
            auth: super::Auth::Fleet(std::sync::Arc::new(identity)),
        })
    }
    pub async fn enroll(&self) -> Result<String, Error> {
        let super::Auth::Fleet(id) = &self.auth else {
            return Err(Error::InvalidConfiguration);
        };
        self.fleet_status("enroll", serde_json::json!({"publicKey":id.public_key()}))
            .await
    }
    pub async fn heartbeat(&self, active: u16) -> Result<String, Error> {
        if !matches!(self.auth, super::Auth::Fleet(_)) || active > 64 {
            return Err(Error::InvalidRequest);
        }
        self.fleet_status("heartbeat", serde_json::json!({"active":active}))
            .await
    }
    /// Submit proof of the staged key. Operator approval and runtime switching remain separate.
    pub async fn request_rotation(&self) -> Result<RotationReceipt, Error> {
        let Auth::Fleet(identity) = &self.auth else {
            return Err(Error::InvalidConfiguration);
        };
        let request = self
            .request(reqwest::Method::POST, "/v1/worker/fleet/rotate-request")
            .header("idempotency-key", Uuid::new_v4().to_string())
            .json(&serde_json::json!({ "publicKey": identity.public_key() }));
        let (data, _): (serde_json::Value, String) = self.send(request).await?;
        parse_rotation_receipt(&data, identity, time::OffsetDateTime::now_utc())
    }
    async fn fleet_status(&self, path: &str, body: serde_json::Value) -> Result<String, Error> {
        let mut req = self
            .request(reqwest::Method::POST, &format!("/v1/worker/fleet/{path}"))
            .json(&body);
        if path == "enroll" {
            req = req.header("idempotency-key", Uuid::new_v4().to_string());
        }
        let (data, _): (serde_json::Value, String) = self.send(req).await?;
        parse_fleet_state(&data)
    }
}

#[cfg(feature = "conformance-test")]
fn validate_local_conformance_url(url: &url::Url) -> Result<(), Error> {
    if url.scheme() != "https"
        || !matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::InvalidConfiguration);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotationReceipt {
    pub generation: u32,
    pub fingerprint: String,
    pub expires_at: String,
}

fn parse_rotation_receipt(
    data: &serde_json::Value,
    identity: &Identity,
    now: time::OffsetDateTime,
) -> Result<RotationReceipt, Error> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Receipt {
        node_id: String,
        generation: u32,
        state: String,
        fingerprint: String,
        expires_at: String,
    }
    let receipt: Receipt = serde_json::from_value(data.clone()).map_err(|_| Error::Protocol)?;
    let expiry = time::OffsetDateTime::parse(
        &receipt.expires_at,
        &time::format_description::well_known::Rfc3339,
    )
    .map_err(|_| Error::Protocol)?;
    if receipt.node_id != identity.node.as_str()
        || receipt.generation != identity.generation
        || receipt.state != "pending_rotation"
        || receipt.fingerprint != identity.fingerprint()
        || expiry <= now
    {
        return Err(Error::Protocol);
    }
    Ok(RotationReceipt {
        generation: receipt.generation,
        fingerprint: receipt.fingerprint,
        expires_at: receipt.expires_at,
    })
}

fn parse_fleet_state(data: &serde_json::Value) -> Result<String, Error> {
    match data["state"].as_str() {
        Some(state @ ("pending" | "paused" | "enabled" | "draining" | "revoked" | "rejected")) => {
            Ok(state.to_owned())
        }
        _ => Err(Error::Protocol),
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AssignmentClaimRequest {
    request_id: Uuid,
    available: u8,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AssignmentClaimResponse {
    request_id: String,
    assignment: FleetAssignment,
}

#[async_trait]
impl ManagedFleetAssignmentApi for SoyuzClient {
    async fn claim_assignment(&self, request_id: Uuid) -> Result<ManagedFleetClaimResponse, Error> {
        if !matches!(&self.auth, Auth::Fleet(_)) {
            return Err(Error::InvalidConfiguration);
        }
        let request = self
            .request(reqwest::Method::POST, "/v1/worker/assignments/claim")
            .header("idempotency-key", request_id.to_string())
            .json(&AssignmentClaimRequest {
                request_id,
                available: 1,
            });
        let response = self.execute_signed(request).await?;
        let status = response.status();
        if status == reqwest::StatusCode::NO_CONTENT {
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|seconds| (1..=300).contains(seconds))
                .map(Duration::from_secs);
            if !super::read_limited_body(response).await?.is_empty() {
                return Err(Error::Protocol);
            }
            return Ok(ManagedFleetClaimResponse {
                assignment: None,
                retry_after,
            });
        }

        let body = super::read_limited_body(response).await?;
        if !status.is_success() {
            return Err(super::classify_response_error(status, &body));
        }
        let response: super::ApiSuccess<AssignmentClaimResponse> =
            serde_json::from_slice(&body).map_err(|_| Error::Protocol)?;
        if response.data.request_id != request_id.to_string()
            || response
                .data
                .assignment
                .clone()
                .into_queue_envelope()
                .is_err()
        {
            return Err(Error::Protocol);
        }
        Ok(ManagedFleetClaimResponse {
            assignment: Some(response.data.assignment),
            retry_after: None,
        })
    }

    async fn managed_heartbeat(&self, active: u16) -> Result<String, Error> {
        self.heartbeat(active).await
    }
}

pub fn validate_origin(origin: &url::Url) -> Result<(), Error> {
    if origin.scheme() != "https"
        || origin.host_str().is_none()
        || !matches!(origin.path(), "" | "/")
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return Err(Error::InvalidConfiguration);
    }
    Ok(())
}

#[cfg(feature = "managed-fleet-qualification")]
fn validate_fixture_origin(origin: &url::Url) -> Result<(), Error> {
    validate_origin(origin)?;
    if !origin
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case("localhost") || host.ends_with(".test"))
    {
        return Err(Error::InvalidConfiguration);
    }
    Ok(())
}

#[test]
fn signed_only() {
    let id = fossil_core::ids::WorkerId::parse("node1").unwrap();
    let identity = Identity {
        key: Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap(),
        node: id,
        generation: 1,
    };
    let mut req = reqwest::Request::new(
        reqwest::Method::POST,
        "http://example.org/".parse().unwrap(),
    );
    assert!(identity.sign(&mut req).is_err());
    *req.url_mut() = "https://example.org/".parse().unwrap();
    identity.sign(&mut req).unwrap();
    assert!(req.headers().contains_key("x-fleet-signature"));
    assert!(!req.headers().contains_key("authorization"));
    let prior = req.headers()["x-fleet-nonce"].clone();
    identity.sign(&mut req).unwrap();
    assert_ne!(prior, req.headers()["x-fleet-nonce"]);
    req.headers_mut()
        .insert("authorization", "Bearer legacy".parse().unwrap());
    assert!(identity.sign(&mut req).is_err());
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_receipt_requires_the_exact_staged_identity_and_fresh_expiry() {
        let identity = Identity {
            key: Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap(),
            node: WorkerId::parse("node1").unwrap(),
            generation: 2,
        };
        let now = time::OffsetDateTime::parse(
            "2026-12-27T18:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let receipt = serde_json::json!({
            "nodeId": "node1", "generation": 2, "state": "pending_rotation",
            "fingerprint": identity.fingerprint(), "expiresAt": "2026-12-27T18:10:00Z"
        });
        assert!(parse_rotation_receipt(&receipt, &identity, now).is_ok());
        for (field, value) in [
            ("nodeId", serde_json::json!("node2")),
            ("generation", serde_json::json!(1)),
            ("state", serde_json::json!("paused")),
            ("fingerprint", serde_json::json!("00")),
            ("expiresAt", serde_json::json!("2026-12-27T17:59:59Z")),
            ("expiresAt", serde_json::json!("invalid")),
        ] {
            let mut invalid = receipt.clone();
            invalid[field] = value;
            assert_eq!(
                parse_rotation_receipt(&invalid, &identity, now),
                Err(Error::Protocol)
            );
        }
    }

    #[test]
    fn claim_body_matches_soyuz_fleet_v1_contract() {
        let request_id = Uuid::parse_str("01923456-1234-7000-8000-012345678902").unwrap();
        let body = serde_json::to_string(&AssignmentClaimRequest {
            request_id,
            available: 1,
        })
        .unwrap();
        assert_eq!(
            body,
            r#"{"requestId":"01923456-1234-7000-8000-012345678902","available":1}"#
        );
    }

    #[test]
    fn canonical_request_hash_excludes_admission_trace_metadata() {
        let envelope = fossil_core::queue::QueueEnvelope::parse(include_bytes!(
            "../../fossil-core/tests/fixtures/queue-v1-valid.json"
        ))
        .unwrap();
        let expected = FleetAssignment::canonical_request_hash(&envelope.request).unwrap();
        let mut replay = envelope.request;
        replay.idempotency_key =
            Some(Uuid::parse_str("01923456-1234-7000-8000-012345678902").unwrap());
        replay.tracing = Some(fossil_core::queue::TracingMetadata {
            correlation_id: Some(Uuid::parse_str("01923456-1234-7000-8000-012345678901").unwrap()),
            request_id: None,
        });
        assert_eq!(
            FleetAssignment::canonical_request_hash(&replay).unwrap(),
            expected
        );
    }

    #[test]
    fn soyuz_vectors() {
        let vectors: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../fixtures/fleet-v1.json")).unwrap();
        for v in vectors {
            let key = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
            let mut req = reqwest::Request::new(
                v["method"].as_str().unwrap().parse().unwrap(),
                v["url"].as_str().unwrap().parse().unwrap(),
            );
            for (k, val) in v["headers"].as_object().unwrap() {
                req.headers_mut().insert(
                    reqwest::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    val.as_str().unwrap().parse().unwrap(),
                );
            }
            *req.body_mut() = Some(v["body"].as_str().unwrap().to_owned().into());
            assert_eq!(signature(&key, &req).unwrap(), v["signature"]);
        }
    }

    #[test]
    fn assignment_claim_vector_rejects_body_and_idempotency_mutations() {
        let vectors: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../fixtures/fleet-v1.json")).unwrap();
        let vector = vectors
            .iter()
            .find(|value| value["url"] == "https://fixture.invalid/v1/worker/assignments/claim")
            .unwrap();
        let key = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let mut request = reqwest::Request::new(
            reqwest::Method::POST,
            vector["url"].as_str().unwrap().parse().unwrap(),
        );
        for (name, value) in vector["headers"].as_object().unwrap() {
            request.headers_mut().insert(
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.as_str().unwrap().parse().unwrap(),
            );
        }
        *request.body_mut() = Some(vector["body"].as_str().unwrap().to_owned().into());
        let expected = vector["signature"].as_str().unwrap();
        assert_eq!(signature(&key, &request).unwrap(), expected);

        *request.body_mut() = Some(
            r#"{"requestId":"01923456-1234-7000-8000-012345678903","available":1}"#
                .to_owned()
                .into(),
        );
        assert_ne!(signature(&key, &request).unwrap(), expected);

        *request.body_mut() = Some(vector["body"].as_str().unwrap().to_owned().into());
        request.headers_mut().insert(
            "idempotency-key",
            "01923456-1234-7000-8000-012345678903".parse().unwrap(),
        );
        assert_ne!(signature(&key, &request).unwrap(), expected);
    }
    #[test]
    fn persistent_private_key() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("identity");
        let key = load_or_create(&path).unwrap();
        assert_eq!(
            key.public_key().as_ref(),
            load_or_create(&path).unwrap().public_key().as_ref()
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_or_create(&path).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recovers_key_after_link_before_temporary_unlink() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("identity");
        let temporary = dir.join(format!(".identity.fleet-{}.tmp", uuid::Uuid::new_v4()));
        let document = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let expected = Ed25519KeyPair::from_pkcs8(document.as_ref()).unwrap();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .unwrap();
        file.write_all(document.as_ref()).unwrap();
        file.sync_all().unwrap();
        std::fs::hard_link(&temporary, &path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().nlink(), 2);

        let recovered = load_or_create(&path).expect("interrupted key creation should recover");

        assert_eq!(
            recovered.public_key().as_ref(),
            expected.public_key().as_ref()
        );
        assert!(!temporary.exists());
        let metadata = std::fs::metadata(&path).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert_eq!(metadata.nlink(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_existing_single_link_key_is_directory_synced_before_return() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("identity");
        let committed = load_or_create(&path).unwrap();
        let mut sync_calls = 0;

        let reopened = load_or_create_with_directory_sync(&path, |synced_dir| {
            sync_calls += 1;
            assert_eq!(synced_dir, dir);
            Ok(())
        })
        .unwrap();

        assert_eq!(sync_calls, 1);
        assert_eq!(
            reopened.public_key().as_ref(),
            committed.public_key().as_ref()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_replaced_identity_directory_after_snapshot() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let dir = root.join("identity-dir");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("identity");
        load_or_create(&path).unwrap();
        let snapshot = dir.symlink_metadata().unwrap();

        // Replace the directory with another valid directory and key owned by
        // the same user. Matching permissions and UID alone cannot detect this.
        std::fs::rename(&dir, root.join("original")).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        load_or_create(&path).unwrap();

        let result = load_from_directory_snapshot(&path, &snapshot, |_| Ok(()));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_identity_directory_replaced_during_sync() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let dir = root.join("identity-dir");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("identity");
        load_or_create(&path).unwrap();
        let snapshot = dir.symlink_metadata().unwrap();

        let result = load_from_directory_snapshot(&path, &snapshot, |synced_dir| {
            assert_eq!(synced_dir, dir);
            std::fs::rename(&dir, root.join("original"))?;
            std::fs::create_dir(&dir)?;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_identity_open_keeps_one_committed_key() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::sync::{Arc, Barrier};

        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("identity");
        let barrier = Arc::new(Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    Identity::open(&path, WorkerId::parse("fleet-node").unwrap(), 1)
                        .unwrap()
                        .public_key()
                })
            })
            .collect();
        let public_keys: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().expect("identity open thread should succeed"))
            .collect();
        assert!(public_keys.iter().all(|key| key == &public_keys[0]));

        let committed_bytes = std::fs::read(&path).unwrap();
        let existing = Identity::open(&path, WorkerId::parse("fleet-node").unwrap(), 1).unwrap();
        assert_eq!(existing.public_key(), public_keys[0]);
        assert_eq!(std::fs::read(&path).unwrap(), committed_bytes);
        let metadata = std::fs::metadata(&path).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert_eq!(metadata.nlink(), 1);
        assert_eq!(metadata.uid(), std::fs::metadata(&dir).unwrap().uid());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_unrecognized_hard_link_instead_of_repairing_it() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("identity");
        load_or_create(&path).unwrap();
        let unrelated_link = dir.join("unrecognized-hard-link");
        std::fs::hard_link(&path, &unrelated_link).unwrap();

        assert!(load_or_create(&path).is_err());
        assert!(unrelated_link.exists());
        assert_eq!(std::fs::metadata(&path).unwrap().nlink(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_symlinked_identity_without_following_it() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let committed = dir.join("committed");
        load_or_create(&committed).unwrap();
        let symlink = dir.join("identity");
        std::os::unix::fs::symlink(&committed, &symlink).unwrap();

        assert!(load_or_create(&symlink).is_err());
        assert!(symlink.symlink_metadata().unwrap().file_type().is_symlink());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn signed_client_accepts_bare_and_slash_origins() {
        for raw in ["https://soyuz.example", "https://soyuz.example/"] {
            let origin = url::Url::parse(raw).unwrap();
            assert_eq!(origin.path(), "/");
            let identity = Identity {
                key: Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap(),
                node: WorkerId::parse("node1").unwrap(),
                generation: 1,
            };
            assert!(SoyuzClient::signed(origin, identity).is_ok(), "{raw}");
        }
    }

    #[test]
    fn signed_client_uses_configured_bounded_timeout() {
        let origin = url::Url::parse("https://soyuz.example/").unwrap();
        let identity = || Identity {
            key: Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap(),
            node: WorkerId::parse("node1").unwrap(),
            generation: 1,
        };
        for timeout in [Duration::from_millis(100), Duration::from_secs(300)] {
            assert!(SoyuzClient::signed_with_timeout(origin.clone(), identity(), timeout).is_ok());
        }
        for timeout in [Duration::from_millis(99), Duration::from_secs(301)] {
            assert!(matches!(
                SoyuzClient::signed_with_timeout(origin.clone(), identity(), timeout),
                Err(Error::InvalidConfiguration)
            ));
        }
    }

    #[cfg(feature = "managed-fleet-qualification")]
    #[test]
    fn fixture_ca_override_accepts_only_reserved_fixture_origins() {
        for raw in ["https://soyuz-fixture.test", "https://localhost:9443"] {
            assert!(
                validate_fixture_origin(&url::Url::parse(raw).unwrap()).is_ok(),
                "{raw}"
            );
        }
        for raw in [
            "https://soyuz.example",
            "https://127.0.0.1:9443",
            "https://soyuz-fixture.test.example",
        ] {
            assert!(
                matches!(
                    validate_fixture_origin(&url::Url::parse(raw).unwrap()),
                    Err(Error::InvalidConfiguration)
                ),
                "{raw}"
            );
        }
    }

    #[test]
    fn fleet_status_requires_an_authoritative_recognized_state() {
        assert_eq!(
            parse_fleet_state(&serde_json::json!({ "state": "enabled" })).unwrap(),
            "enabled"
        );
        for response in [
            serde_json::json!({ "accepted": true, "recorded": true }),
            serde_json::json!({ "state": "pending_rotation" }),
            serde_json::json!({ "state": 200 }),
        ] {
            assert_eq!(parse_fleet_state(&response), Err(Error::Protocol));
        }
    }

    #[test]
    fn signed_client_rejects_urls_that_are_not_https_origins() {
        for raw in [
            "http://soyuz.example/",
            "https://soyuz.example/api",
            "https://user@soyuz.example/",
            "https://user:secret@soyuz.example/",
            "https://soyuz.example/?mode=1",
            "https://soyuz.example/#fleet",
        ] {
            let origin = url::Url::parse(raw).unwrap();
            let identity = Identity {
                key: Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap(),
                node: WorkerId::parse("node1").unwrap(),
                generation: 1,
            };
            assert!(
                matches!(
                    SoyuzClient::signed(origin, identity),
                    Err(Error::InvalidConfiguration)
                ),
                "{raw}"
            );
        }
    }
}
