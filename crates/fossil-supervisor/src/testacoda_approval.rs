//! Operator-owned approval for one versioned Testacoda task.
use fossil_core::ids::RunId;
use serde::Deserialize;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

#[derive(Debug, thiserror::Error)]
#[error("invalid or unreadable Testacoda task approval")]
pub struct InvalidTaskApproval;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskApproval {
    schema_version: u32,
    run_id: RunId,
    commit: String,
    readme_blob: String,
}

impl TaskApproval {
    pub fn read(path: &Path) -> Result<Self, InvalidTaskApproval> {
        Self::read_version(path, 1)
    }

    /// Schema 2 is reserved for the portfolio-link profile.
    pub fn read_portfolio_v4(path: &Path) -> Result<Self, InvalidTaskApproval> {
        Self::read_version(path, 2)
    }

    fn read_version(path: &Path, version: u32) -> Result<Self, InvalidTaskApproval> {
        if !path.is_absolute() {
            return Err(InvalidTaskApproval);
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(|_| InvalidTaskApproval)?;
        let meta = file.metadata().map_err(|_| InvalidTaskApproval)?;
        if !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o077 != 0
            || meta.len() > 1024
            || meta.nlink() != 1
        {
            return Err(InvalidTaskApproval);
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(1025)
            .read_to_end(&mut bytes)
            .map_err(|_| InvalidTaskApproval)?;
        if bytes.len() > 1024 {
            return Err(InvalidTaskApproval);
        }
        let approval: Self = serde_json::from_slice(&bytes).map_err(|_| InvalidTaskApproval)?;
        if approval.schema_version != version
            || !git_sha1(&approval.commit)
            || !git_sha1(&approval.readme_blob)
        {
            return Err(InvalidTaskApproval);
        }
        Ok(approval)
    }

    /// Check the Queue run ID before claiming. The commit is checked after Git resolution.
    pub fn matches_run(&self, run_id: RunId) -> bool {
        self.run_id == run_id
    }

    pub fn matches(&self, run_id: RunId, commit: &str) -> bool {
        self.run_id == run_id && self.commit == commit
    }

    pub fn readme_blob(&self) -> &str {
        &self.readme_blob
    }
}

fn git_sha1(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::TaskApproval;
    use fossil_core::ids::RunId;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use uuid::Uuid;

    #[test]
    fn approval_is_private_and_bound_to_one_run_and_exact_objects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approval.json");
        let run = RunId::parse(&Uuid::now_v7().to_string()).unwrap();
        let other = RunId::parse(&Uuid::now_v7().to_string()).unwrap();
        let commit = "e3a1b2fe9c5a6c5314b30c25b0c1826579b730ee";
        let blob = "19ec99b3f1ca1a9459baaa2df60934e09e850f62";
        let json = serde_json::json!({"schemaVersion": 1, "runId": run, "commit": commit, "readmeBlob": blob});
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let approval = TaskApproval::read(&path).unwrap();
        assert!(approval.matches(run, commit));
        assert!(!approval.matches(other, commit));
        assert!(!approval.matches(run, &"a".repeat(40)));
        assert_eq!(approval.readme_blob(), blob);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(TaskApproval::read(&path).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.path().join("link");
        symlink(&path, &link).unwrap();
        assert!(TaskApproval::read(&link).is_err());
    }

    #[test]
    fn portfolio_approval_cannot_authorize_an_api_task() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approval.json");
        let run = RunId::parse(&Uuid::now_v7().to_string()).unwrap();
        let mut json = serde_json::json!({
            "schemaVersion": 2, "runId": run, "commit": "a".repeat(40),
            "readmeBlob": "b".repeat(40)
        });
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(TaskApproval::read(&path).is_err());
        assert!(
            TaskApproval::read_portfolio_v4(&path)
                .unwrap()
                .matches_run(run)
        );
        json["schemaVersion"] = serde_json::json!(1);
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        assert!(TaskApproval::read(&path).is_ok());
        assert!(TaskApproval::read_portfolio_v4(&path).is_err());
    }

    #[test]
    fn malformed_or_unexpected_approval_fields_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approval.json");
        let run = RunId::parse(&Uuid::now_v7().to_string()).unwrap();
        let mut json = serde_json::json!({"schemaVersion": 1, "runId": run,
            "commit": "a".repeat(40), "readmeBlob": "b".repeat(40)});
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        for (key, value) in [
            ("commit", serde_json::json!("A".repeat(40))),
            ("readmeBlob", serde_json::json!("abc")),
            ("schemaVersion", serde_json::json!(2)),
            ("repository", serde_json::json!("other")),
        ] {
            let original = json.get(key).cloned();
            json[key] = value;
            std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
            assert!(TaskApproval::read(&path).is_err(), "{key}");
            if let Some(original) = original {
                json[key] = original;
            } else {
                json.as_object_mut().unwrap().remove(key);
            }
        }
    }
}
