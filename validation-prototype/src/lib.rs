//! Small, deterministic comparison primitives and a deliberately narrow local
//! fixture runner. The runner never evaluates a request-provided command.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const SCHEMA_VERSION: u16 = 1;
pub const PROFILE_ID: &str = "fixture-validation";
pub const PROFILE_VERSION: u16 = 1;
pub const TOOLCHAIN_ID: &str = "rustc-1.89.0";
pub const DEPENDENCY_STRATEGY: &str = "synthetic-no-install-v1";
pub const MAX_EVIDENCE_BYTES: usize = 192;
pub const MAX_SNAPSHOT_FILES: usize = 256;
pub const MAX_SNAPSHOT_ENTRIES: usize = 1_024;
pub const MAX_SNAPSHOT_BYTES: u64 = 1024 * 1024;
pub const MAX_REPORT_BYTES: u64 = 256 * 1024;
const CHECK_TIMEOUT_MS: u64 = 120;
const DELAY_PROBE_MS: u64 = 2_000;
const SNAPSHOT_DOMAIN: &[u8] = b"rusty-fossil.validation.snapshot\0v1\0";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProfileIdentity {
    pub id: String,
    pub version: u16,
    pub toolchain_id: String,
    pub dependency_strategy: String,
}

pub fn fixture_profile() -> ProfileIdentity {
    ProfileIdentity {
        id: PROFILE_ID.to_owned(),
        version: PROFILE_VERSION,
        toolchain_id: TOOLCHAIN_ID.to_owned(),
        dependency_strategy: DEPENDENCY_STRATEGY.to_owned(),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SourceIdentity {
    pub repository: String,
    pub revision: ImmutableRevision,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ImmutableRevision {
    GitCommit(String),
    SnapshotSha256(String),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ValidationRequest {
    pub schema_version: u16,
    pub request_id: String,
    pub source: SourceIdentity,
    pub profile: ProfileIdentity,
    /// IDs are profile-owned stable names. Paths and commands are never sent.
    pub check_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ValidationResult {
    pub schema_version: u16,
    pub request_id: String,
    pub source: SourceIdentity,
    pub profile: ProfileIdentity,
    pub checks: Vec<CheckResult>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CheckResult {
    pub check_id: String,
    pub required: bool,
    pub outcome: CheckOutcome,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CheckOutcome {
    pub status: CheckStatus,
    pub exit_status: Option<i32>,
    pub elapsed_ms: u64,
    pub evidence: Evidence,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Passed,
    Failed,
    TimedOut,
    Skipped,
    NotApplicable,
    Unavailable,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// A short fixed message. Source contents and process output are never copied.
    pub output: String,
    pub output_sha256: String,
    pub original_bytes: u64,
    pub truncated: bool,
    pub redacted: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Classification {
    UnchangedPass,
    PreExistingFailure,
    NewlyIntroducedRegression,
    FixedFailure,
    MissingEvidence,
    UnavailableEvidence,
    NotApplicable,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ComparisonItem {
    pub check_id: String,
    pub required: bool,
    pub baseline: Option<CheckStatus>,
    pub post_change: Option<CheckStatus>,
    pub classification: Classification,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ComparisonSummary {
    pub unchanged_pass: u32,
    pub pre_existing_failure: u32,
    pub newly_introduced_regression: u32,
    pub fixed_failure: u32,
    pub missing_evidence: u32,
    pub unavailable_evidence: u32,
    pub not_applicable: u32,
    pub required_gate_clear: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ComparisonReport {
    pub schema_version: u16,
    pub baseline_source: SourceIdentity,
    pub post_change_source: SourceIdentity,
    pub profile: ProfileIdentity,
    pub items: Vec<ComparisonItem>,
    pub summary: ComparisonSummary,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ValidationError {
    UnsupportedSchema(u16),
    InvalidField(&'static str),
    UnknownProfile,
    DuplicateCheckId(String),
    UnknownCheckId(String),
    MissingRequiredCheck(String),
    UnsafePath,
    SnapshotLimit,
    SnapshotChanged,
    InvalidOutcome(String),
    InvalidReport(String),
    IncompatibleProfile,
    IncompatibleRepository,
    IncompatibleSnapshotKinds,
    Io(String),
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedSchema(v) => write!(f, "unsupported schema version {v}"),
            Self::InvalidField(field) => write!(f, "invalid {field}"),
            Self::UnknownProfile => write!(f, "profile is not present in this trusted build"),
            Self::DuplicateCheckId(id) => write!(f, "duplicate check ID: {id}"),
            Self::UnknownCheckId(id) => write!(f, "unknown check ID: {id}"),
            Self::MissingRequiredCheck(id) => {
                write!(f, "required check missing from request: {id}")
            }
            Self::UnsafePath => write!(f, "snapshot contains an unsafe path or file type"),
            Self::SnapshotLimit => write!(f, "snapshot exceeds the configured file or byte bound"),
            Self::SnapshotChanged => write!(f, "snapshot contents changed during validation"),
            Self::InvalidOutcome(id) => write!(f, "invalid outcome for check {id}"),
            Self::InvalidReport(message) => write!(f, "invalid report: {message}"),
            Self::IncompatibleProfile => write!(f, "baseline and post-change profiles differ"),
            Self::IncompatibleRepository => {
                write!(f, "baseline and post-change repository identities differ")
            }
            Self::IncompatibleSnapshotKinds => {
                write!(f, "baseline and post-change revision kinds differ")
            }
            Self::Io(message) => write!(f, "I/O error: {message}"),
        }
    }
}

impl std::error::Error for ValidationError {}

#[derive(Clone)]
enum CheckKind {
    FileEquals {
        relative_path: &'static str,
        expected: &'static [u8],
    },
    NotApplicable {
        message: &'static str,
    },
    Unavailable {
        message: &'static str,
    },
    TimeoutProbe,
}

#[derive(Clone)]
struct CheckDefinition {
    id: &'static str,
    required: bool,
    kind: CheckKind,
}

fn trusted_checks(profile: &ProfileIdentity) -> Result<Vec<CheckDefinition>, ValidationError> {
    if *profile != fixture_profile() {
        return Err(ValidationError::UnknownProfile);
    }
    Ok(vec![
        CheckDefinition {
            id: "fixture.unchanged-pass",
            required: true,
            kind: CheckKind::FileEquals {
                relative_path: "unchanged.txt",
                expected: b"ok\n",
            },
        },
        CheckDefinition {
            id: "fixture.pre-existing-failure",
            required: true,
            kind: CheckKind::FileEquals {
                relative_path: "pre-existing.txt",
                expected: b"ok\n",
            },
        },
        CheckDefinition {
            id: "fixture.new-regression",
            required: true,
            kind: CheckKind::FileEquals {
                relative_path: "regression.txt",
                expected: b"ok\n",
            },
        },
        CheckDefinition {
            id: "fixture.fixed-failure",
            required: true,
            kind: CheckKind::FileEquals {
                relative_path: "fixed.txt",
                expected: b"ok\n",
            },
        },
        CheckDefinition {
            id: "fixture.not-applicable",
            required: false,
            kind: CheckKind::NotApplicable {
                message: "fixture profile has no platform-specific check",
            },
        },
        CheckDefinition {
            id: "fixture.unavailable",
            required: true,
            kind: CheckKind::Unavailable {
                message: "dependency installation is outside this offline fixture profile",
            },
        },
        CheckDefinition {
            id: "fixture.timeout-probe",
            required: true,
            kind: CheckKind::TimeoutProbe,
        },
    ])
}

pub fn validate_relative_profile_path(path: &str) -> Result<(), ValidationError> {
    if path.is_empty() || path.len() > 128 || !path.is_ascii() {
        return Err(ValidationError::UnsafePath);
    }
    if path.contains('\\') || path.starts_with('/') || path.ends_with('/') {
        return Err(ValidationError::UnsafePath);
    }
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(ValidationError::UnsafePath);
    }
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        return Err(ValidationError::UnsafePath);
    }
    for component in candidate.components() {
        match component {
            Component::Normal(part) => {
                let name = part.to_string_lossy();
                if name.is_empty()
                    || name == "."
                    || name == ".."
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                {
                    return Err(ValidationError::UnsafePath);
                }
            }
            _ => return Err(ValidationError::UnsafePath),
        }
    }
    Ok(())
}

pub fn snapshot_identity(repository: &str, root: &Path) -> Result<SourceIdentity, ValidationError> {
    validate_repository_id(repository)?;
    let root = canonical_snapshot_root(root)?;
    let digest = hash_directory(&root)?;
    Ok(SourceIdentity {
        repository: repository.to_owned(),
        revision: ImmutableRevision::SnapshotSha256(hex(&digest)),
    })
}

fn canonical_snapshot_root(root: &Path) -> Result<PathBuf, ValidationError> {
    let metadata = fs::symlink_metadata(root).map_err(io_error)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(ValidationError::UnsafePath);
    }
    let canonical = fs::canonicalize(root).map_err(io_error)?;
    let canonical_metadata = fs::symlink_metadata(&canonical).map_err(io_error)?;
    if canonical_metadata.file_type().is_symlink() || !canonical_metadata.is_dir() {
        return Err(ValidationError::UnsafePath);
    }
    Ok(canonical)
}

fn hash_directory(root: &Path) -> Result<[u8; 32], ValidationError> {
    let mut files = Vec::new();
    let mut total = 0u64;
    let mut entries_seen = 0usize;
    collect_files(root, root, &mut files, &mut total, &mut entries_seen, 0)?;
    files.sort();
    if files.len() > MAX_SNAPSHOT_FILES {
        return Err(ValidationError::SnapshotLimit);
    }
    let mut total = 0u64;
    let mut hash = Sha256::new();
    hash.update(SNAPSHOT_DOMAIN);
    hash.update((files.len() as u64).to_be_bytes());
    for relative in files {
        validate_relative_profile_path(&relative.to_string_lossy())?;
        let path = root.join(&relative);
        let metadata = fs::symlink_metadata(&path).map_err(io_error)?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(ValidationError::UnsafePath);
        }
        total = total
            .checked_add(metadata.len())
            .ok_or(ValidationError::SnapshotLimit)?;
        if total > MAX_SNAPSHOT_BYTES {
            return Err(ValidationError::SnapshotLimit);
        }
        let mut file = fs::File::open(&path).map_err(io_error)?;
        let expected_len = metadata.len();
        let mut observed_len = 0u64;
        let relative_bytes = relative.to_string_lossy();
        hash.update((relative_bytes.len() as u64).to_be_bytes());
        hash.update(relative_bytes.as_bytes());
        hash.update(expected_len.to_be_bytes());
        let mut buffer = [0u8; 8192];
        loop {
            let count = file.read(&mut buffer).map_err(io_error)?;
            if count == 0 {
                break;
            }
            observed_len = observed_len
                .checked_add(count as u64)
                .ok_or(ValidationError::SnapshotLimit)?;
            if observed_len > expected_len {
                return Err(ValidationError::SnapshotChanged);
            }
            hash.update(&buffer[..count]);
        }
        if observed_len != expected_len {
            return Err(ValidationError::SnapshotChanged);
        }
    }
    Ok(hash.finalize().into())
}

fn collect_files(
    root: &Path,
    dir: &Path,
    files: &mut Vec<PathBuf>,
    total: &mut u64,
    entries_seen: &mut usize,
    depth: usize,
) -> Result<(), ValidationError> {
    if depth > 16 {
        return Err(ValidationError::SnapshotLimit);
    }
    let entries = fs::read_dir(dir).map_err(io_error)?;
    for entry in entries {
        *entries_seen = entries_seen
            .checked_add(1)
            .ok_or(ValidationError::SnapshotLimit)?;
        if *entries_seen > MAX_SNAPSHOT_ENTRIES {
            return Err(ValidationError::SnapshotLimit);
        }
        let entry = entry.map_err(io_error)?;
        let path = entry.path();
        let relative = path.strip_prefix(root).map_err(io_error)?.to_path_buf();
        validate_relative_profile_path(&relative.to_string_lossy())?;
        let metadata = fs::symlink_metadata(&path).map_err(io_error)?;
        if metadata.file_type().is_symlink() {
            return Err(ValidationError::UnsafePath);
        }
        if metadata.is_dir() {
            collect_files(root, &path, files, total, entries_seen, depth + 1)?;
        } else if metadata.is_file() {
            *total = total
                .checked_add(metadata.len())
                .ok_or(ValidationError::SnapshotLimit)?;
            if *total > MAX_SNAPSHOT_BYTES || files.len() >= MAX_SNAPSHOT_FILES {
                return Err(ValidationError::SnapshotLimit);
            }
            files.push(relative);
        } else {
            return Err(ValidationError::UnsafePath);
        }
    }
    Ok(())
}

fn validate_repository_id(repository: &str) -> Result<(), ValidationError> {
    if repository.is_empty()
        || repository.len() > 128
        || !repository
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
    {
        return Err(ValidationError::InvalidField("repository ID"));
    }
    Ok(())
}

fn validate_source(source: &SourceIdentity) -> Result<(), ValidationError> {
    validate_repository_id(&source.repository)?;
    match &source.revision {
        ImmutableRevision::GitCommit(value) if valid_hex(value, &[40, 64]) => Ok(()),
        ImmutableRevision::SnapshotSha256(value) if valid_hex(value, &[64]) => Ok(()),
        _ => Err(ValidationError::InvalidField("immutable source revision")),
    }
}

pub fn create_request(
    source: SourceIdentity,
    profile: ProfileIdentity,
) -> Result<ValidationRequest, ValidationError> {
    validate_source(&source)?;
    let checks = trusted_checks(&profile)?;
    let check_ids = checks.iter().map(|item| item.id.to_owned()).collect();
    let mut request = ValidationRequest {
        schema_version: SCHEMA_VERSION,
        request_id: String::new(),
        source,
        profile,
        check_ids,
    };
    request.request_id = request_digest(&request)?;
    Ok(request)
}

fn request_digest(request: &ValidationRequest) -> Result<String, ValidationError> {
    let mut copy = request.clone();
    copy.request_id.clear();
    let bytes =
        serde_json::to_vec(&copy).map_err(|e| ValidationError::InvalidReport(e.to_string()))?;
    Ok(hex(&Sha256::digest(bytes)))
}

pub fn run_request(
    request: &ValidationRequest,
    snapshot_root: &Path,
    executable: &Path,
) -> Result<ValidationResult, ValidationError> {
    if request.schema_version != SCHEMA_VERSION {
        return Err(ValidationError::UnsupportedSchema(request.schema_version));
    }
    validate_source(&request.source)?;
    let canonical_root = canonical_snapshot_root(snapshot_root)?;
    let expected_identity = snapshot_identity(&request.source.repository, &canonical_root)?;
    if expected_identity != request.source {
        return Err(ValidationError::InvalidField("snapshot identity"));
    }
    let expected_request_id = request_digest(request)?;
    if request.request_id != expected_request_id {
        return Err(ValidationError::InvalidField("request ID"));
    }
    let definitions = trusted_checks(&request.profile)?;
    let expected_ids: Vec<String> = definitions.iter().map(|d| d.id.to_owned()).collect();
    if request.check_ids != expected_ids {
        let supplied: BTreeSet<_> = request.check_ids.iter().cloned().collect();
        let expected: BTreeSet<_> = expected_ids.iter().cloned().collect();
        if let Some(duplicate) = first_duplicate(&request.check_ids) {
            return Err(ValidationError::DuplicateCheckId(duplicate));
        }
        if let Some(unknown) = supplied.difference(&expected).next() {
            return Err(ValidationError::UnknownCheckId(unknown.clone()));
        }
        return Err(ValidationError::MissingRequiredCheck(
            "profile check set must be complete and ordered".into(),
        ));
    }
    let mut checks = Vec::with_capacity(definitions.len());
    for definition in &definitions {
        let outcome = run_check(definition, &canonical_root, executable)?;
        checks.push(CheckResult {
            check_id: definition.id.to_owned(),
            required: definition.required,
            outcome,
        });
    }
    let after = snapshot_identity(&request.source.repository, &canonical_root)?;
    if after != request.source {
        return Err(ValidationError::SnapshotChanged);
    }
    let result = ValidationResult {
        schema_version: SCHEMA_VERSION,
        request_id: request.request_id.clone(),
        source: request.source.clone(),
        profile: request.profile.clone(),
        checks,
    };
    validate_result(&result)?;
    Ok(result)
}

fn run_check(
    definition: &CheckDefinition,
    root: &Path,
    executable: &Path,
) -> Result<CheckOutcome, ValidationError> {
    let started = Instant::now();
    let (status, exit_status, message) = match definition.kind {
        CheckKind::FileEquals {
            relative_path,
            expected,
        } => {
            validate_relative_profile_path(relative_path)?;
            let path = root.join(relative_path);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                    return Err(ValidationError::UnsafePath);
                }
                Ok(metadata) if metadata.len() > 4096 => (
                    CheckStatus::Failed,
                    Some(1),
                    "fixture check input exceeded 4096 bytes",
                ),
                Ok(_) => {
                    let mut file = fs::File::open(&path).map_err(io_error)?;
                    let mut bytes = Vec::with_capacity(4097);
                    file.by_ref()
                        .take(4097)
                        .read_to_end(&mut bytes)
                        .map_err(io_error)?;
                    if bytes.len() > 4096 {
                        (
                            CheckStatus::Failed,
                            Some(1),
                            "fixture check input exceeded 4096 bytes",
                        )
                    } else if bytes == expected {
                        (
                            CheckStatus::Passed,
                            Some(0),
                            "fixture check matched expected bytes",
                        )
                    } else {
                        (
                            CheckStatus::Failed,
                            Some(1),
                            "fixture check did not match expected bytes",
                        )
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
                    CheckStatus::Failed,
                    Some(1),
                    "fixture check input is missing",
                ),
                Err(error) => return Err(io_error(error)),
            }
        }
        CheckKind::NotApplicable { message } => (CheckStatus::NotApplicable, None, message),
        CheckKind::Unavailable { message } => (CheckStatus::Unavailable, None, message),
        CheckKind::TimeoutProbe => match run_fixed_delay_probe(executable, CHECK_TIMEOUT_MS)? {
            ProbeOutcome::TimedOut => (
                CheckStatus::TimedOut,
                None,
                "fixed local timeout probe exceeded its runtime budget",
            ),
            ProbeOutcome::Exited(code) if code == 0 => (
                CheckStatus::Passed,
                Some(0),
                "fixed local timeout probe completed",
            ),
            ProbeOutcome::Exited(_) => (
                CheckStatus::Failed,
                Some(1),
                "fixed local timeout probe failed",
            ),
        },
    };
    Ok(CheckOutcome {
        status,
        exit_status,
        elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
        evidence: Evidence::new(message),
    })
}

enum ProbeOutcome {
    TimedOut,
    Exited(i32),
}

fn run_fixed_delay_probe(
    executable: &Path,
    timeout_ms: u64,
) -> Result<ProbeOutcome, ValidationError> {
    let mut child = Command::new(executable)
        .arg("__internal-delay-probe")
        .arg(DELAY_PROBE_MS.to_string())
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(io_error)?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(io_error)? {
            return Ok(ProbeOutcome::Exited(status.code().unwrap_or(1)));
        }
        if started.elapsed() >= Duration::from_millis(timeout_ms) {
            child.kill().map_err(io_error)?;
            let _ = child.wait().map_err(io_error)?;
            return Ok(ProbeOutcome::TimedOut);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

impl Evidence {
    fn new(message: &str) -> Self {
        let bytes = message.as_bytes();
        let truncated = bytes.len() > MAX_EVIDENCE_BYTES;
        let output =
            String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_EVIDENCE_BYTES)]).into_owned();
        Self {
            output_sha256: hex(&Sha256::digest(bytes)),
            output: output.clone(),
            original_bytes: bytes.len() as u64,
            truncated,
            redacted: true,
        }
    }
}

pub fn validate_result(result: &ValidationResult) -> Result<(), ValidationError> {
    if result.schema_version != SCHEMA_VERSION {
        return Err(ValidationError::UnsupportedSchema(result.schema_version));
    }
    validate_source(&result.source)?;
    trusted_checks(&result.profile)?;
    let expected_request = create_request(result.source.clone(), result.profile.clone())?;
    if result.request_id != expected_request.request_id {
        return Err(ValidationError::InvalidField("request ID"));
    }
    if let Some(duplicate) = first_duplicate(
        &result
            .checks
            .iter()
            .map(|c| c.check_id.clone())
            .collect::<Vec<_>>(),
    ) {
        return Err(ValidationError::DuplicateCheckId(duplicate));
    }
    let defs: BTreeMap<_, _> = trusted_checks(&result.profile)?
        .into_iter()
        .map(|d| (d.id, d))
        .collect();
    for check in &result.checks {
        let Some(definition) = defs.get(check.check_id.as_str()) else {
            return Err(ValidationError::UnknownCheckId(check.check_id.clone()));
        };
        if check.required != definition.required {
            return Err(ValidationError::InvalidOutcome(check.check_id.clone()));
        }
        validate_outcome(&check.check_id, &check.outcome)?;
    }
    Ok(())
}

fn validate_outcome(check_id: &str, outcome: &CheckOutcome) -> Result<(), ValidationError> {
    let exit_valid = match outcome.status {
        CheckStatus::Passed => outcome.exit_status == Some(0),
        CheckStatus::Failed => outcome.exit_status.is_some_and(|code| code != 0),
        CheckStatus::TimedOut => {
            outcome.exit_status.is_none() && outcome.elapsed_ms >= CHECK_TIMEOUT_MS
        }
        CheckStatus::Skipped | CheckStatus::NotApplicable | CheckStatus::Unavailable => {
            outcome.exit_status.is_none()
        }
    };
    let evidence = &outcome.evidence;
    let evidence_valid = evidence.output.len() <= MAX_EVIDENCE_BYTES
        && evidence.redacted
        && valid_hex(&evidence.output_sha256, &[64])
        && evidence.original_bytes >= evidence.output.len() as u64
        && evidence.truncated == (evidence.original_bytes > evidence.output.len() as u64)
        && (evidence.truncated
            || hex(&Sha256::digest(evidence.output.as_bytes())) == evidence.output_sha256)
        && !evidence.output.contains('\0');
    if !exit_valid || !evidence_valid || outcome.elapsed_ms > 10_000 {
        return Err(ValidationError::InvalidOutcome(check_id.to_owned()));
    }
    Ok(())
}

pub fn compare(
    baseline: &ValidationResult,
    post: &ValidationResult,
) -> Result<ComparisonReport, ValidationError> {
    validate_result(baseline)?;
    if baseline.profile != post.profile {
        return Err(ValidationError::IncompatibleProfile);
    }
    if baseline.source.repository != post.source.repository {
        return Err(ValidationError::IncompatibleRepository);
    }
    if revision_kind(&baseline.source.revision) != revision_kind(&post.source.revision) {
        return Err(ValidationError::IncompatibleSnapshotKinds);
    }
    validate_result(post)?;
    let definitions = trusted_checks(&baseline.profile)?;
    let baseline_checks: BTreeMap<_, _> = baseline
        .checks
        .iter()
        .map(|c| (c.check_id.as_str(), c))
        .collect();
    let post_checks: BTreeMap<_, _> = post
        .checks
        .iter()
        .map(|c| (c.check_id.as_str(), c))
        .collect();
    let mut items = Vec::with_capacity(definitions.len());
    for definition in definitions {
        let before = baseline_checks.get(definition.id).map(|c| c.outcome.status);
        let after = post_checks.get(definition.id).map(|c| c.outcome.status);
        let classification = classify(before, after, definition.required);
        items.push(ComparisonItem {
            check_id: definition.id.to_owned(),
            required: definition.required,
            baseline: before,
            post_change: after,
            classification,
        });
    }
    let mut summary = ComparisonSummary {
        unchanged_pass: 0,
        pre_existing_failure: 0,
        newly_introduced_regression: 0,
        fixed_failure: 0,
        missing_evidence: 0,
        unavailable_evidence: 0,
        not_applicable: 0,
        required_gate_clear: true,
    };
    for item in &items {
        match item.classification {
            Classification::UnchangedPass => summary.unchanged_pass += 1,
            Classification::PreExistingFailure => summary.pre_existing_failure += 1,
            Classification::NewlyIntroducedRegression => summary.newly_introduced_regression += 1,
            Classification::FixedFailure => summary.fixed_failure += 1,
            Classification::MissingEvidence => summary.missing_evidence += 1,
            Classification::UnavailableEvidence => summary.unavailable_evidence += 1,
            Classification::NotApplicable => summary.not_applicable += 1,
        }
        if item.required
            && !matches!(
                item.classification,
                Classification::UnchangedPass | Classification::FixedFailure
            )
        {
            summary.required_gate_clear = false;
        }
    }
    Ok(ComparisonReport {
        schema_version: SCHEMA_VERSION,
        baseline_source: baseline.source.clone(),
        post_change_source: post.source.clone(),
        profile: baseline.profile.clone(),
        items,
        summary,
    })
}

fn classify(
    before: Option<CheckStatus>,
    after: Option<CheckStatus>,
    required: bool,
) -> Classification {
    if before == Some(CheckStatus::Unavailable) || after == Some(CheckStatus::Unavailable) {
        return Classification::UnavailableEvidence;
    }
    if before.is_none()
        || after.is_none()
        || before == Some(CheckStatus::Skipped)
        || after == Some(CheckStatus::Skipped)
    {
        return Classification::MissingEvidence;
    }
    if before == Some(CheckStatus::NotApplicable)
        && after == Some(CheckStatus::NotApplicable)
        && !required
    {
        return Classification::NotApplicable;
    }
    if before == Some(CheckStatus::NotApplicable) || after == Some(CheckStatus::NotApplicable) {
        return Classification::MissingEvidence;
    }
    if before == Some(CheckStatus::Passed) && after == Some(CheckStatus::Passed) {
        return Classification::UnchangedPass;
    }
    if before == Some(CheckStatus::Passed) {
        return Classification::NewlyIntroducedRegression;
    }
    if after == Some(CheckStatus::Passed) {
        return Classification::FixedFailure;
    }
    Classification::PreExistingFailure
}

fn revision_kind(revision: &ImmutableRevision) -> &'static str {
    match revision {
        ImmutableRevision::GitCommit(_) => "git_commit",
        ImmutableRevision::SnapshotSha256(_) => "snapshot_sha256",
    }
}

/// Parse and structurally validate untrusted JSON. `request_id` is an unkeyed
/// content binding; this function does not authenticate who produced a report.
pub fn parse_result(bytes: &[u8]) -> Result<ValidationResult, ValidationError> {
    if bytes.len() as u64 > MAX_REPORT_BYTES {
        return Err(ValidationError::InvalidReport(
            "report exceeds 256 KiB".into(),
        ));
    }
    let result: ValidationResult =
        serde_json::from_slice(bytes).map_err(|e| ValidationError::InvalidReport(e.to_string()))?;
    validate_result(&result)?;
    Ok(result)
}

fn first_duplicate(values: &[String]) -> Option<String> {
    let mut found = BTreeSet::new();
    values
        .iter()
        .find(|value| !found.insert((*value).clone()))
        .cloned()
}

fn valid_hex(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len()) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn hex(bytes: &[u8]) -> String {
    const TABLE: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        result.push(TABLE[(byte >> 4) as usize] as char);
        result.push(TABLE[(byte & 0x0f) as usize] as char);
    }
    result
}

fn io_error(error: impl std::fmt::Display) -> ValidationError {
    ValidationError::Io(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(revision: &str, checks: Vec<CheckResult>) -> ValidationResult {
        let source = SourceIdentity {
            repository: "fixture/demo".into(),
            revision: ImmutableRevision::SnapshotSha256(revision.into()),
        };
        let profile = fixture_profile();
        let request = create_request(source.clone(), profile.clone()).unwrap();
        ValidationResult {
            schema_version: SCHEMA_VERSION,
            request_id: request.request_id,
            source,
            profile,
            checks,
        }
    }

    fn temp_dir(label: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "validation-prototype-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    fn check(
        id: &str,
        required: bool,
        status: CheckStatus,
        exit_status: Option<i32>,
    ) -> CheckResult {
        CheckResult {
            check_id: id.into(),
            required,
            outcome: CheckOutcome {
                status,
                exit_status,
                elapsed_ms: if status == CheckStatus::TimedOut {
                    CHECK_TIMEOUT_MS
                } else {
                    1
                },
                evidence: Evidence::new("fixed safe evidence"),
            },
        }
    }

    #[test]
    fn rejects_path_escapes_and_command_syntax() {
        for path in [
            "../secret",
            "/etc/passwd",
            "a/../../b",
            "x; touch PWNED",
            "a//b",
        ] {
            assert_eq!(
                validate_relative_profile_path(path),
                Err(ValidationError::UnsafePath)
            );
        }
        assert!(validate_relative_profile_path("src/test-fixture.txt").is_ok());
    }

    #[test]
    fn rejects_duplicate_check_ids_and_unbounded_or_unredacted_evidence() {
        let mut duplicate = result(
            "b".repeat(64).as_str(),
            vec![
                check("fixture.unchanged-pass", true, CheckStatus::Passed, Some(0)),
                check("fixture.unchanged-pass", true, CheckStatus::Passed, Some(0)),
            ],
        );
        assert!(matches!(
            validate_result(&duplicate),
            Err(ValidationError::DuplicateCheckId(_))
        ));

        duplicate.checks.truncate(1);
        duplicate.checks[0].outcome.evidence.output = "x".repeat(MAX_EVIDENCE_BYTES + 1);
        duplicate.checks[0].outcome.evidence.output_sha256 = hex(&Sha256::digest(
            duplicate.checks[0].outcome.evidence.output.as_bytes(),
        ));
        duplicate.checks[0].outcome.evidence.original_bytes = (MAX_EVIDENCE_BYTES + 1) as u64;
        duplicate.checks[0].outcome.evidence.truncated = true;
        assert!(matches!(
            validate_result(&duplicate),
            Err(ValidationError::InvalidOutcome(_))
        ));

        duplicate.checks[0].outcome.evidence = Evidence::new("safe");
        duplicate.checks[0].outcome.evidence.redacted = false;
        assert!(matches!(
            validate_result(&duplicate),
            Err(ValidationError::InvalidOutcome(_))
        ));
    }

    #[test]
    fn rejects_malformed_and_unsupported_reports() {
        assert!(parse_result(b"{not-json").is_err());
        let valid = result("b".repeat(64).as_str(), vec![]);
        let mut value = serde_json::to_value(valid).unwrap();
        value["schema_version"] = serde_json::json!(99);
        assert!(matches!(
            parse_result(value.to_string().as_bytes()),
            Err(ValidationError::UnsupportedSchema(99))
        ));
        value["schema_version"] = serde_json::json!(SCHEMA_VERSION);
        value["extra"] = serde_json::json!("field");
        assert!(parse_result(value.to_string().as_bytes()).is_err());

        let mut stale = serde_json::to_value(result("b".repeat(64).as_str(), vec![])).unwrap();
        stale["request_id"] = serde_json::json!("c".repeat(64));
        assert!(matches!(
            parse_result(stale.to_string().as_bytes()),
            Err(ValidationError::InvalidField("request ID"))
        ));
    }

    #[test]
    fn binds_result_request_id_to_source_and_profile_contract() {
        let mut baseline = result("b".repeat(64).as_str(), vec![]);
        let post = result("c".repeat(64).as_str(), vec![]);
        assert!(validate_result(&baseline).is_ok());
        baseline.request_id = post.request_id;
        assert_eq!(
            validate_result(&baseline),
            Err(ValidationError::InvalidField("request ID"))
        );
    }

    #[test]
    fn length_framed_tree_hash_rejects_old_separator_collision() {
        let single = temp_dir("single");
        let split = temp_dir("split");
        fs::write(single.join("a"), b"X\0b\0Y").unwrap();
        fs::write(split.join("a"), b"X").unwrap();
        fs::write(split.join("b"), b"Y").unwrap();

        assert_ne!(
            hash_directory(&single).unwrap(),
            hash_directory(&split).unwrap()
        );

        fs::remove_dir_all(single).unwrap();
        fs::remove_dir_all(split).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_symlinked_snapshot_root_before_canonicalizing_it() {
        use std::os::unix::fs::symlink;

        let parent = temp_dir("root-symlink");
        let target = parent.join("target");
        let alias = parent.join("alias");
        fs::create_dir(&target).unwrap();
        symlink(&target, &alias).unwrap();

        assert_eq!(
            snapshot_identity("fixture/demo", &alias),
            Err(ValidationError::UnsafePath)
        );

        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn rejects_incompatible_profile_repository_and_snapshot_kind() {
        let before = result("b".repeat(64).as_str(), vec![]);
        let mut after = result("c".repeat(64).as_str(), vec![]);
        after.profile.toolchain_id = "rustc-other".into();
        assert_eq!(
            compare(&before, &after),
            Err(ValidationError::IncompatibleProfile)
        );

        after = result("c".repeat(64).as_str(), vec![]);
        after.source.repository = "other/repo".into();
        assert_eq!(
            compare(&before, &after),
            Err(ValidationError::IncompatibleRepository)
        );

        after = result("c".repeat(64).as_str(), vec![]);
        after.source.revision = ImmutableRevision::GitCommit("d".repeat(40));
        assert_eq!(
            compare(&before, &after),
            Err(ValidationError::IncompatibleSnapshotKinds)
        );
    }

    #[test]
    fn skipped_or_missing_required_evidence_never_counts_as_green() {
        let before = result(
            "b".repeat(64).as_str(),
            vec![check(
                "fixture.unchanged-pass",
                true,
                CheckStatus::Passed,
                Some(0),
            )],
        );
        let after = result(
            "c".repeat(64).as_str(),
            vec![check(
                "fixture.unchanged-pass",
                true,
                CheckStatus::Skipped,
                None,
            )],
        );
        let report = compare(&before, &after).unwrap();
        assert_eq!(
            report.items[0].classification,
            Classification::MissingEvidence
        );
        assert!(!report.summary.required_gate_clear);
        let missing = result("c".repeat(64).as_str(), vec![]);
        assert_eq!(
            compare(&before, &missing).unwrap().items[0].classification,
            Classification::MissingEvidence
        );
    }

    #[test]
    fn comparison_is_deterministic_and_timeout_is_a_nonpass_failure() {
        let before = result(
            "b".repeat(64).as_str(),
            vec![check(
                "fixture.timeout-probe",
                true,
                CheckStatus::TimedOut,
                None,
            )],
        );
        let after = result(
            "c".repeat(64).as_str(),
            vec![check(
                "fixture.timeout-probe",
                true,
                CheckStatus::TimedOut,
                None,
            )],
        );
        let first = compare(&before, &after).unwrap();
        let second = compare(&before, &after).unwrap();
        assert_eq!(first, second);
        assert_eq!(
            first
                .items
                .iter()
                .find(|i| i.check_id == "fixture.timeout-probe")
                .unwrap()
                .classification,
            Classification::PreExistingFailure
        );
        assert!(!first.summary.required_gate_clear);
    }
}
