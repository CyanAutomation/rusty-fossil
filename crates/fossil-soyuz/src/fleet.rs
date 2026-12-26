use super::SoyuzClientError as Error;
use ring::{
    digest::{SHA256, digest},
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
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
fn load_or_create(path: &Path) -> io::Result<Ed25519KeyPair> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || meta.mode() & 0o777 != 0o700 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if !path.try_exists()? {
        let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| io::ErrorKind::Other)?;
        let tmp = dir.join(uuid::Uuid::new_v4().to_string());
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = file
            .write_all(doc.as_ref())
            .and_then(|_| file.sync_all())
            .and_then(|_| fs::hard_link(&tmp, path));
        fs::remove_file(tmp)?;
        if let Err(e) = result
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
        fs::File::open(dir)?.sync_all()?;
    }
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = f.metadata()?;
    if !m.is_file() || m.mode() & 0o777 != 0o600 || m.uid() != meta.uid() || m.nlink() != 1 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut buf = Vec::new();
    f.take(256).read_to_end(&mut buf)?;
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
    pub fn signed(origin: url::Url, identity: Identity) -> Result<Self, Error> {
        if origin.scheme() != "https"
            || origin.path() != "/"
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.query().is_some()
            || origin.fragment().is_some()
        {
            return Err(Error::InvalidConfiguration);
        }
        Ok(Self {
            origin,
            client: reqwest::Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(15))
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
    async fn fleet_status(&self, path: &str, body: serde_json::Value) -> Result<String, Error> {
        let req = self
            .request(reqwest::Method::POST, &format!("/v1/worker/fleet/{path}"))
            .json(&body);
        let (data, _): (serde_json::Value, String) = self.send(req).await?;
        match data["state"].as_str() {
            Some(
                state @ ("pending" | "paused" | "enabled" | "draining" | "revoked" | "rejected"),
            ) => Ok(state.to_owned()),
            _ => Err(Error::Protocol),
        }
    }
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
}
