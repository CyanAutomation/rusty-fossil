//! Trusted-host construction of the Kirisame publication artifact v1 format.
//!
//! This crate only produces and validates a deterministic manifest. Network
//! upload, durable identities, validation evidence, and publication intent
//! remain the responsibility of the Soyuz worker integration.

use base64::Engine;
use fossil_workspace::{PreparedWorkspace, RepositoryPolicy, WorkspaceError};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use thiserror::Error;
use unicode_normalization::UnicodeNormalization;
use url::Url;
use uuid::Uuid;

const MAX_FILES: usize = 100;
const MAX_FILE_BYTES: usize = 1_048_576;
const MAX_TOTAL_CONTENT_BYTES: usize = 5 * 1_048_576;
const MAX_CANONICAL_BYTES: usize = 8 * 1_048_576;

#[derive(Debug, Clone)]
struct CompiledAllowlist(Vec<String>);

impl CompiledAllowlist {
    fn is_match(&self, path: &str) -> bool {
        self.0.iter().any(|pattern| glob_matches(pattern, path))
    }
}

#[derive(Debug, Error)]
pub enum PublicationError {
    #[error("workspace inspection failed: {0}")]
    Workspace(#[from] WorkspaceError),
    #[error("publication identity, repository, or base reference is invalid")]
    InvalidIdentity,
    #[error("workspace contains a path or Git feature Kirisame cannot publish")]
    UnsafePathOrMode,
    #[error("a changed path is outside the authorized file allowlist")]
    PathNotAllowed,
    #[error("changed files exceed the configured diff or manifest limit")]
    TooLarge,
    #[error("changed content is not permitted UTF-8 text")]
    InvalidContent,
    #[error("changed content or path resembles a credential or private key")]
    PossibleSecret,
    #[error("manifest serialization failed")]
    Serialization,
    #[error("workspace filesystem could not be read safely")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RepositoryName {
    pub owner: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArtifactContent {
    pub media_type: String,
    pub encoding: String,
    pub byte_length: usize,
    pub sha256: String,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArtifactFile {
    pub operation: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_blob_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<ArtifactContent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublicationArtifact {
    pub contract_version: String,
    pub artifact_id: Uuid,
    pub run_id: Uuid,
    pub repository: RepositoryName,
    pub base_ref: String,
    pub base_sha: String,
    pub file_count: usize,
    pub total_bytes: usize,
    pub files: Vec<ArtifactFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltArtifact {
    pub artifact: PublicationArtifact,
    /// RFC 8785 canonical bytes of the artifact object (the Kirisame `value`).
    pub canonical_json: Vec<u8>,
    /// Lowercase SHA-256 with the Soyuz/Kirisame `sha256:` prefix.
    pub digest: String,
}

/// Inspect and encode the actual worktree relative to its pinned base tree.
/// `artifact_id` must already be durably reserved by the caller before any
/// external request so retries can reuse byte-identical content and identity.
pub async fn build_artifact(
    policy: &RepositoryPolicy,
    workspace: &PreparedWorkspace,
    artifact_id: Uuid,
    run_id: Uuid,
    allowed_path_patterns: Option<&[String]>,
    max_diff_bytes: Option<u64>,
) -> Result<BuiltArtifact, PublicationError> {
    if artifact_id.get_version_num() != 7 || run_id.get_version_num() != 7 {
        return Err(PublicationError::InvalidIdentity);
    }
    let repository = repository_name(workspace.repository_url())?;
    let base_ref = workspace.authorized_git_ref().to_owned();
    let base_sha = workspace.resolved_commit().to_owned();
    validate_base_ref(&base_ref)?;
    if !matches!(base_sha.len(), 40 | 64)
        || !base_sha
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(PublicationError::InvalidIdentity);
    }

    let changes = policy.inspect_changes(workspace).await?;
    if changes.is_empty() || changes.len() > MAX_FILES {
        return Err(PublicationError::TooLarge);
    }
    let allowed = compile_allowlist(allowed_path_patterns)?;
    let mut seen_paths = HashSet::new();
    let mut files = Vec::with_capacity(changes.len());
    let mut total_bytes = 0_usize;
    let mut changed_bytes = 0_u64;

    for change in &changes {
        validate_path(&change.path)?;
        let folded_path = change.path.to_lowercase();
        if !seen_paths.insert(folded_path.clone())
            || seen_paths.iter().any(|other| {
                other != &folded_path
                    && (other.starts_with(&format!("{folded_path}/"))
                        || folded_path.starts_with(&format!("{other}/")))
            })
        {
            return Err(PublicationError::UnsafePathOrMode);
        }
        if let Some(allowed) = &allowed
            && !allowed.is_match(&change.path)
        {
            return Err(PublicationError::PathNotAllowed);
        }
        if (change.status != 'D' && change.new_mode != "100644")
            || (change.status != 'A' && change.old_mode != "100644")
        {
            return Err(PublicationError::UnsafePathOrMode);
        }
        changed_bytes = changed_bytes
            .checked_add(change.old_size)
            .and_then(|value| value.checked_add(change.new_size))
            .ok_or(PublicationError::TooLarge)?;
        if max_diff_bytes.is_some_and(|limit| changed_bytes > limit) {
            return Err(PublicationError::TooLarge);
        }
        let base_blob_sha = (change.status != 'A').then(|| change.old_blob_sha.clone());
        let content = if change.status == 'D' {
            None
        } else {
            let bytes = read_changed_file(workspace.path(), &change.path)?;
            if bytes.len() > MAX_FILE_BYTES {
                return Err(PublicationError::TooLarge);
            }
            validate_text(&bytes)?;
            reject_secret_material(&change.path, &bytes)?;
            let sha = digest(&SHA256, &bytes);
            let sha_hex = hex(sha.as_ref());
            total_bytes = total_bytes
                .checked_add(bytes.len())
                .filter(|value| *value <= MAX_TOTAL_CONTENT_BYTES)
                .ok_or(PublicationError::TooLarge)?;
            Some(ArtifactContent {
                media_type: "text/plain; charset=utf-8".to_owned(),
                encoding: "base64".to_owned(),
                byte_length: bytes.len(),
                sha256: sha_hex,
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
            })
        };
        files.push(ArtifactFile {
            operation: match change.status {
                'A' => "add",
                'M' => "modify",
                'D' => "delete",
                _ => return Err(PublicationError::UnsafePathOrMode),
            }
            .to_owned(),
            path: change.path.clone(),
            base_blob_sha,
            content,
        });
    }

    let artifact = PublicationArtifact {
        contract_version: "1".to_owned(),
        artifact_id,
        run_id,
        repository,
        base_ref,
        base_sha,
        file_count: files.len(),
        total_bytes,
        files,
    };
    let value = serde_json::to_value(&artifact).map_err(|_| PublicationError::Serialization)?;
    let canonical_json = canonicalize(&value)?;
    if canonical_json.len() > MAX_CANONICAL_BYTES {
        return Err(PublicationError::TooLarge);
    }
    let digest = format!("sha256:{}", hex(digest(&SHA256, &canonical_json).as_ref()));
    Ok(BuiltArtifact {
        artifact,
        canonical_json,
        digest,
    })
}

/// RFC 8785 canonical JSON for the JSON values used by the manifest contract.
/// Artifact numbers are bounded nonnegative integers; floats and integers
/// outside the interoperable IEEE-754 range are rejected.
pub fn canonicalize(value: &Value) -> Result<Vec<u8>, PublicationError> {
    fn write(value: &Value, output: &mut Vec<u8>) -> Result<(), PublicationError> {
        match value {
            Value::Null => output.extend_from_slice(b"null"),
            Value::Bool(value) => output.extend_from_slice(if *value { b"true" } else { b"false" }),
            Value::Number(number) => {
                let Some(integer) = number.as_u64() else {
                    return Err(PublicationError::Serialization);
                };
                if integer > 9_007_199_254_740_991 {
                    return Err(PublicationError::Serialization);
                }
                output.extend_from_slice(integer.to_string().as_bytes());
            }
            Value::String(value) => output.extend_from_slice(
                serde_json::to_string(value)
                    .map_err(|_| PublicationError::Serialization)?
                    .as_bytes(),
            ),
            Value::Array(values) => {
                output.push(b'[');
                for (index, item) in values.iter().enumerate() {
                    if index > 0 {
                        output.push(b',');
                    }
                    write(item, output)?;
                }
                output.push(b']');
            }
            Value::Object(values) => {
                let mut keys = values.keys().collect::<Vec<_>>();
                keys.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
                output.push(b'{');
                for (index, key) in keys.into_iter().enumerate() {
                    if index > 0 {
                        output.push(b',');
                    }
                    output.extend_from_slice(
                        serde_json::to_string(key)
                            .map_err(|_| PublicationError::Serialization)?
                            .as_bytes(),
                    );
                    output.push(b':');
                    write(&values[key], output)?;
                }
                output.push(b'}');
            }
        }
        Ok(())
    }
    let mut output = Vec::new();
    write(value, &mut output)?;
    Ok(output)
}

fn compile_allowlist(
    patterns: Option<&[String]>,
) -> Result<Option<CompiledAllowlist>, PublicationError> {
    let Some(patterns) = patterns else {
        return Ok(None);
    };
    if patterns.iter().any(|pattern| {
        pattern.is_empty()
            || pattern.contains(['\\', '[', ']', '{', '}', '!'])
            || pattern
                .split('/')
                .any(|component| component == ".." || component == ".")
    }) {
        return Err(PublicationError::PathNotAllowed);
    }
    Ok(Some(CompiledAllowlist(patterns.to_vec())))
}

fn glob_matches(pattern: &str, path: &str) -> bool {
    fn match_at(
        pattern: &[char],
        path: &[char],
        pattern_index: usize,
        path_index: usize,
        memo: &mut std::collections::HashMap<(usize, usize), bool>,
    ) -> bool {
        if let Some(result) = memo.get(&(pattern_index, path_index)) {
            return *result;
        }
        let result = if pattern_index == pattern.len() {
            path_index == path.len()
        } else if pattern[pattern_index] == '*' {
            let double_star = pattern.get(pattern_index + 1) == Some(&'*');
            let after_stars = pattern_index + if double_star { 2 } else { 1 };
            if double_star && pattern.get(after_stars) == Some(&'/') {
                match_at(pattern, path, after_stars + 1, path_index, memo)
                    || (path_index..path.len()).any(|index| {
                        path[index] == '/'
                            && match_at(pattern, path, after_stars + 1, index + 1, memo)
                    })
            } else if double_star {
                (path_index..=path.len())
                    .any(|index| match_at(pattern, path, after_stars, index, memo))
            } else {
                match_at(pattern, path, after_stars, path_index, memo)
                    || (path_index < path.len()
                        && path[path_index] != '/'
                        && match_at(pattern, path, pattern_index, path_index + 1, memo))
            }
        } else if pattern[pattern_index] == '?' {
            path.get(path_index).is_some_and(|character| {
                *character != '/'
                    && match_at(pattern, path, pattern_index + 1, path_index + 1, memo)
            })
        } else {
            path.get(path_index).is_some_and(|character| {
                *character == pattern[pattern_index]
                    && match_at(pattern, path, pattern_index + 1, path_index + 1, memo)
            })
        };
        memo.insert((pattern_index, path_index), result);
        result
    }
    match_at(
        &pattern.chars().collect::<Vec<_>>(),
        &path.chars().collect::<Vec<_>>(),
        0,
        0,
        &mut std::collections::HashMap::new(),
    )
}

fn repository_name(repository_url: &str) -> Result<RepositoryName, PublicationError> {
    let url = Url::parse(repository_url).map_err(|_| PublicationError::InvalidIdentity)?;
    let segments = url
        .path_segments()
        .ok_or(PublicationError::InvalidIdentity)?
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    if segments.len() != 2 {
        return Err(PublicationError::InvalidIdentity);
    }
    let owner = segments[0].to_ascii_lowercase();
    let name = segments[1]
        .strip_suffix(".git")
        .unwrap_or(segments[1])
        .to_ascii_lowercase();
    if !valid_owner(&owner) || !valid_repo_name(&name) {
        return Err(PublicationError::InvalidIdentity);
    }
    Ok(RepositoryName { owner, name })
}

fn valid_owner(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 39
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_repo_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
        })
}

fn validate_base_ref(value: &str) -> Result<(), PublicationError> {
    if value.is_empty()
        || value.len() > 128
        || value.contains("..")
        || value.contains("@{")
        || value.split('/').any(|component| {
            component.is_empty()
                || component.len() > 63
                || !component.as_bytes()[0].is_ascii_alphanumeric()
                || !component
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                || component.ends_with(".lock")
                || !component
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
    {
        return Err(PublicationError::InvalidIdentity);
    }
    Ok(())
}

fn validate_path(path: &str) -> Result<(), PublicationError> {
    if path.is_empty()
        || path.len() > 1024
        || path.nfc().collect::<String>() != path
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains(':')
    {
        return Err(PublicationError::UnsafePathOrMode);
    }
    for component in path.split('/') {
        let lowered = component.to_ascii_lowercase();
        let base = lowered.split('.').next().unwrap_or_default();
        if component.is_empty()
            || component == "."
            || component == ".."
            || component.ends_with('.')
            || component.ends_with(' ')
            || component.eq_ignore_ascii_case(".git")
            || component.eq_ignore_ascii_case(".gitattributes")
            || matches!(
                base,
                "con"
                    | "prn"
                    | "aux"
                    | "nul"
                    | "com1"
                    | "com2"
                    | "com3"
                    | "com4"
                    | "com5"
                    | "com6"
                    | "com7"
                    | "com8"
                    | "com9"
                    | "lpt1"
                    | "lpt2"
                    | "lpt3"
                    | "lpt4"
                    | "lpt5"
                    | "lpt6"
                    | "lpt7"
                    | "lpt8"
                    | "lpt9"
            )
            || component
                .chars()
                .any(|character| character.is_control() || is_format_control(character))
        {
            return Err(PublicationError::UnsafePathOrMode);
        }
    }
    let lower = path.to_ascii_lowercase();
    if lower.starts_with(".github/workflows/") || lower == ".github/workflows" {
        return Err(PublicationError::UnsafePathOrMode);
    }
    Ok(())
}

fn validate_text(bytes: &[u8]) -> Result<(), PublicationError> {
    let text = std::str::from_utf8(bytes).map_err(|_| PublicationError::InvalidContent)?;
    if text.starts_with("version https://git-lfs.github.com/spec/v1\n")
        || text
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(PublicationError::InvalidContent);
    }
    Ok(())
}

fn is_format_control(character: char) -> bool {
    matches!(
        character as u32,
        0x00ad
            | 0x061c
            | 0x06dd
            | 0x070f
            | 0x08e2
            | 0x180e
            | 0x200b..=0x200f
            | 0x202a..=0x202e
            | 0x2060..=0x206f
            | 0xfeff
            | 0xfff9..=0xfffb
            | 0x110bd
            | 0x110cd
            | 0x1bca0..=0x1bca3
            | 0x1d173..=0x1d17a
            | 0xe0001
            | 0xe0020..=0xe007f
    )
}

fn reject_secret_material(path: &str, bytes: &[u8]) -> Result<(), PublicationError> {
    let path = path.to_ascii_lowercase();
    let basename = path.rsplit('/').next().unwrap_or_default();
    let sensitive_name = basename == ".env"
        || basename.starts_with(".env.") && !basename.ends_with(".example")
        || basename == "id_rsa"
        || basename == "id_ed25519"
        || basename.ends_with(".pem")
        || basename.ends_with(".p12")
        || basename == "credentials" && path.contains(".aws/");
    let text = std::str::from_utf8(bytes).map_err(|_| PublicationError::InvalidContent)?;
    let obvious_secret = text.contains("-----BEGIN PRIVATE KEY-----")
        || text.contains("-----BEGIN RSA PRIVATE KEY-----")
        || text.contains("-----BEGIN OPENSSH PRIVATE KEY-----")
        || contains_prefixed_token(text, "ghp_", 30)
        || contains_prefixed_token(text, "github_pat_", 30)
        || text.lines().any(|line| {
            line.as_bytes().windows(20).any(|window| {
                window.starts_with(b"AKIA") && window[4..].iter().all(u8::is_ascii_alphanumeric)
            })
        });
    if sensitive_name || obvious_secret {
        return Err(PublicationError::PossibleSecret);
    }
    Ok(())
}

fn contains_prefixed_token(text: &str, prefix: &str, minimum_suffix: usize) -> bool {
    text.match_indices(prefix).any(|(offset, _)| {
        text[offset + prefix.len()..]
            .chars()
            .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
            .count()
            >= minimum_suffix
    })
}

fn read_changed_file(workspace_root: &Path, relative: &str) -> Result<Vec<u8>, PublicationError> {
    let mut path = PathBuf::from(workspace_root);
    for component in relative.split('/') {
        path.push(component);
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            return Err(PublicationError::UnsafePathOrMode);
        }
    }
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(PublicationError::TooLarge);
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || opened.len() != metadata.len() {
        return Err(PublicationError::UnsafePathOrMode);
    }
    let mut bytes = Vec::with_capacity(opened.len() as usize);
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE_BYTES || bytes.len() as u64 != opened.len() {
        return Err(PublicationError::TooLarge);
    }
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::{
        PublicationError, build_artifact, canonicalize, reject_secret_material, validate_path,
    };
    use fossil_workspace::{RepositoryPolicy, WorkspaceIdentity};
    use serde_json::{Value, json};
    use std::process::Command;
    use tempfile::tempdir;
    use uuid::Uuid;

    const REPOSITORY_URL: &str = "https://github.com/CyanAutomation/somatic";

    fn git(cwd: &std::path::Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[cfg(unix)]
    fn prepare_fixture_workspace(root: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;

        fn prepare_git_metadata(path: &std::path::Path) {
            for entry in std::fs::read_dir(path).unwrap() {
                let child = entry.unwrap().path();
                let metadata = std::fs::symlink_metadata(&child).unwrap();
                assert!(!metadata.file_type().is_symlink());
                if metadata.is_dir() {
                    prepare_git_metadata(&child);
                    std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o550))
                        .unwrap();
                } else {
                    assert!(metadata.is_file());
                    std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o440))
                        .unwrap();
                }
            }
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o550)).unwrap();
        }

        fn prepare_checkout(path: &std::path::Path, root: &std::path::Path) {
            for entry in std::fs::read_dir(path).unwrap() {
                let child = entry.unwrap().path();
                let metadata = std::fs::symlink_metadata(&child).unwrap();
                assert!(!metadata.file_type().is_symlink());
                if path == root && child.file_name().is_some_and(|name| name == ".git") {
                    assert!(metadata.is_dir());
                    prepare_git_metadata(&child);
                } else if metadata.is_dir() {
                    prepare_checkout(&child, root);
                    std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o2770))
                        .unwrap();
                } else {
                    assert!(metadata.is_file());
                    let mode = if metadata.permissions().mode() & 0o111 != 0 {
                        0o770
                    } else {
                        0o660
                    };
                    std::fs::set_permissions(&child, std::fs::Permissions::from_mode(mode))
                        .unwrap();
                }
            }
        }

        prepare_checkout(root, root);
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o2770)).unwrap();
    }

    #[cfg(not(unix))]
    fn prepare_fixture_workspace(_root: &std::path::Path) {}

    fn v7(value: &str) -> Uuid {
        Uuid::parse_str(value).unwrap()
    }

    #[test]
    fn canonical_digest_matches_the_official_kirisame_contract_fixture() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/kirisame-artifact-add-modify-delete.json"
        ))
        .unwrap();
        let artifact = &fixture["value"];
        let bytes = canonicalize(artifact).unwrap();
        let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
        let actual = digest
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(
            actual,
            "0431e0e1ee61b9b2c10cdced895c6c879f168b47a8527c4732ceccae2a94dd10"
        );
    }

    #[test]
    fn canonicalization_sorts_object_keys_by_utf16_and_rejects_floats() {
        let value = json!({"z": 1, "a": 2, "\u{10000}": 3, "\u{e000}": 4});
        assert_eq!(
            canonicalize(&value).unwrap(),
            "{\"a\":2,\"z\":1,\"𐀀\":3,\"\u{e000}\":4}".as_bytes()
        );
        assert!(canonicalize(&json!(1.5)).is_err());
    }

    #[tokio::test]
    async fn builds_add_modify_delete_manifest_from_actual_workspace() {
        let temp = tempdir().unwrap();
        let repo_root = temp.path().join("repo");
        let workspaces = temp.path().join("workspaces");
        std::fs::create_dir(&repo_root).unwrap();
        std::fs::create_dir(&workspaces).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&workspaces, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        git(&repo_root, &["init", "--quiet"]);
        git(&repo_root, &["config", "user.name", "Fixture"]);
        git(
            &repo_root,
            &["config", "user.email", "fixture@example.invalid"],
        );
        std::fs::create_dir(repo_root.join("docs")).unwrap();
        std::fs::write(repo_root.join("docs/guide.md"), "Old guide text.\n").unwrap();
        std::fs::write(repo_root.join("obsolete.txt"), "obsolete\n").unwrap();
        git(&repo_root, &["add", "."]);
        git(&repo_root, &["commit", "--quiet", "-m", "base"]);
        let base_sha = git(&repo_root, &["rev-parse", "HEAD"]);
        git(&repo_root, &["remote", "add", "origin", REPOSITORY_URL]);

        let policy = RepositoryPolicy::new(&workspaces, [REPOSITORY_URL]).unwrap();
        let identity = WorkspaceIdentity::new();
        let workspace_path = policy.workspace_path(&identity);
        git(
            &repo_root,
            &[
                "clone",
                "--quiet",
                "--local",
                ".",
                workspace_path.to_str().unwrap(),
            ],
        );
        git(
            &workspace_path,
            &["config", "--local", "remote.origin.url", REPOSITORY_URL],
        );
        std::fs::write(workspace_path.join("README.md"), "Hello, world!\n").unwrap();
        std::fs::write(workspace_path.join("docs/guide.md"), "Updated guide.\n").unwrap();
        std::fs::remove_file(workspace_path.join("obsolete.txt")).unwrap();
        prepare_fixture_workspace(&workspace_path);
        let workspace = policy
            .restore_prepared_workspace(identity, REPOSITORY_URL, "main", &base_sha)
            .await
            .unwrap();
        let patterns = vec![
            "**/*.md".to_owned(),
            "README.md".to_owned(),
            "obsolete.txt".to_owned(),
        ];
        let artifact = build_artifact(
            &policy,
            &workspace,
            v7("019a6000-0000-7000-8000-000000000003"),
            v7("019a6000-0000-7000-8000-000000000002"),
            Some(&patterns),
            Some(1_000),
        )
        .await
        .unwrap();

        assert_eq!(artifact.artifact.file_count, 3);
        assert_eq!(artifact.artifact.total_bytes, 29);
        assert_eq!(
            artifact
                .artifact
                .files
                .iter()
                .map(|file| file.operation.as_str())
                .collect::<Vec<_>>(),
            ["add", "modify", "delete"]
        );
        assert_eq!(artifact.artifact.base_sha, base_sha);
        assert_eq!(artifact.artifact.repository.owner, "cyanautomation");
        assert!(artifact.digest.starts_with("sha256:"));
        assert_eq!(
            canonicalize(&serde_json::to_value(&artifact.artifact).unwrap()).unwrap(),
            artifact.canonical_json
        );
    }

    #[tokio::test]
    async fn builds_manifest_from_sha256_repository() {
        let temp = tempdir().unwrap();
        let repo_root = temp.path().join("repo");
        let workspaces = temp.path().join("workspaces");
        std::fs::create_dir(&repo_root).unwrap();
        std::fs::create_dir(&workspaces).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&workspaces, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        git(&repo_root, &["init", "--quiet", "--object-format=sha256"]);
        git(&repo_root, &["config", "user.name", "Fixture"]);
        git(
            &repo_root,
            &["config", "user.email", "fixture@example.invalid"],
        );
        std::fs::write(repo_root.join("README.md"), "Base text.\n").unwrap();
        git(&repo_root, &["add", "."]);
        git(&repo_root, &["commit", "--quiet", "-m", "base"]);
        let base_sha = git(&repo_root, &["rev-parse", "HEAD"]);
        assert_eq!(base_sha.len(), 64);
        git(&repo_root, &["remote", "add", "origin", REPOSITORY_URL]);

        let policy = RepositoryPolicy::new(&workspaces, [REPOSITORY_URL]).unwrap();
        let identity = WorkspaceIdentity::new();
        let workspace_path = policy.workspace_path(&identity);
        git(
            &repo_root,
            &[
                "clone",
                "--quiet",
                "--local",
                ".",
                workspace_path.to_str().unwrap(),
            ],
        );
        git(
            &workspace_path,
            &["config", "--local", "remote.origin.url", REPOSITORY_URL],
        );
        std::fs::write(workspace_path.join("README.md"), "Updated text.\n").unwrap();
        prepare_fixture_workspace(&workspace_path);
        let workspace = policy
            .restore_prepared_workspace(identity, REPOSITORY_URL, "main", &base_sha)
            .await
            .unwrap();

        let artifact = build_artifact(
            &policy,
            &workspace,
            v7("019a6000-0000-7000-8000-000000000003"),
            v7("019a6000-0000-7000-8000-000000000002"),
            None,
            None,
        )
        .await
        .unwrap();

        assert_eq!(artifact.artifact.base_sha, base_sha);
    }

    #[test]
    fn rejects_non_nfc_unsafe_paths_and_obvious_private_keys() {
        for path in [
            "../escape",
            ".git/config",
            ".github/workflows/publish.yml",
            "e\u{301}.txt",
            "aux.txt",
        ] {
            assert!(
                matches!(validate_path(path), Err(PublicationError::UnsafePathOrMode)),
                "accepted {path:?}"
            );
        }
        assert!(matches!(
            reject_secret_material("keys/private.pem", b"-----BEGIN PRIVATE KEY-----"),
            Err(PublicationError::PossibleSecret)
        ));
        assert!(matches!(
            reject_secret_material(
                "src/token.rs",
                b"const X: &str = \"ghp_abcdefghijklmnopqrstuvwxyz123456\";"
            ),
            Err(PublicationError::PossibleSecret)
        ));
    }

    #[test]
    fn request_globs_match_repository_allowlist_patterns() {
        assert!(super::glob_matches("src/**", "src/lib.rs"));
        assert!(super::glob_matches("**/*.md", "README.md"));
        assert!(super::glob_matches("**/*.md", "docs/guide.md"));
        assert!(!super::glob_matches("src/*.rs", "src/nested/lib.rs"));
        assert!(!super::glob_matches("docs/**", "src/guide.md"));
    }
}
