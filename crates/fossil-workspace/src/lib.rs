//! Restricted repository preparation for the Phase 2C-A pilot.
//!
//! This crate has no Docker dependency. It accepts only an operator allowlist,
//! disables Git helpers and hooks, and routes HTTPS Git traffic through a
//! short-lived CONNECT proxy that permits one hostname and public IPs only.
//! The caller remains responsible for persisting the resolved commit and
//! workspace identity before checkout, and for delaying cleanup until the
//! durable supervisor lifecycle permits it.

use fossil_core::queue::{PublishMode, SoyuzRunRequest, TaskMode};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::fs::OpenOptions;
use std::io;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
#[cfg(any(test, feature = "test-support"))]
use std::process::Command as StdCommand;
use std::process::Stdio;
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, lookup_host};
use tokio::process::{Child, Command};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;
use url::Url;
use uuid::Uuid;

pub const TESTACODA_REPOSITORY_URL: &str = "https://github.com/CyanAutomation/testacoda";
pub const PILOT_REPOSITORY_URL: &str = TESTACODA_REPOSITORY_URL;
pub const TESTACODA_TASK_PROMPT: &str = "Edit README.md only. On the existing line beginning `These source counts are estimates.`, replace the plain `docs/metrics.md` reference with `[docs/metrics.md](docs/metrics.md)`. Preserve every other byte and do not edit any other file.";
pub const TESTACODA_API_TASK_PROMPT: &str = "Edit README.md only. Replace `See docs/api.md for response details.` with `See [docs/api.md](docs/api.md) for response details.` on the existing line. Preserve every other byte and do not edit any other file.";
pub const TESTACODA_PORTFOLIO_TASK_PROMPT: &str = "Edit README.md only. In the Portfolio backup section, replace the plain `portfolio-backup/index.html` reference at the start of its existing sentence with `[portfolio-backup/index.html](portfolio-backup/index.html)`. Preserve every other byte and do not edit any other file.";
pub const TESTACODA_PORTFOLIO_OLD_LINE: &str = "portfolio-backup/index.html is a single-file, self-contained portfolio fallback. It can show the repo list directly from GitHub and can read maturity metrics from Testacoda after setting window.TESTACODA_API_BASE to the deployed Worker URL. It is a fallback recreation, not a byte-for-byte copy of the published Sites source: the Sites source archive could not be downloaded in the current workspace.";
pub const TESTACODA_PORTFOLIO_NEW_LINE: &str = "[portfolio-backup/index.html](portfolio-backup/index.html) is a single-file, self-contained portfolio fallback. It can show the repo list directly from GitHub and can read maturity metrics from Testacoda after setting window.TESTACODA_API_BASE to the deployed Worker URL. It is a fallback recreation, not a byte-for-byte copy of the published Sites source: the Sites source archive could not be downloaded in the current workspace.";
pub const TESTACODA_API_BASE: &str = "73f90159a622b17eb73bc726165d25c79d41ff5f";
pub const TESTACODA_API_README_BLOB: &str = "19ec99b3f1ca1a9459baaa2df60934e09e850f62";
/// Upper bound for the separately enabled, fixed Testacoda PR profile.
pub const TESTACODA_PR_MAX_DIFF_BYTES: u64 = 8_192;

/// Queue data cannot widen the operator-owned PR profile or supply validation commands.
pub fn testacoda_pr_request_matches(request: &SoyuzRunRequest) -> bool {
    TestacodaPrPolicy::MetricsV1.matches(request)
}

pub fn testacoda_pr_v2_request_matches(request: &SoyuzRunRequest) -> bool {
    TestacodaPrPolicy::ApiV2.matches(request)
}

/// Release owned policies. A launch retains its selected version on recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestacodaPrPolicy {
    MetricsV1,
    ApiV2,
    /// API link task with a separately approved run and Git objects.
    ApiV3,
    /// Portfolio backup link with a separately approved run and Git objects.
    PortfolioV4,
}

impl TestacodaPrPolicy {
    pub fn version(self) -> &'static str {
        match self {
            Self::MetricsV1 => "testacoda-pr-v1",
            Self::ApiV2 => "testacoda-pr-v2",
            Self::ApiV3 => "testacoda-pr-v3",
            Self::PortfolioV4 => "testacoda-pr-v4",
        }
    }

    pub fn prompt(self) -> &'static str {
        match self {
            Self::MetricsV1 => TESTACODA_TASK_PROMPT,
            Self::ApiV2 | Self::ApiV3 => TESTACODA_API_TASK_PROMPT,
            Self::PortfolioV4 => TESTACODA_PORTFOLIO_TASK_PROMPT,
        }
    }

    fn lines(self) -> (&'static str, &'static str) {
        match self {
            Self::MetricsV1 => (TESTACODA_README_OLD_LINE, TESTACODA_README_NEW_LINE),
            Self::ApiV2 | Self::ApiV3 => (
                "See docs/api.md for response details.",
                "See [docs/api.md](docs/api.md) for response details.",
            ),
            Self::PortfolioV4 => (TESTACODA_PORTFOLIO_OLD_LINE, TESTACODA_PORTFOLIO_NEW_LINE),
        }
    }

    pub fn matches(self, request: &SoyuzRunRequest) -> bool {
        request.repo_url.as_str() == TESTACODA_REPOSITORY_URL
            && request.git_ref == "main"
            && request.task_mode == TaskMode::Patch
            && request.publish_mode == PublishMode::Pr
            && request.task_prompt.as_deref() == Some(self.prompt())
            && request
                .changed_files_allowlist
                .as_deref()
                .is_some_and(|paths| paths.len() == 1 && paths[0] == "README.md")
            && request.allowlist.is_none()
            && request.validation_commands.is_none()
            && request.validation.is_none()
            && request.auto_lint_cleanup.is_none()
            && request
                .max_diff_bytes
                .is_some_and(|limit| limit > 0 && limit <= TESTACODA_PR_MAX_DIFF_BYTES)
    }
}

fn replace_exact_line(base: &str, old: &str, new: &str) -> Result<String, WorkspaceError> {
    let mut matches = base.match_indices(old);
    let Some((offset, _)) = matches.next() else {
        return Err(WorkspaceError::UnsupportedWorkspaceChange);
    };
    let before = &base[..offset];
    let after = &base[offset + old.len()..];
    if matches.next().is_some()
        || base.contains(new)
        || !(before.is_empty() || before.ends_with('\n'))
        || !(after.is_empty() || after.starts_with('\n') || after.starts_with("\r\n"))
    {
        return Err(WorkspaceError::UnsupportedWorkspaceChange);
    }
    Ok(base.replacen(old, new, 1))
}

pub const TESTACODA_README_OLD_LINE: &str =
    "These source counts are estimates. See docs/metrics.md for the scan limits and methodology.";
pub const TESTACODA_README_NEW_LINE: &str = "These source counts are estimates. See [docs/metrics.md](docs/metrics.md) for the scan limits and methodology.";
#[cfg(feature = "test-support")]
pub const TEST_PI_FIXTURE_REPOSITORY_URL: &str = "https://github.com/CyanAutomation/rusty-fossil";
#[cfg(feature = "test-support")]
pub const TEST_PI_FIXTURE_COMMIT: &str = "13af0760607eb9a898ea4951515df3c10b93d138";
#[cfg(feature = "test-support")]
pub const TEST_PI_FIXTURE_TASK_PROMPT: &str = "Read README.md and use the write tool once to replace its entire contents with exactly: # Pi fixture\n\nChanged by the real Pi tool call.\n . Do not change any other file.";
#[cfg(feature = "test-support")]
pub const TEST_PI_FIXTURE_BASE_README: &[u8] = b"# Pi fixture\n\nOriginal text.\n";
#[cfg(feature = "test-support")]
pub const TEST_PI_FIXTURE_EXPECTED_README: &[u8] =
    b"# Pi fixture\n\nChanged by the real Pi tool call.\n";
#[cfg(feature = "test-support")]
pub const TESTACODA_FIXTURE_REPOSITORY_URL: &str = TESTACODA_REPOSITORY_URL;
pub const MAX_TASK_PROMPT_BYTES: usize = 32 * 1024;

const GIT_OPERATION_TIMEOUT: Duration = Duration::from_secs(180);
const CHILD_REAP_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PROXY_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PROXY_HEADER_BYTES: usize = 8 * 1024;
const MAX_PROXY_CONNECTIONS: usize = 16;
const MAX_GIT_STDOUT_BYTES: usize = 64 * 1024;
const MAX_GIT_TREE_BYTES: usize = 16 * 1024 * 1024;
const MAX_WORKSPACE_FILES: usize = 10_000;
const MAX_WORKSPACE_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_WORKSPACE_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_GIT_TRANSFER_BYTES_PER_DIRECTION: usize = 128 * 1024 * 1024;
pub const PI_WORKER_UID: u32 = 65_532;

#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error("workspace root must be an existing private absolute directory")]
    InvalidWorkspaceRoot,
    #[error("workspace root permissions expose repository contents")]
    UnsafeWorkspaceRootPermissions,
    #[error("workspace ownership does not match the Rusty Fossil service")]
    WorkspaceOwnershipConflict,
    #[error("repository is not in the trusted allowlist")]
    RepositoryNotApproved,
    #[error("task mode is not supported by repository preparation")]
    TaskModeNotAllowed,
    #[error("repository preparation requires publishMode none")]
    PublishModeNotAllowed,
    #[error("repository preparation requires a task prompt")]
    MissingTaskPrompt,
    #[error("Git reference is invalid or unsupported")]
    InvalidGitReference,
    #[error("resolved Git commit is invalid")]
    InvalidCommit,
    #[error("workspace identity is invalid")]
    InvalidWorkspaceIdentity,
    #[error("workspace identity already exists with a different checkout")]
    WorkspaceIdentityConflict,
    #[error("workspace cleanup target is not a safe direct child")]
    UnsafeCleanupTarget,
    #[error("repository tree contains symlinks, submodules, or unsafe paths")]
    UnsafeRepositoryTree,
    #[error("repository exceeds file-count, file-size, or checkout-size limits")]
    RepositoryTooLarge,
    #[error("authorized Git reference changed before checkout")]
    ReferenceChanged,
    #[error("workspace HEAD changed from the pinned base commit")]
    WorkspaceHeadChanged,
    #[error("workspace contains an unsupported Git change")]
    UnsupportedWorkspaceChange,
    #[error("restricted Git transport refused the destination")]
    GitEgressDenied,
    #[error("Git operation failed")]
    GitFailed,
    #[error("Git operation exceeded its time limit")]
    GitTimedOut,
    #[error("Git output exceeded its bound")]
    GitOutputTooLarge,
    #[error("Git output was not valid UTF-8")]
    InvalidGitOutput,
    #[error("workspace filesystem operation failed")]
    Io(#[from] io::Error),
}

/// An opaque, path-safe identifier persisted with the durable launch row.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkspaceIdentity(String);

impl WorkspaceIdentity {
    pub fn new() -> Self {
        Self(format!("wsp_{}", Uuid::new_v4()))
    }

    pub fn parse(value: &str) -> Result<Self, WorkspaceError> {
        let Some(uuid) = value.strip_prefix("wsp_") else {
            return Err(WorkspaceError::InvalidWorkspaceIdentity);
        };
        let parsed = Uuid::parse_str(uuid).map_err(|_| WorkspaceError::InvalidWorkspaceIdentity)?;
        if parsed.to_string() != uuid {
            return Err(WorkspaceError::InvalidWorkspaceIdentity);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for WorkspaceIdentity {
    fn default() -> Self {
        Self::new()
    }
}

/// A request authorized by the trusted repository allowlist and Soyuz fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedRepository {
    repository_url: Url,
    authorized_git_ref: String,
    fetch_ref: String,
}

impl AuthorizedRepository {
    pub fn repository_url(&self) -> &str {
        self.repository_url.as_str()
    }

    pub fn authorized_git_ref(&self) -> &str {
        &self.authorized_git_ref
    }

    pub fn fetch_ref(&self) -> &str {
        &self.fetch_ref
    }
}

/// The exact repository, canonical branch ref, and commit resolved from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRepository {
    approved: AuthorizedRepository,
    resolved_commit: String,
}

impl ResolvedRepository {
    pub fn repository_url(&self) -> &str {
        self.approved.repository_url()
    }

    pub fn authorized_git_ref(&self) -> &str {
        self.approved.authorized_git_ref()
    }

    pub fn resolved_commit(&self) -> &str {
        &self.resolved_commit
    }
}

/// A successful checkout. `path` is a trusted host-side value and must never
/// be serialized into Docker labels, task input, or public diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedWorkspace {
    identity: WorkspaceIdentity,
    path: PathBuf,
    repository_url: String,
    authorized_git_ref: String,
    resolved_commit: String,
}

/// Identity of an immutable staged task-prompt payload. The path is derived
/// from the workspace identity and never comes from the run request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptPayload {
    pub path: PathBuf,
    pub sha256: String,
    pub byte_count: usize,
}

/// Bounded metadata from the trusted Git diff between a prepared workspace's
/// pinned base commit and its actual resulting worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceChange {
    pub path: String,
    pub status: char,
    pub old_mode: String,
    pub new_mode: String,
    pub old_blob_sha: String,
    pub new_blob_sha: String,
    pub old_size: u64,
    pub new_size: u64,
}

impl PreparedWorkspace {
    pub fn identity(&self) -> &WorkspaceIdentity {
        &self.identity
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn repository_url(&self) -> &str {
        &self.repository_url
    }

    pub fn authorized_git_ref(&self) -> &str {
        &self.authorized_git_ref
    }

    pub fn resolved_commit(&self) -> &str {
        &self.resolved_commit
    }
}

/// Trusted repository allowlist and isolated workspace root.
#[derive(Debug, Clone)]
pub struct RepositoryPolicy {
    workspace_root: PathBuf,
    allowed_repositories: HashSet<String>,
}

impl RepositoryPolicy {
    /// Create the fixed Testacoda pilot policy.
    pub fn pilot(workspace_root: impl AsRef<Path>) -> Result<Self, WorkspaceError> {
        Self::new(workspace_root, [TESTACODA_REPOSITORY_URL])
    }

    /// Create a policy from operator-owned exact HTTPS repository URLs.
    pub fn new<I, S>(
        workspace_root: impl AsRef<Path>,
        allowed_repositories: I,
    ) -> Result<Self, WorkspaceError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let requested_root = workspace_root.as_ref();
        if !requested_root.is_absolute()
            || fs::symlink_metadata(requested_root)
                .map(|metadata| metadata.file_type().is_symlink() || !metadata.is_dir())
                .unwrap_or(true)
        {
            return Err(WorkspaceError::InvalidWorkspaceRoot);
        }
        let workspace_root =
            fs::canonicalize(requested_root).map_err(|_| WorkspaceError::InvalidWorkspaceRoot)?;
        if workspace_root.to_string_lossy().contains(':')
            || path_exists_no_follow(&workspace_root.join(".git"))?
        {
            return Err(WorkspaceError::InvalidWorkspaceRoot);
        }
        ensure_private_directory(&workspace_root)?;

        let mut allowed = HashSet::new();
        for repository in allowed_repositories {
            let repository = repository.as_ref();
            validate_repository_url(repository)?;
            allowed.insert(repository.to_owned());
        }
        if allowed.is_empty() {
            return Err(WorkspaceError::RepositoryNotApproved);
        }
        Ok(Self {
            workspace_root,
            allowed_repositories: allowed,
        })
    }

    /// Validate the canonical request before performing any Git network call.
    /// The task prompt is checked for presence only; it is never copied here.
    pub fn authorize_request(
        &self,
        request: &SoyuzRunRequest,
    ) -> Result<AuthorizedRepository, WorkspaceError> {
        if request.task_mode != TaskMode::Patch {
            return Err(WorkspaceError::TaskModeNotAllowed);
        }
        if request.publish_mode != PublishMode::None {
            return Err(WorkspaceError::PublishModeNotAllowed);
        }
        if request
            .task_prompt
            .as_deref()
            .is_none_or(|prompt| prompt.trim().is_empty())
        {
            return Err(WorkspaceError::MissingTaskPrompt);
        }
        self.authorize_repository(request.repo_url.as_str(), &request.git_ref)
    }

    /// Reconstruct a persisted repository identity during supervisor recovery.
    /// `prepare_checkout` still re-fetches the exact ref and fails if its commit
    /// no longer matches the persisted commit.
    pub fn restore_for_request(
        &self,
        request: &SoyuzRunRequest,
        repository_url: &str,
        authorized_git_ref: &str,
        resolved_commit: &str,
    ) -> Result<ResolvedRepository, WorkspaceError> {
        let approved = self.authorize_request(request)?;
        if approved.repository_url() != repository_url
            || approved.authorized_git_ref() != authorized_git_ref
        {
            return Err(WorkspaceError::RepositoryNotApproved);
        }
        validate_commit(resolved_commit)?;
        Ok(ResolvedRepository {
            approved,
            resolved_commit: resolved_commit.to_owned(),
        })
    }

    /// Resolve a Soyuz-authorized branch through a short-lived, restricted
    /// CONNECT proxy. Only the repository's exact hostname can be dialed.
    pub async fn resolve_ref(
        &self,
        approved: AuthorizedRepository,
    ) -> Result<ResolvedRepository, WorkspaceError> {
        let verified =
            self.authorize_repository(approved.repository_url(), approved.authorized_git_ref())?;
        if verified != approved {
            return Err(WorkspaceError::RepositoryNotApproved);
        }
        let host = approved
            .repository_url
            .host_str()
            .ok_or(WorkspaceError::RepositoryNotApproved)?
            .to_ascii_lowercase();
        let proxy = GitConnectProxy::start(host).await?;
        let args = [
            "ls-remote".to_owned(),
            "--refs".to_owned(),
            "--exit-code".to_owned(),
            approved.repository_url().to_owned(),
            approved.fetch_ref.clone(),
        ];
        let output = self
            .run_git_output(
                &self.workspace_root,
                &args,
                Some(proxy.address),
                MAX_GIT_STDOUT_BYTES,
            )
            .await?;
        drop(proxy);
        let commit = parse_ls_remote_result(&output, &approved.fetch_ref)?;
        Ok(ResolvedRepository {
            approved,
            resolved_commit: commit,
        })
    }

    /// Prepare a verified per-run checkout. The exact persisted commit is
    /// checked again after fetch and before checkout. Existing clean checkouts
    /// with the same identity are reused; mismatched or dirty identities fail
    /// closed.
    pub async fn prepare_checkout(
        &self,
        resolved: &ResolvedRepository,
        identity: WorkspaceIdentity,
    ) -> Result<PreparedWorkspace, WorkspaceError> {
        let verified =
            self.authorize_repository(resolved.repository_url(), resolved.authorized_git_ref())?;
        if verified != resolved.approved {
            return Err(WorkspaceError::RepositoryNotApproved);
        }
        validate_commit(&resolved.resolved_commit)?;
        let final_path = self.workspace_path(&identity);
        if path_exists_no_follow(&final_path)? {
            self.verify_existing_checkout(&final_path, resolved).await?;
            return Ok(self.prepared_workspace(identity, final_path, resolved));
        }

        let staging_path = self
            .workspace_root
            .join(format!(".{}.preparing", identity.as_str()));
        if path_exists_no_follow(&staging_path)? {
            return Err(WorkspaceError::WorkspaceIdentityConflict);
        }
        fs::create_dir(&staging_path)?;
        set_private_permissions(&staging_path)?;

        let result = self
            .prepare_staging(&staging_path, resolved)
            .await
            .and_then(|()| prepare_worker_access(&staging_path));
        if let Err(error) = result {
            let _ = make_workspace_directories_removable(&staging_path);
            let _ = remove_direct_child(&self.workspace_root, &staging_path);
            return Err(error);
        }

        if path_exists_no_follow(&final_path)? {
            let _ = remove_direct_child(&self.workspace_root, &staging_path);
            return Err(WorkspaceError::WorkspaceIdentityConflict);
        }
        fs::rename(&staging_path, &final_path)
            .map_err(|_| WorkspaceError::WorkspaceIdentityConflict)?;
        Ok(self.prepared_workspace(identity, final_path, resolved))
    }

    /// Prepare a local test fixture with the same repository policy and
    /// inspection rules as the remote pilot. This helper is available only to
    /// unit tests and explicit `test-support` builds; it never fetches a repo.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn prepare_local_fixture_for_test(
        &self,
        request: &SoyuzRunRequest,
        source_repository: impl AsRef<Path>,
        resolved_commit: &str,
        identity: WorkspaceIdentity,
    ) -> Result<PreparedWorkspace, WorkspaceError> {
        let approved = self.authorize_request(request)?;
        validate_commit(resolved_commit)?;
        let source_repository = fs::canonicalize(source_repository.as_ref())?;
        if !source_repository.is_dir() || source_repository.starts_with(&self.workspace_root) {
            return Err(WorkspaceError::RepositoryNotApproved);
        }

        let final_path = self.workspace_path(&identity);
        if path_exists_no_follow(&final_path)? {
            let resolved = ResolvedRepository {
                approved,
                resolved_commit: resolved_commit.to_owned(),
            };
            let workspace = self
                .restore_prepared_workspace(
                    identity,
                    resolved.repository_url(),
                    resolved.authorized_git_ref(),
                    resolved.resolved_commit(),
                )
                .await?;
            self.inspect_changes(&workspace).await?;
            return Ok(workspace);
        }

        let source_head = local_git_text(&source_repository, &["rev-parse", "--verify", "HEAD"])?;
        let source_commit = local_git_text(
            &source_repository,
            &[
                "rev-parse",
                "--verify",
                &format!("{resolved_commit}^{{commit}}"),
            ],
        )?;
        if source_commit != resolved_commit || source_head != resolved_commit {
            return Err(WorkspaceError::WorkspaceIdentityConflict);
        }
        let tree = local_git_output(
            &source_repository,
            &["ls-tree", "--full-tree", "-r", "-l", "-z", resolved_commit],
        )?;
        validate_repository_tree(&tree)?;

        let staging_path = self
            .workspace_root
            .join(format!(".{}.preparing", identity.as_str()));
        if path_exists_no_follow(&staging_path)? {
            return Err(WorkspaceError::WorkspaceIdentityConflict);
        }
        fs::create_dir(&staging_path)?;
        set_private_permissions(&staging_path)?;
        let result = (|| {
            local_git_clone(&self.workspace_root, &source_repository, &staging_path)?;
            local_git_quiet(&staging_path, &["checkout", "--detach", resolved_commit])?;
            local_git_quiet(
                &staging_path,
                &[
                    "config",
                    "--local",
                    "remote.origin.url",
                    approved.repository_url(),
                ],
            )?;
            let head = local_git_text(&staging_path, &["rev-parse", "--verify", "HEAD"])?;
            if head != resolved_commit {
                return Err(WorkspaceError::WorkspaceIdentityConflict);
            }
            prepare_worker_access(&staging_path)?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = make_workspace_directories_removable(&staging_path);
            let _ = remove_direct_child(&self.workspace_root, &staging_path);
            return Err(error);
        }
        if path_exists_no_follow(&final_path)? {
            let _ = remove_direct_child(&self.workspace_root, &staging_path);
            return Err(WorkspaceError::WorkspaceIdentityConflict);
        }
        fs::rename(&staging_path, &final_path)
            .map_err(|_| WorkspaceError::WorkspaceIdentityConflict)?;

        Ok(PreparedWorkspace {
            identity,
            path: final_path,
            repository_url: approved.repository_url().to_owned(),
            authorized_git_ref: approved.authorized_git_ref,
            resolved_commit: resolved_commit.to_owned(),
        })
    }

    /// Atomically stage the existing bounded prompt payload as an immutable
    /// file beside the per-run checkout. Replays reuse it only when its bytes
    /// match the canonical descriptor exactly.
    pub fn stage_prompt(
        &self,
        identity: &WorkspaceIdentity,
        prompt: &str,
    ) -> Result<PromptPayload, WorkspaceError> {
        let bytes = prompt.as_bytes();
        if bytes.is_empty() || bytes.len() > MAX_TASK_PROMPT_BYTES || prompt.trim().is_empty() {
            return Err(WorkspaceError::MissingTaskPrompt);
        }
        let path = self.prompt_path(identity);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
                if metadata.file_type().is_symlink()
                    || !metadata.is_file()
                    || metadata.len() as usize != bytes.len()
                    || metadata.permissions().mode() & 0o222 != 0
                {
                    return Err(WorkspaceError::WorkspaceIdentityConflict);
                }
                let mut existing = Vec::with_capacity(bytes.len());
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(&path)?
                    .take((MAX_TASK_PROMPT_BYTES + 1) as u64)
                    .read_to_end(&mut existing)?;
                if existing != bytes {
                    return Err(WorkspaceError::WorkspaceIdentityConflict);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                use std::os::unix::fs::OpenOptionsExt;
                let mut options = OpenOptions::new();
                options.write(true).create_new(true).mode(0o444);
                let mut file = options.open(&path)?;
                file.write_all(bytes)?;
                file.sync_all()?;
            }
            Err(error) => return Err(WorkspaceError::Io(error)),
        }
        Ok(PromptPayload {
            path,
            sha256: hex_digest(&ring::digest::digest(&ring::digest::SHA256, bytes)),
            byte_count: bytes.len(),
        })
    }

    #[cfg(feature = "test-support")]
    pub fn stage_prompt_for_test(
        &self,
        identity: &WorkspaceIdentity,
        prompt: &str,
    ) -> Result<PromptPayload, WorkspaceError> {
        self.stage_prompt(identity, prompt)
    }

    /// The immutable prompt path associated with one safe workspace identity.
    pub fn prompt_path(&self, identity: &WorkspaceIdentity) -> PathBuf {
        self.workspace_root
            .join(format!("{}.task-prompt", identity.as_str()))
    }

    /// Confirm the one operator-owned Testacoda edit from the immutable base
    /// tree. This uses trusted Git metadata and a direct filesystem scan; it
    /// never executes validation commands supplied by the Queue payload.
    pub async fn validate_testacoda_readme_change(
        &self,
        workspace: &PreparedWorkspace,
    ) -> Result<Vec<WorkspaceChange>, WorkspaceError> {
        self.validate_testacoda_readme_change_for(workspace, TestacodaPrPolicy::MetricsV1)
            .await
    }

    pub async fn validate_testacoda_readme_change_for(
        &self,
        workspace: &PreparedWorkspace,
        policy: TestacodaPrPolicy,
    ) -> Result<Vec<WorkspaceChange>, WorkspaceError> {
        if workspace.repository_url != TESTACODA_REPOSITORY_URL
            || workspace.authorized_git_ref != "main"
        {
            return Err(WorkspaceError::RepositoryNotApproved);
        }
        let changes = self.inspect_changes(workspace).await?;
        if changes.len() != 1
            || changes[0].path != "README.md"
            || changes[0].status != 'M'
            || changes[0].old_mode != "100644"
            || changes[0].new_mode != "100644"
        {
            return Err(WorkspaceError::UnsupportedWorkspaceChange);
        }
        let expected = self
            .expected_testacoda_readme_for(workspace, policy)
            .await?;
        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        let mut actual = Vec::new();
        options
            .open(workspace.path.join("README.md"))?
            .take(MAX_WORKSPACE_FILE_BYTES + 1)
            .read_to_end(&mut actual)?;
        if actual != expected {
            return Err(WorkspaceError::UnsupportedWorkspaceChange);
        }
        Ok(changes)
    }

    /// Compute the exact permitted bytes from the immutable base, independently of
    /// the worker's worktree. This also binds a publication manifest to validation.
    pub async fn expected_testacoda_readme(
        &self,
        workspace: &PreparedWorkspace,
    ) -> Result<Vec<u8>, WorkspaceError> {
        self.expected_testacoda_readme_for(workspace, TestacodaPrPolicy::MetricsV1)
            .await
    }

    pub async fn expected_testacoda_readme_for(
        &self,
        workspace: &PreparedWorkspace,
        policy: TestacodaPrPolicy,
    ) -> Result<Vec<u8>, WorkspaceError> {
        if workspace.repository_url != TESTACODA_REPOSITORY_URL
            || workspace.authorized_git_ref != "main"
        {
            return Err(WorkspaceError::RepositoryNotApproved);
        }
        let base = self
            .run_git_output(
                &workspace.path,
                &[
                    "show".to_owned(),
                    format!("{}:README.md", workspace.resolved_commit),
                ],
                None,
                MAX_WORKSPACE_FILE_BYTES as usize,
            )
            .await?;
        let base = std::str::from_utf8(&base).map_err(|_| WorkspaceError::InvalidGitOutput)?;
        let (old, new) = policy.lines();
        Ok(replace_exact_line(base, old, new)?.into_bytes())
    }

    /// Verify the immutable API candidate base and its README before launch.
    pub async fn verify_testacoda_api_base(
        &self,
        workspace: &PreparedWorkspace,
    ) -> Result<(), WorkspaceError> {
        self.verify_testacoda_api_base_for(workspace, TESTACODA_API_BASE, TESTACODA_API_README_BLOB)
            .await
    }

    /// Check the exact operator-approved commit and README object before launch
    /// and again before publication. Also require the one replaceable target line.
    pub async fn verify_testacoda_api_base_for(
        &self,
        workspace: &PreparedWorkspace,
        expected_commit: &str,
        expected_readme_blob: &str,
    ) -> Result<(), WorkspaceError> {
        self.verify_testacoda_pr_base_for(
            workspace,
            expected_commit,
            expected_readme_blob,
            TestacodaPrPolicy::ApiV3,
        )
        .await
    }

    pub async fn verify_testacoda_pr_base_for(
        &self,
        workspace: &PreparedWorkspace,
        expected_commit: &str,
        expected_readme_blob: &str,
        policy: TestacodaPrPolicy,
    ) -> Result<(), WorkspaceError> {
        if workspace.repository_url != TESTACODA_REPOSITORY_URL
            || workspace.authorized_git_ref != "main"
            || workspace.resolved_commit != expected_commit
        {
            return Err(WorkspaceError::ReferenceChanged);
        }
        let object = format!("{}:README.md", workspace.resolved_commit);
        let blob = self
            .git_text(
                &workspace.path,
                &["rev-parse", "--verify", &object],
                None,
                128,
            )
            .await?;
        if blob != expected_readme_blob {
            return Err(WorkspaceError::ReferenceChanged);
        }
        self.expected_testacoda_readme_for(workspace, policy)
            .await?;
        Ok(())
    }

    /// Reopen an existing per-run checkout from persisted host metadata after
    /// restart. The pinned HEAD and exact origin are verified, but worktree
    /// changes are retained for trusted validation and publication inspection.
    pub async fn restore_prepared_workspace(
        &self,
        identity: WorkspaceIdentity,
        repository_url: &str,
        authorized_git_ref: &str,
        resolved_commit: &str,
    ) -> Result<PreparedWorkspace, WorkspaceError> {
        let approved = self.authorize_repository(repository_url, authorized_git_ref)?;
        validate_commit(resolved_commit)?;
        let path = self.workspace_path(&identity);
        let (path, _) = self.checked_worker_mount_paths(&path)?;
        let remote = self
            .git_text(
                &path,
                &["config", "--local", "--get", "remote.origin.url"],
                None,
                4_096,
            )
            .await?;
        let head = self
            .git_text(&path, &["rev-parse", "--verify", "HEAD"], None, 128)
            .await?;
        if remote != repository_url || head != resolved_commit {
            return Err(WorkspaceError::WorkspaceIdentityConflict);
        }
        Ok(PreparedWorkspace {
            identity,
            path,
            repository_url: approved.repository_url().to_owned(),
            authorized_git_ref: approved.authorized_git_ref,
            resolved_commit: resolved_commit.to_owned(),
        })
    }

    /// Compute the only host path permitted for a persisted workspace identity.
    pub fn workspace_path(&self, identity: &WorkspaceIdentity) -> PathBuf {
        self.workspace_root.join(identity.as_str())
    }

    /// Validate and return the exact workspace and read-only Git metadata
    /// paths that may be mounted into one worker container.
    pub fn validate_worker_mount_paths(
        &self,
        identity: &WorkspaceIdentity,
    ) -> Result<(PathBuf, PathBuf), WorkspaceError> {
        self.checked_worker_mount_paths(&self.workspace_path(identity))
    }

    fn checked_worker_mount_paths(
        &self,
        path: &Path,
    ) -> Result<(PathBuf, PathBuf), WorkspaceError> {
        if path.parent() != Some(self.workspace_root.as_path()) {
            return Err(WorkspaceError::UnsafeCleanupTarget);
        }
        validate_worker_workspace_directory(path)?;
        let git_metadata = path.join(".git");
        validate_readonly_git_metadata(&git_metadata)?;
        let workspace = fs::canonicalize(path)?;
        let git_metadata = fs::canonicalize(git_metadata)?;
        if workspace.parent() != Some(self.workspace_root.as_path())
            || git_metadata.parent() != Some(workspace.as_path())
        {
            return Err(WorkspaceError::UnsafeCleanupTarget);
        }
        Ok((workspace, git_metadata))
    }

    /// Inspect the real filesystem against the immutable base tree. This does
    /// not run `git diff` against worker-controlled files, because configured
    /// clean filters can execute arbitrary commands during diff preparation.
    pub async fn inspect_changes(
        &self,
        workspace: &PreparedWorkspace,
    ) -> Result<Vec<WorkspaceChange>, WorkspaceError> {
        let approved =
            self.authorize_repository(&workspace.repository_url, &workspace.authorized_git_ref)?;
        if approved.repository_url() != workspace.repository_url
            || self.workspace_path(&workspace.identity) != workspace.path
            || workspace.path.parent() != Some(self.workspace_root.as_path())
        {
            return Err(WorkspaceError::UnsafeCleanupTarget);
        }
        validate_commit(&workspace.resolved_commit)?;
        self.checked_worker_mount_paths(&workspace.path)?;
        let head = self
            .git_text(
                &workspace.path,
                &["rev-parse", "--verify", "HEAD"],
                None,
                128,
            )
            .await?;
        if head != workspace.resolved_commit {
            return Err(WorkspaceError::WorkspaceHeadChanged);
        }

        let base_tree = self
            .run_git_output(
                &workspace.path,
                &[
                    "ls-tree".to_owned(),
                    "--full-tree".to_owned(),
                    "-r".to_owned(),
                    "-l".to_owned(),
                    "-z".to_owned(),
                    workspace.resolved_commit.clone(),
                ],
                None,
                MAX_GIT_TREE_BYTES,
            )
            .await?;
        let base_tree = parse_git_tree(&base_tree)?;
        let actual_tree = scan_workspace_files(&workspace.path, workspace.resolved_commit.len())?;
        let paths = base_tree
            .keys()
            .chain(actual_tree.keys())
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        let mut changes = Vec::new();
        for path in paths {
            let before = base_tree.get(&path);
            let after = actual_tree.get(&path);
            if before.is_some_and(|entry| entry.mode != "100644" && entry.mode != "100755") {
                return Err(WorkspaceError::UnsupportedWorkspaceChange);
            }
            if let (Some(before), Some(after)) = (before, after)
                && before.mode == after.mode
                && before.blob_sha == after.blob_sha
            {
                continue;
            }
            let status = match (before, after) {
                (None, Some(_)) => 'A',
                (Some(_), None) => 'D',
                (Some(_), Some(_)) => 'M',
                (None, None) => continue,
            };
            changes.push(WorkspaceChange {
                path,
                status,
                old_mode: before.map_or_else(|| "000000".to_owned(), |entry| entry.mode.clone()),
                new_mode: after.map_or_else(|| "000000".to_owned(), |entry| entry.mode.clone()),
                old_blob_sha: before.map_or_else(
                    || "0".repeat(workspace.resolved_commit.len()),
                    |entry| entry.blob_sha.clone(),
                ),
                new_blob_sha: after.map_or_else(
                    || "0".repeat(workspace.resolved_commit.len()),
                    |entry| entry.blob_sha.clone(),
                ),
                old_size: before.map_or(0, |entry| entry.size),
                new_size: after.map_or(0, |entry| entry.size),
            });
            if changes.len() > 100 {
                return Err(WorkspaceError::RepositoryTooLarge);
            }
        }
        Ok(changes)
    }

    /// Remove only the exact per-run directory below the configured root.
    /// Callers must first persist terminal state and confirm the matching
    /// container is gone.
    pub fn cleanup(&self, identity: &WorkspaceIdentity) -> Result<(), WorkspaceError> {
        let path = self.workspace_path(identity);
        if path_exists_no_follow(&path)? {
            self.checked_worker_mount_paths(&path)?;
            make_workspace_directories_removable(&path)?;
            remove_direct_child(&self.workspace_root, &path)?;
        }
        {
            let prompt = self.prompt_path(identity);
            if path_exists_no_follow(&prompt)? {
                let metadata = fs::symlink_metadata(&prompt)?;
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    return Err(WorkspaceError::UnsafeCleanupTarget);
                }
                fs::remove_file(prompt)?;
            }
        }
        Ok(())
    }

    fn authorize_repository(
        &self,
        repository_url: &str,
        git_ref: &str,
    ) -> Result<AuthorizedRepository, WorkspaceError> {
        validate_repository_url(repository_url)?;
        if !self.allowed_repositories.contains(repository_url) {
            return Err(WorkspaceError::RepositoryNotApproved);
        }
        let fetch_ref = normalize_branch_ref(git_ref)?;
        Ok(AuthorizedRepository {
            repository_url: Url::parse(repository_url)
                .map_err(|_| WorkspaceError::RepositoryNotApproved)?,
            authorized_git_ref: git_ref.to_owned(),
            fetch_ref,
        })
    }

    async fn prepare_staging(
        &self,
        staging_path: &Path,
        resolved: &ResolvedRepository,
    ) -> Result<(), WorkspaceError> {
        let mut init_args = vec!["init", "--template=/dev/null"];
        if resolved.resolved_commit.len() == 64 {
            init_args.push("--object-format=sha256");
        }
        self.run_git_quiet(staging_path, &init_args, None).await?;
        self.run_git_quiet(
            staging_path,
            &[
                "remote",
                "add",
                "origin",
                resolved.approved.repository_url(),
            ],
            None,
        )
        .await?;

        let host = resolved
            .approved
            .repository_url
            .host_str()
            .ok_or(WorkspaceError::RepositoryNotApproved)?
            .to_ascii_lowercase();
        let proxy = GitConnectProxy::start(host).await?;
        self.run_git_quiet(
            staging_path,
            &[
                "fetch",
                "--quiet",
                "--depth=1",
                "--no-tags",
                "origin",
                &resolved.approved.fetch_ref,
            ],
            Some(proxy.address),
        )
        .await?;
        drop(proxy);

        let fetched_commit = self
            .git_text(
                staging_path,
                &["rev-parse", "--verify", "FETCH_HEAD^{commit}"],
                None,
                128,
            )
            .await?;
        if fetched_commit != resolved.resolved_commit {
            return Err(WorkspaceError::ReferenceChanged);
        }

        let tree = self
            .run_git_output(
                staging_path,
                &[
                    "ls-tree".to_owned(),
                    "-r".to_owned(),
                    "-l".to_owned(),
                    "-z".to_owned(),
                    resolved.resolved_commit.clone(),
                ],
                None,
                MAX_GIT_TREE_BYTES,
            )
            .await?;
        validate_repository_tree(&tree)?;

        self.run_git_quiet(
            staging_path,
            &[
                "checkout",
                "--quiet",
                "--detach",
                "--no-recurse-submodules",
                &resolved.resolved_commit,
            ],
            None,
        )
        .await?;

        let head = self
            .git_text(staging_path, &["rev-parse", "--verify", "HEAD"], None, 128)
            .await?;
        if head != resolved.resolved_commit {
            return Err(WorkspaceError::ReferenceChanged);
        }
        let status = self
            .run_git_output(
                staging_path,
                &[
                    "--no-optional-locks".to_owned(),
                    "status".to_owned(),
                    "--porcelain=v1".to_owned(),
                    "--untracked-files=all".to_owned(),
                ],
                None,
                MAX_GIT_STDOUT_BYTES,
            )
            .await?;
        if !status.is_empty() {
            return Err(WorkspaceError::GitFailed);
        }
        Ok(())
    }

    async fn verify_existing_checkout(
        &self,
        path: &Path,
        resolved: &ResolvedRepository,
    ) -> Result<(), WorkspaceError> {
        self.checked_worker_mount_paths(path)?;
        let remote = self
            .git_text(
                path,
                &["config", "--local", "--get", "remote.origin.url"],
                None,
                4096,
            )
            .await?;
        let head = self
            .git_text(path, &["rev-parse", "--verify", "HEAD"], None, 128)
            .await?;
        let status = self
            .run_git_output(
                path,
                &[
                    "--no-optional-locks".to_owned(),
                    "status".to_owned(),
                    "--porcelain=v1".to_owned(),
                    "--untracked-files=all".to_owned(),
                ],
                None,
                MAX_GIT_STDOUT_BYTES,
            )
            .await?;
        if remote != resolved.approved.repository_url()
            || head != resolved.resolved_commit
            || !status.is_empty()
        {
            return Err(WorkspaceError::WorkspaceIdentityConflict);
        }
        Ok(())
    }

    fn prepared_workspace(
        &self,
        identity: WorkspaceIdentity,
        path: PathBuf,
        resolved: &ResolvedRepository,
    ) -> PreparedWorkspace {
        PreparedWorkspace {
            identity,
            path,
            repository_url: resolved.approved.repository_url().to_owned(),
            authorized_git_ref: resolved.approved.authorized_git_ref.clone(),
            resolved_commit: resolved.resolved_commit.clone(),
        }
    }

    async fn git_text(
        &self,
        cwd: &Path,
        args: &[&str],
        proxy: Option<SocketAddr>,
        max_bytes: usize,
    ) -> Result<String, WorkspaceError> {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        let output = self.run_git_output(cwd, &args, proxy, max_bytes).await?;
        let text = std::str::from_utf8(&output).map_err(|_| WorkspaceError::InvalidGitOutput)?;
        Ok(text.trim().to_owned())
    }

    async fn run_git_quiet(
        &self,
        cwd: &Path,
        args: &[&str],
        proxy: Option<SocketAddr>,
    ) -> Result<(), WorkspaceError> {
        let mut command = self.git_command(cwd, proxy);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|_| WorkspaceError::GitFailed)?;
        let status = timeout(GIT_OPERATION_TIMEOUT, child.wait())
            .await
            .map_err(|_| WorkspaceError::GitTimedOut)?
            .map_err(|_| WorkspaceError::GitFailed)?;
        if status.success() {
            Ok(())
        } else {
            Err(WorkspaceError::GitFailed)
        }
    }

    async fn run_git_output(
        &self,
        cwd: &Path,
        args: &[String],
        proxy: Option<SocketAddr>,
        max_stdout_bytes: usize,
    ) -> Result<Vec<u8>, WorkspaceError> {
        let mut command = self.git_command(cwd, proxy);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|_| WorkspaceError::GitFailed)?;
        let mut stdout = child.stdout.take().ok_or(WorkspaceError::GitFailed)?;
        match timeout(GIT_OPERATION_TIMEOUT, async {
            let bytes = read_bounded_output(&mut stdout, max_stdout_bytes).await?;
            let status = child.wait().await.map_err(|_| WorkspaceError::GitFailed)?;
            if !status.success() {
                return Err(WorkspaceError::GitFailed);
            }
            Ok(bytes)
        })
        .await
        {
            Ok(Ok(output)) => Ok(output),
            Ok(Err(error)) => {
                terminate_git_child(child).await;
                Err(error)
            }
            Err(_) => {
                terminate_git_child(child).await;
                Err(WorkspaceError::GitTimedOut)
            }
        }
    }

    fn git_command(&self, cwd: &Path, proxy: Option<SocketAddr>) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(cwd)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
            .env("HOME", &self.workspace_root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CEILING_DIRECTORIES", &self.workspace_root)
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .env("GIT_ALLOW_PROTOCOL", "https")
            .arg("-c")
            .arg("core.hooksPath=/dev/null")
            .arg("-c")
            .arg("core.fsmonitor=false")
            .arg("-c")
            .arg("diff.external=")
            .arg("-c")
            .arg("credential.helper=")
            .arg("-c")
            .arg("http.followRedirects=false")
            .arg("-c")
            .arg("fetch.recurseSubmodules=false")
            .arg("-c")
            .arg("submodule.recurse=false")
            // Suppress maintenance and legacy auto-gc during the freeze walk.
            .arg("-c")
            .arg("maintenance.auto=false")
            .arg("-c")
            .arg("gc.auto=0")
            .arg("-c")
            .arg("protocol.file.allow=never")
            .arg("-c")
            .arg("protocol.ext.allow=never")
            .arg("-c")
            .arg("protocol.ssh.allow=never")
            .arg("-c")
            .arg("protocol.https.allow=always");
        if let Some(proxy) = proxy {
            command.arg("-c").arg(format!("http.proxy=http://{proxy}"));
        }
        command
    }
}

#[derive(Debug, Clone)]
struct GitTreeEntry {
    mode: String,
    blob_sha: String,
    size: u64,
}

fn parse_git_tree(output: &[u8]) -> Result<BTreeMap<String, GitTreeEntry>, WorkspaceError> {
    let mut entries = BTreeMap::new();
    for record in output
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let tab_index = record
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or(WorkspaceError::InvalidGitOutput)?;
        let metadata = &record[..tab_index];
        let path = &record[tab_index + 1..];
        let path = std::str::from_utf8(path).map_err(|_| WorkspaceError::InvalidGitOutput)?;
        let metadata =
            std::str::from_utf8(metadata).map_err(|_| WorkspaceError::InvalidGitOutput)?;
        let mut fields = metadata.split_ascii_whitespace();
        let mode = fields.next().ok_or(WorkspaceError::InvalidGitOutput)?;
        let object_type = fields.next().ok_or(WorkspaceError::InvalidGitOutput)?;
        let object_id = fields.next().ok_or(WorkspaceError::InvalidGitOutput)?;
        let size = fields.next().ok_or(WorkspaceError::InvalidGitOutput)?;
        if fields.next().is_some()
            || object_type != "blob"
            || !matches!(mode, "100644" | "100755")
            || !valid_object_id(object_id)
            || path.split('/').any(|component| component == ".git")
        {
            return Err(WorkspaceError::UnsupportedWorkspaceChange);
        }
        let size = size
            .parse::<u64>()
            .map_err(|_| WorkspaceError::InvalidGitOutput)?;
        if size > MAX_WORKSPACE_FILE_BYTES
            || entries.len() >= MAX_WORKSPACE_FILES
            || entries
                .insert(
                    path.to_owned(),
                    GitTreeEntry {
                        mode: mode.to_owned(),
                        blob_sha: object_id.to_ascii_lowercase(),
                        size,
                    },
                )
                .is_some()
        {
            return Err(WorkspaceError::RepositoryTooLarge);
        }
    }
    Ok(entries)
}

#[derive(Debug, Clone)]
struct WorkspaceTreeEntry {
    mode: String,
    blob_sha: String,
    size: u64,
}

fn scan_workspace_files(
    root: &Path,
    object_id_len: usize,
) -> Result<BTreeMap<String, WorkspaceTreeEntry>, WorkspaceError> {
    fn visit(
        root: &Path,
        directory: &Path,
        object_id_len: usize,
        entries: &mut BTreeMap<String, WorkspaceTreeEntry>,
        total_bytes: &mut u64,
    ) -> Result<(), WorkspaceError> {
        for item in fs::read_dir(directory)? {
            let item = item?;
            let path = item.path();
            let relative = path
                .strip_prefix(root)
                .map_err(|_| WorkspaceError::UnsafeCleanupTarget)?;
            if relative == Path::new(".git") && directory == root {
                let metadata = fs::symlink_metadata(&path)?;
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(WorkspaceError::UnsafeRepositoryTree);
                }
                continue;
            }
            let relative_text = relative
                .to_str()
                .ok_or(WorkspaceError::InvalidGitOutput)?
                .replace(std::path::MAIN_SEPARATOR, "/");
            if relative
                .components()
                .any(|component| component.as_os_str() == ".git")
            {
                return Err(WorkspaceError::UnsafeRepositoryTree);
            }
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                return Err(WorkspaceError::UnsupportedWorkspaceChange);
            }
            if metadata.is_dir() {
                visit(root, &path, object_id_len, entries, total_bytes)?;
                continue;
            }
            if !metadata.is_file()
                || metadata.len() > MAX_WORKSPACE_FILE_BYTES
                || entries.len() >= MAX_WORKSPACE_FILES
            {
                return Err(WorkspaceError::RepositoryTooLarge);
            }
            *total_bytes = total_bytes
                .checked_add(metadata.len())
                .filter(|bytes| *bytes <= MAX_WORKSPACE_TOTAL_BYTES)
                .ok_or(WorkspaceError::RepositoryTooLarge)?;
            let bytes = read_regular_file_no_follow(&path, &metadata)?;
            let (blob_sha, size) = git_blob_identity(&bytes, object_id_len)?;
            entries.insert(
                relative_text,
                WorkspaceTreeEntry {
                    mode: regular_file_mode(&metadata),
                    blob_sha,
                    size,
                },
            );
        }
        Ok(())
    }

    let mut entries = BTreeMap::new();
    let mut total_bytes = 0_u64;
    visit(root, root, object_id_len, &mut entries, &mut total_bytes)?;
    Ok(entries)
}

fn read_regular_file_no_follow(
    path: &Path,
    before: &fs::Metadata,
) -> Result<Vec<u8>, WorkspaceError> {
    use std::io::Read;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || !same_file_identity(before, &opened) {
        return Err(WorkspaceError::UnsupportedWorkspaceChange);
    }
    let mut bytes = Vec::with_capacity(opened.len().min(MAX_WORKSPACE_FILE_BYTES) as usize);
    file.take(MAX_WORKSPACE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_WORKSPACE_FILE_BYTES || bytes.len() as u64 != opened.len() {
        return Err(WorkspaceError::RepositoryTooLarge);
    }
    Ok(bytes)
}

#[cfg(unix)]
fn same_file_identity(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    left.dev() == right.dev() && left.ino() == right.ino() && left.len() == right.len()
}

#[cfg(not(unix))]
fn same_file_identity(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.len() == right.len() && left.modified().ok() == right.modified().ok()
}

fn git_blob_identity(bytes: &[u8], object_id_len: usize) -> Result<(String, u64), WorkspaceError> {
    use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, SHA256, digest};
    let header = format!("blob {}\0", bytes.len());
    let mut input = Vec::with_capacity(header.len() + bytes.len());
    input.extend_from_slice(header.as_bytes());
    input.extend_from_slice(bytes);
    let algorithm = match object_id_len {
        40 => &SHA1_FOR_LEGACY_USE_ONLY,
        64 => &SHA256,
        _ => return Err(WorkspaceError::InvalidCommit),
    };
    let digest = digest(algorithm, &input);
    let hex = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok((hex, bytes.len() as u64))
}

fn valid_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(unix)]
fn regular_file_mode(metadata: &fs::Metadata) -> String {
    use std::os::unix::fs::PermissionsExt;
    if metadata.permissions().mode() & 0o111 != 0 {
        "100755".to_owned()
    } else {
        "100644".to_owned()
    }
}

#[cfg(not(unix))]
fn regular_file_mode(_metadata: &fs::Metadata) -> String {
    "100644".to_owned()
}

async fn read_bounded_output<R>(
    stdout: &mut R,
    max_stdout_bytes: usize,
) -> Result<Vec<u8>, WorkspaceError>
where
    R: AsyncRead + Unpin,
{
    let mut bytes = Vec::with_capacity(max_stdout_bytes.min(8192));
    let mut chunk = [0_u8; 8192];
    loop {
        let count = stdout
            .read(&mut chunk)
            .await
            .map_err(|_| WorkspaceError::GitFailed)?;
        if count == 0 {
            return Ok(bytes);
        }
        if bytes.len().saturating_add(count) > max_stdout_bytes {
            return Err(WorkspaceError::GitOutputTooLarge);
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}

async fn terminate_git_child(mut child: Child) {
    let _ = child.start_kill();
    if !matches!(timeout(CHILD_REAP_TIMEOUT, child.wait()).await, Ok(Ok(_))) {
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
    }
}

fn ensure_private_directory(path: &Path) -> Result<(), WorkspaceError> {
    let metadata = fs::metadata(path).map_err(|_| WorkspaceError::InvalidWorkspaceRoot)?;
    if !metadata.is_dir() {
        return Err(WorkspaceError::InvalidWorkspaceRoot);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.uid() != unsafe { libc::geteuid() }
            || metadata.gid() != unsafe { libc::getegid() }
        {
            return Err(WorkspaceError::WorkspaceOwnershipConflict);
        }
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(WorkspaceError::UnsafeWorkspaceRootPermissions);
        }
    }
    Ok(())
}

fn validate_worker_workspace_directory(path: &Path) -> Result<(), WorkspaceError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(WorkspaceError::UnsafeCleanupTarget);
    }
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.gid() != unsafe { libc::getegid() }
    {
        return Err(WorkspaceError::WorkspaceOwnershipConflict);
    }
    let mode = metadata.permissions().mode() & 0o7777;
    #[cfg(target_os = "linux")]
    let safe_mode = mode == 0o2770;
    #[cfg(not(target_os = "linux"))]
    let safe_mode = mode & 0o777 == 0o770 && mode & !0o777 & !0o2000 == 0;
    if !safe_mode {
        return Err(WorkspaceError::WorkspaceIdentityConflict);
    }
    Ok(())
}

fn validate_readonly_git_metadata(root: &Path) -> Result<(), WorkspaceError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn visit(path: &Path) -> Result<(), WorkspaceError> {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink()
            || (!metadata.is_dir() && !metadata.is_file())
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.gid() != unsafe { libc::getegid() }
        {
            return Err(WorkspaceError::WorkspaceIdentityConflict);
        }
        let mode = metadata.permissions().mode() & 0o7777;
        if mode & 0o222 != 0 || mode & 0o007 != 0 {
            return Err(WorkspaceError::WorkspaceIdentityConflict);
        }
        if metadata.is_dir() {
            if mode & 0o050 != 0o050 {
                return Err(WorkspaceError::WorkspaceIdentityConflict);
            }
            for entry in fs::read_dir(path)? {
                visit(&entry?.path())?;
            }
        } else if mode & 0o040 == 0 {
            return Err(WorkspaceError::WorkspaceIdentityConflict);
        }
        Ok(())
    }

    let metadata = fs::symlink_metadata(root)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(WorkspaceError::UnsafeRepositoryTree);
    }
    visit(root)
}

fn make_workspace_directories_removable(root: &Path) -> Result<(), WorkspaceError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn visit(path: &Path) -> Result<(), WorkspaceError> {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink() {
            fs::remove_file(path)?;
            return Ok(());
        }
        let service_uid = unsafe { libc::geteuid() };
        let worker_uid = PI_WORKER_UID;
        if (!metadata.is_dir() && !metadata.is_file())
            || !matches!(metadata.uid(), uid if uid == service_uid || uid == worker_uid)
            || metadata.gid() != unsafe { libc::getegid() }
        {
            return Err(WorkspaceError::WorkspaceOwnershipConflict);
        }
        if metadata.is_dir() {
            let service_owned = metadata.uid() == service_uid;
            let mode = metadata.permissions().mode() & 0o7777;
            if !service_owned && (mode & 0o070 != 0o070 || mode & 0o007 != 0) {
                return Err(WorkspaceError::WorkspaceOwnershipConflict);
            }
            if service_owned {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            }
            for entry in fs::read_dir(path)? {
                visit(&entry?.path())?;
            }
        }
        Ok(())
    }

    visit(root)
}

fn prepare_worker_access(root: &Path) -> Result<(), WorkspaceError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn verify_service_owned(metadata: &fs::Metadata) -> Result<(), WorkspaceError> {
        if metadata.uid() != unsafe { libc::geteuid() }
            || metadata.gid() != unsafe { libc::getegid() }
        {
            return Err(WorkspaceError::WorkspaceOwnershipConflict);
        }
        if metadata.file_type().is_symlink() {
            return Err(WorkspaceError::UnsafeRepositoryTree);
        }
        Ok(())
    }

    fn freeze_git(path: &Path) -> Result<(), WorkspaceError> {
        use std::os::unix::fs::PermissionsExt;
        for entry in fs::read_dir(path)? {
            let child = entry?.path();
            let metadata = fs::symlink_metadata(&child)?;
            verify_service_owned(&metadata)?;
            if metadata.is_dir() {
                freeze_git(&child)?;
                fs::set_permissions(&child, fs::Permissions::from_mode(0o550))?;
            } else if metadata.is_file() {
                fs::set_permissions(&child, fs::Permissions::from_mode(0o440))?;
            } else {
                return Err(WorkspaceError::UnsafeRepositoryTree);
            }
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o550))?;
        Ok(())
    }

    fn visit_checkout(path: &Path, root: &Path) -> Result<(), WorkspaceError> {
        use std::os::unix::fs::PermissionsExt;
        for entry in fs::read_dir(path)? {
            let child = entry?.path();
            let metadata = fs::symlink_metadata(&child)?;
            verify_service_owned(&metadata)?;
            if path == root && child.file_name().is_some_and(|name| name == ".git") {
                if !metadata.is_dir() {
                    return Err(WorkspaceError::UnsafeRepositoryTree);
                }
                freeze_git(&child)?;
            } else if metadata.is_dir() {
                visit_checkout(&child, root)?;
                fs::set_permissions(&child, fs::Permissions::from_mode(0o2770))?;
            } else if metadata.is_file() {
                let executable = metadata.permissions().mode() & 0o111 != 0;
                fs::set_permissions(
                    &child,
                    fs::Permissions::from_mode(if executable { 0o770 } else { 0o660 }),
                )?;
            } else {
                return Err(WorkspaceError::UnsafeRepositoryTree);
            }
        }
        Ok(())
    }

    let metadata = fs::symlink_metadata(root)?;
    verify_service_owned(&metadata)?;
    if !metadata.is_dir() {
        return Err(WorkspaceError::UnsafeCleanupTarget);
    }
    visit_checkout(root, root)?;
    fs::set_permissions(root, fs::Permissions::from_mode(0o2770))?;
    validate_worker_workspace_directory(root)?;
    validate_readonly_git_metadata(&root.join(".git"))?;
    Ok(())
}

fn set_private_permissions(path: &Path) -> Result<(), WorkspaceError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        return Err(WorkspaceError::InvalidWorkspaceRoot);
    }
    Ok(())
}

fn path_exists_no_follow(path: &Path) -> Result<bool, WorkspaceError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(WorkspaceError::Io(error)),
    }
}

fn remove_direct_child(root: &Path, path: &Path) -> Result<(), WorkspaceError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || path.parent() != Some(root)
        || fs::canonicalize(path.parent().ok_or(WorkspaceError::UnsafeCleanupTarget)?)? != root
    {
        return Err(WorkspaceError::UnsafeCleanupTarget);
    }
    fs::remove_dir_all(path)?;
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
fn local_git_command(cwd: &Path) -> StdCommand {
    let mut command = StdCommand::new("git");
    command
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
        .env("HOME", "/")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("diff.external=")
        .arg("-c")
        .arg("credential.helper=")
        .arg("-c")
        .arg("protocol.file.allow=always")
        .arg("-c")
        .arg("protocol.ext.allow=never")
        .arg("-c")
        .arg("protocol.ssh.allow=never")
        .arg("-c")
        .arg("fetch.recurseSubmodules=false")
        .arg("-c")
        .arg("submodule.recurse=false")
        .arg("-c")
        .arg("maintenance.auto=false")
        .arg("-c")
        .arg("gc.auto=0");
    command
}

#[cfg(any(test, feature = "test-support"))]
fn local_git_quiet(cwd: &Path, args: &[&str]) -> Result<(), WorkspaceError> {
    let status = local_git_command(cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| WorkspaceError::GitFailed)?;
    if status.success() {
        Ok(())
    } else {
        Err(WorkspaceError::GitFailed)
    }
}

#[cfg(any(test, feature = "test-support"))]
fn local_git_output(cwd: &Path, args: &[&str]) -> Result<Vec<u8>, WorkspaceError> {
    let output = local_git_command(cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| WorkspaceError::GitFailed)?;
    if !output.status.success() {
        return Err(WorkspaceError::GitFailed);
    }
    if output.stdout.len() > MAX_GIT_TREE_BYTES {
        return Err(WorkspaceError::GitOutputTooLarge);
    }
    Ok(output.stdout)
}

#[cfg(any(test, feature = "test-support"))]
fn local_git_text(cwd: &Path, args: &[&str]) -> Result<String, WorkspaceError> {
    let output = local_git_output(cwd, args)?;
    let text = std::str::from_utf8(&output).map_err(|_| WorkspaceError::InvalidGitOutput)?;
    Ok(text.trim().to_owned())
}

#[cfg(any(test, feature = "test-support"))]
fn local_git_clone(
    cwd: &Path,
    source_repository: &Path,
    destination: &Path,
) -> Result<(), WorkspaceError> {
    let source = source_repository
        .to_str()
        .ok_or(WorkspaceError::RepositoryNotApproved)?;
    let destination = destination
        .to_str()
        .ok_or(WorkspaceError::UnsafeCleanupTarget)?;
    local_git_quiet(
        cwd,
        &[
            "clone",
            "--no-hardlinks",
            "--no-checkout",
            "--quiet",
            "--",
            source,
            destination,
        ],
    )
}

fn hex_digest(digest: &ring::digest::Digest) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn validate_repository_url(value: &str) -> Result<Url, WorkspaceError> {
    if value.is_empty() || value.len() > 2048 || value.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(WorkspaceError::RepositoryNotApproved);
    }
    let url = Url::parse(value).map_err(|_| WorkspaceError::RepositoryNotApproved)?;
    let Some(host) = url.host_str() else {
        return Err(WorkspaceError::RepositoryNotApproved);
    };
    let hostname = host.to_ascii_lowercase();
    let ip_literal = host.parse::<IpAddr>().is_ok()
        || host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .is_some_and(|host| host.parse::<Ipv6Addr>().is_ok());
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port_or_known_default() != Some(443)
        || ip_literal
        || hostname == "localhost"
        || hostname.ends_with(".localhost")
        || hostname.ends_with(".local")
        || url.as_str() != value
    {
        return Err(WorkspaceError::RepositoryNotApproved);
    }
    Ok(url)
}

fn normalize_branch_ref(value: &str) -> Result<String, WorkspaceError> {
    if value.is_empty() || value.len() > 512 || value.starts_with('-') {
        return Err(WorkspaceError::InvalidGitReference);
    }
    let full_ref = if value.starts_with("refs/heads/") {
        value.to_owned()
    } else if value.starts_with("refs/") {
        return Err(WorkspaceError::InvalidGitReference);
    } else {
        format!("refs/heads/{value}")
    };
    let name = full_ref
        .strip_prefix("refs/heads/")
        .ok_or(WorkspaceError::InvalidGitReference)?;
    if name.is_empty()
        || name.ends_with('/')
        || name.ends_with('.')
        || name.contains("//")
        || name.contains("..")
        || name.contains("@{")
        || name.bytes().any(|byte| {
            byte <= b' '
                || byte == 0x7f
                || matches!(byte, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\')
        })
        || name.split('/').any(|part| {
            part.is_empty() || part.starts_with('.') || part.to_ascii_lowercase().ends_with(".lock")
        })
        || name == "@"
    {
        return Err(WorkspaceError::InvalidGitReference);
    }
    Ok(full_ref)
}

fn validate_commit(value: &str) -> Result<(), WorkspaceError> {
    if !matches!(value.len(), 40 | 64)
        || value
            .bytes()
            .any(|byte| !byte.is_ascii_hexdigit() || byte.is_ascii_uppercase())
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(WorkspaceError::InvalidCommit);
    }
    Ok(())
}

fn parse_ls_remote_result(bytes: &[u8], expected_ref: &str) -> Result<String, WorkspaceError> {
    if bytes.len() > MAX_GIT_STDOUT_BYTES {
        return Err(WorkspaceError::GitOutputTooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| WorkspaceError::InvalidGitOutput)?;
    let mut matches = text.lines().filter_map(|line| {
        let (commit, reference) = line.trim_end_matches('\r').split_once('\t')?;
        (reference == expected_ref).then_some(commit)
    });
    let Some(commit) = matches.next() else {
        return Err(WorkspaceError::GitFailed);
    };
    if matches.next().is_some() {
        return Err(WorkspaceError::GitFailed);
    }
    validate_commit(commit)?;
    Ok(commit.to_owned())
}

fn validate_repository_tree(bytes: &[u8]) -> Result<(), WorkspaceError> {
    if bytes.len() > MAX_GIT_TREE_BYTES {
        return Err(WorkspaceError::RepositoryTooLarge);
    }
    let mut file_count = 0_usize;
    let mut total_bytes = 0_u64;
    for entry in bytes
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        file_count += 1;
        if file_count > MAX_WORKSPACE_FILES {
            return Err(WorkspaceError::RepositoryTooLarge);
        }
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            return Err(WorkspaceError::UnsafeRepositoryTree);
        };
        let (header, path_with_tab) = entry.split_at(tab);
        let path = &path_with_tab[1..];
        if path.is_empty() || path.starts_with(b"/") || path.contains(&b'\\') {
            return Err(WorkspaceError::UnsafeRepositoryTree);
        }
        if path
            .split(|byte| *byte == b'/')
            .any(|component| component.is_empty() || component == b"." || component == b"..")
        {
            return Err(WorkspaceError::UnsafeRepositoryTree);
        }
        std::str::from_utf8(path).map_err(|_| WorkspaceError::UnsafeRepositoryTree)?;
        let header =
            std::str::from_utf8(header).map_err(|_| WorkspaceError::UnsafeRepositoryTree)?;
        let mut fields = header.split_ascii_whitespace();
        let mode = fields.next().ok_or(WorkspaceError::UnsafeRepositoryTree)?;
        let kind = fields.next().ok_or(WorkspaceError::UnsafeRepositoryTree)?;
        let object_id = fields.next().ok_or(WorkspaceError::UnsafeRepositoryTree)?;
        let size = fields.next().ok_or(WorkspaceError::UnsafeRepositoryTree)?;
        if fields.next().is_some()
            || !matches!(mode, "100644" | "100755")
            || kind != "blob"
            || !matches!(object_id.len(), 40 | 64)
            || object_id.bytes().any(|byte| !byte.is_ascii_hexdigit())
        {
            return Err(WorkspaceError::UnsafeRepositoryTree);
        }
        let size = size
            .parse::<u64>()
            .map_err(|_| WorkspaceError::UnsafeRepositoryTree)?;
        if size > MAX_WORKSPACE_FILE_BYTES {
            return Err(WorkspaceError::RepositoryTooLarge);
        }
        total_bytes = total_bytes
            .checked_add(size)
            .ok_or(WorkspaceError::RepositoryTooLarge)?;
        if total_bytes > MAX_WORKSPACE_TOTAL_BYTES {
            return Err(WorkspaceError::RepositoryTooLarge);
        }
    }
    Ok(())
}

/// Return true only for globally routable IP addresses. Private, loopback,
/// link-local, shared, documentation, transition, and metadata ranges fail.
pub fn is_public_destination(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_ipv4(address),
        IpAddr::V6(address) => is_public_ipv6(address),
    }
}

fn is_public_ipv4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !address.is_private()
        && !address.is_loopback()
        && !address.is_link_local()
        && !address.is_unspecified()
        && !address.is_multicast()
        && !address.is_broadcast()
        && !(a == 0)
        && !(a == 100 && (64..=127).contains(&b))
        && !(a == 192 && b == 0 && c == 0)
        && !(a == 192 && b == 0 && c == 2)
        && !(a == 192 && b == 88 && c == 99)
        && !(a == 198 && (18..=19).contains(&b))
        && !(a == 198 && b == 51 && c == 100)
        && !(a == 203 && b == 0 && c == 113)
        && a < 240
}

fn is_public_ipv6(address: Ipv6Addr) -> bool {
    let octets = address.octets();
    let global_unicast = octets[0] & 0xe0 == 0x20;
    let documentation = octets[0..4] == [0x20, 0x01, 0x0d, 0xb8];
    let documentation_3fff = octets[0] == 0x3f && octets[1] == 0xff && octets[2] & 0xf0 == 0;
    let special_2001 = octets[0] == 0x20 && octets[1] == 0x01 && octets[2] & 0xfe == 0;
    let six_to_four = octets[0] == 0x20 && octets[1] == 0x02;
    global_unicast
        && !address.is_loopback()
        && !address.is_unspecified()
        && !address.is_multicast()
        && !address.is_unicast_link_local()
        && !address.is_unique_local()
        && !documentation
        && !documentation_3fff
        && !special_2001
        && !six_to_four
}

struct GitConnectProxy {
    address: SocketAddr,
    task: JoinHandle<()>,
}

impl GitConnectProxy {
    async fn start(allowed_host: String) -> Result<Self, WorkspaceError> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let task = tokio::spawn(async move {
            let mut handlers = JoinSet::new();
            loop {
                tokio::select! {
                    incoming = listener.accept() => {
                        match incoming {
                            Ok((stream, _)) if handlers.len() < MAX_PROXY_CONNECTIONS => {
                                let host = allowed_host.clone();
                                handlers.spawn(async move { handle_proxy_client(stream, &host).await; });
                            }
                            Ok((mut stream, _)) => {
                                let _ = respond_proxy_error(&mut stream, 503, "Service Unavailable").await;
                            }
                            Err(_) => break,
                        }
                    }
                    joined = handlers.join_next(), if !handlers.is_empty() => {
                        let _ = joined;
                    }
                }
            }
        });
        Ok(Self { address, task })
    }
}

impl Drop for GitConnectProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle_proxy_client(mut stream: TcpStream, allowed_host: &str) {
    let request = timeout(
        PROXY_REQUEST_TIMEOUT,
        read_proxy_connect_request(&mut stream),
    )
    .await;
    let Ok(Ok(authority)) = request else {
        let _ = respond_proxy_error(&mut stream, 400, "Bad Request").await;
        return;
    };
    if !allowed_connect_authority(&authority, allowed_host) {
        let _ = respond_proxy_error(&mut stream, 403, "Forbidden").await;
        return;
    }
    let addresses = match timeout(CONNECT_TIMEOUT, lookup_host((allowed_host, 443))).await {
        Ok(Ok(addresses)) => public_git_destinations(addresses),
        _ => Vec::new(),
    };
    if addresses.is_empty() {
        let _ = respond_proxy_error(&mut stream, 403, "Forbidden").await;
        return;
    }
    let mut upstream = None;
    for address in addresses {
        if let Ok(Ok(connection)) = timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            upstream = Some(connection);
            break;
        }
    }
    let Some(upstream) = upstream else {
        let _ = respond_proxy_error(&mut stream, 502, "Bad Gateway").await;
        return;
    };
    if stream
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await
        .is_err()
    {
        return;
    }
    let (mut client_read, mut client_write) = stream.into_split();
    let (mut upstream_read, mut upstream_write) = upstream.into_split();
    let _ = tokio::try_join!(
        copy_with_limit(&mut client_read, &mut upstream_write),
        copy_with_limit(&mut upstream_read, &mut client_write),
    );
}

async fn read_proxy_connect_request(stream: &mut TcpStream) -> io::Result<String> {
    let mut headers = Vec::with_capacity(1024);
    let mut byte = [0_u8; 1];
    loop {
        if headers.len() == MAX_PROXY_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "headers too large",
            ));
        }
        if stream.read(&mut byte).await? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete CONNECT headers",
            ));
        }
        headers.push(byte[0]);
        if headers.ends_with(b"\r\n\r\n") || headers.ends_with(b"\n\n") {
            break;
        }
    }
    parse_proxy_connect_request(&headers)
}

fn parse_proxy_connect_request(headers: &[u8]) -> io::Result<String> {
    if headers.len() > MAX_PROXY_HEADER_BYTES
        || !(headers.ends_with(b"\r\n\r\n") || headers.ends_with(b"\n\n"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid CONNECT headers",
        ));
    }
    let text = std::str::from_utf8(headers)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid CONNECT headers"))?;
    let request_line = text
        .lines()
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing CONNECT line"))?;
    let mut fields = request_line.split(' ');
    let method = fields.next();
    let authority = fields.next();
    let version = fields.next();
    if method != Some("CONNECT")
        || !matches!(version, Some("HTTP/1.0" | "HTTP/1.1"))
        || fields.next().is_some()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid CONNECT",
        ));
    }
    authority
        .map(str::to_owned)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing authority"))
}

fn allowed_connect_authority(authority: &str, allowed_host: &str) -> bool {
    if allowed_host.contains(':') || authority.bytes().filter(|byte| *byte == b':').count() != 1 {
        return false;
    }
    let expected = format!("{allowed_host}:443");
    authority.eq_ignore_ascii_case(&expected)
}

fn public_git_destinations(addresses: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    addresses
        .into_iter()
        .filter(|address| is_public_destination(address.ip()))
        .take(16)
        .collect()
}

async fn respond_proxy_error(stream: &mut TcpStream, status: u16, reason: &str) -> io::Result<()> {
    let response = proxy_error_response(status, reason);
    stream.write_all(response.as_bytes()).await
}

fn proxy_error_response(status: u16, reason: &str) -> String {
    let safe_reason: String = reason
        .chars()
        .filter(|&character| character != '\r' && character != '\n')
        .collect();
    format!("HTTP/1.1 {status} {safe_reason}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
}

async fn copy_with_limit<R, W>(reader: &mut R, writer: &mut W) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut total = 0_usize;
    let mut buffer = [0_u8; 8192];
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            writer.shutdown().await?;
            return Ok(());
        }
        total = total.saturating_add(count);
        if total > MAX_GIT_TRANSFER_BYTES_PER_DIRECTION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "restricted Git transfer limit exceeded",
            ));
        }
        writer.write_all(&buffer[..count]).await?;
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "test-support")]
    use super::TEST_PI_FIXTURE_REPOSITORY_URL;
    use super::{
        GitConnectProxy, PILOT_REPOSITORY_URL, PreparedWorkspace, RepositoryPolicy,
        TESTACODA_README_NEW_LINE, TESTACODA_README_OLD_LINE, TESTACODA_REPOSITORY_URL,
        TESTACODA_TASK_PROMPT, WorkspaceError, WorkspaceIdentity, allowed_connect_authority,
        is_public_destination, parse_ls_remote_result, parse_proxy_connect_request,
        prepare_worker_access, proxy_error_response, public_git_destinations, read_bounded_output,
        validate_repository_tree,
    };
    use fossil_core::queue::SoyuzRunRequest;
    use serde_json::json;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::process::{Command, Stdio};
    use tempfile::tempdir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    #[test]
    fn api_link_replacement_requires_one_complete_line() {
        let old = "See docs/api.md for response details.";
        let new = "See [docs/api.md](docs/api.md) for response details.";
        assert_eq!(
            super::replace_exact_line(&format!("x\n{old}\n"), old, new).unwrap(),
            format!("x\n{new}\n")
        );
        assert!(super::replace_exact_line(&format!("prefix {old}\n"), old, new).is_err());
        assert!(super::replace_exact_line(&format!("{old}\n{old}\n"), old, new).is_err());
        assert!(super::replace_exact_line(&format!("{old}\n{new}\n"), old, new).is_err());
    }

    #[test]
    fn api_link_pr_policy_is_separate_and_rejects_scope_expansion() {
        assert_eq!(super::TestacodaPrPolicy::ApiV3.version(), "testacoda-pr-v3");
        assert_eq!(
            super::TestacodaPrPolicy::ApiV3.prompt(),
            super::TESTACODA_API_TASK_PROMPT
        );
        let mut task = request(TESTACODA_REPOSITORY_URL, "main", "pr");
        task.task_prompt = Some(super::TESTACODA_API_TASK_PROMPT.to_owned());
        task.changed_files_allowlist = Some(vec!["README.md".to_owned()]);
        task.max_diff_bytes = Some(super::TESTACODA_PR_MAX_DIFF_BYTES);
        assert!(super::testacoda_pr_v2_request_matches(&task));
        assert!(!super::testacoda_pr_request_matches(&task));
        for change in 0..6 {
            let mut denied = task.clone();
            match change {
                0 => denied.task_prompt = Some(TESTACODA_TASK_PROMPT.to_owned()),
                1 => denied.git_ref = "other".to_owned(),
                2 => denied.publish_mode = fossil_core::queue::PublishMode::None,
                3 => {
                    denied.changed_files_allowlist = Some(vec!["README.md".into(), "other".into()])
                }
                4 => denied.validation_commands = Some(vec!["arbitrary".into()]),
                _ => denied.max_diff_bytes = Some(super::TESTACODA_PR_MAX_DIFF_BYTES + 1),
            }
            assert!(!super::testacoda_pr_v2_request_matches(&denied));
        }
    }

    #[test]
    fn portfolio_policy_is_separate_and_requires_the_exact_line() {
        let old = super::TESTACODA_PORTFOLIO_OLD_LINE;
        let new = super::TESTACODA_PORTFOLIO_NEW_LINE;
        let policy = super::TestacodaPrPolicy::PortfolioV4;
        assert_eq!(policy.version(), "testacoda-pr-v4");
        assert_eq!(
            super::replace_exact_line(&format!("# Testacoda\n{old}\n"), old, new).unwrap(),
            format!("# Testacoda\n{new}\n")
        );
        assert!(super::replace_exact_line(&format!("{old}\n{old}\n"), old, new).is_err());
        assert!(super::replace_exact_line(&format!("{old}\n{new}\n"), old, new).is_err());
        let mut task = request(TESTACODA_REPOSITORY_URL, "main", "pr");
        task.task_prompt = Some(policy.prompt().to_owned());
        task.changed_files_allowlist = Some(vec!["README.md".to_owned()]);
        task.max_diff_bytes = Some(super::TESTACODA_PR_MAX_DIFF_BYTES);
        assert!(policy.matches(&task));
        assert!(!super::TestacodaPrPolicy::ApiV3.matches(&task));
        task.validation_commands = Some(vec!["arbitrary".into()]);
        assert!(!policy.matches(&task));
    }

    fn request(repository_url: &str, git_ref: &str, publish_mode: &str) -> SoyuzRunRequest {
        serde_json::from_value(json!({
            "repoUrl": repository_url,
            "ref": git_ref,
            "taskPrompt": "Update the designated test function.",
            "taskMode": "patch",
            "publishMode": publish_mode
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn trusted_testacoda_validation_accepts_only_the_exact_readme_replacement() {
        let directory = tempdir().unwrap();
        let workspace_root = directory.path().join("workspaces");
        std::fs::create_dir(&workspace_root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&workspace_root, std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let source = directory.path().join("source");
        std::fs::create_dir(&source).unwrap();

        fn git(cwd: &std::path::Path, args: &[&str]) -> String {
            let output = Command::new("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        }

        git(&source, &["init", "--quiet", "-b", "main"]);
        git(&source, &["config", "user.name", "Rusty Fossil Test"]);
        git(&source, &["config", "user.email", "test@example.invalid"]);
        let base = format!(
            "# Testacoda\n\n{TESTACODA_README_OLD_LINE}\nSee docs/api.md for response details.\n"
        );
        std::fs::write(source.join("README.md"), base).unwrap();
        git(&source, &["add", "README.md"]);
        git(&source, &["commit", "--quiet", "-m", "seed README"]);
        let commit = git(&source, &["rev-parse", "HEAD"]);

        let policy = RepositoryPolicy::new(&workspace_root, [TESTACODA_REPOSITORY_URL]).unwrap();
        let mut task = request(TESTACODA_REPOSITORY_URL, "main", "none");
        task.task_prompt = Some(TESTACODA_TASK_PROMPT.to_owned());
        let identity = WorkspaceIdentity::new();
        let workspace = policy
            .prepare_local_fixture_for_test(&task, &source, &commit, identity.clone())
            .await
            .unwrap();
        let blob = git(&source, &["rev-parse", "HEAD:README.md"]);
        assert!(
            policy
                .verify_testacoda_api_base_for(&workspace, &commit, &blob)
                .await
                .is_ok()
        );
        assert!(
            policy
                .verify_testacoda_api_base_for(&workspace, &"a".repeat(40), &blob)
                .await
                .is_err()
        );
        assert!(
            policy
                .verify_testacoda_api_base_for(&workspace, &commit, &"b".repeat(40))
                .await
                .is_err()
        );
        let expected = format!(
            "# Testacoda\n\n{}\nSee docs/api.md for response details.\n",
            TESTACODA_README_NEW_LINE
        );
        std::fs::write(workspace.path.join("README.md"), &expected).unwrap();
        let changes = policy
            .validate_testacoda_readme_change(&workspace)
            .await
            .unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "README.md");

        std::fs::write(
            workspace.path.join("README.md"),
            format!("{expected}Unexpected extra edit.\n"),
        )
        .unwrap();
        assert!(matches!(
            policy.validate_testacoda_readme_change(&workspace).await,
            Err(WorkspaceError::UnsupportedWorkspaceChange)
        ));
        let api = format!(
            "# Testacoda\n\n{TESTACODA_README_OLD_LINE}\nSee [docs/api.md](docs/api.md) for response details.\n"
        );
        std::fs::write(workspace.path.join("README.md"), &api).unwrap();
        assert!(
            policy
                .validate_testacoda_readme_change(&workspace)
                .await
                .is_err()
        );
        assert!(
            policy
                .validate_testacoda_readme_change_for(&workspace, super::TestacodaPrPolicy::ApiV2)
                .await
                .is_ok()
        );
        std::fs::write(
            workspace.path.join("README.md"),
            format!("{api}Extra edit.\n"),
        )
        .unwrap();
        assert!(
            policy
                .validate_testacoda_readme_change_for(&workspace, super::TestacodaPrPolicy::ApiV2)
                .await
                .is_err()
        );
        policy.cleanup(&identity).unwrap();
    }

    fn policy(root: &std::path::Path) -> RepositoryPolicy {
        let workspace_root = root.join("private-workspaces");
        std::fs::create_dir(&workspace_root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&workspace_root, std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        RepositoryPolicy::pilot(workspace_root).unwrap()
    }

    fn git(cwd: &std::path::Path, args: &[&str]) -> String {
        let output = super::local_git_command(cwd).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn auto_maintenance_argvs(trace_path: &std::path::Path, git_version: &str) -> Vec<Vec<String>> {
        std::fs::read_to_string(trace_path)
            .unwrap_or_else(|error| {
                panic!("{git_version} did not produce a readable Git Trace2 log: {error}")
            })
            .lines()
            .enumerate()
            .filter_map(|(line_number, line)| {
                let event: serde_json::Value = serde_json::from_str(line).unwrap_or_else(|error| {
                    panic!(
                        "invalid Git Trace2 JSON on line {}: {error}",
                        line_number + 1
                    )
                });
                if event.get("event").and_then(serde_json::Value::as_str) != Some("child_start") {
                    return None;
                }
                let argv = event.get("argv")?.as_array()?;
                let argv = argv
                    .iter()
                    .map(serde_json::Value::as_str)
                    .collect::<Option<Vec<_>>>()?
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                let maintenance_run = argv
                    .windows(3)
                    .any(|args| args == ["maintenance", "run", "--auto"]);
                let gc_auto = argv.windows(2).any(|args| args == ["gc", "--auto"]);
                (maintenance_run || gc_auto).then_some(argv)
            })
            .collect()
    }

    async fn traced_git_commit(
        mut command: tokio::process::Command,
        trace_path: &std::path::Path,
        description: &str,
    ) {
        assert!(
            !trace_path.exists(),
            "{description} requires a fresh Git Trace2 path"
        );
        command
            .env("GIT_TRACE2_EVENT", trace_path)
            .args(["commit", "--quiet", "-m", description])
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(10), command.output())
            .await
            .unwrap_or_else(|_| panic!("{description} Git commit timed out"))
            .unwrap_or_else(|error| panic!("{description} Git commit could not run: {error}"));
        assert!(
            output.status.success(),
            "{description} Git commit failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn stage_auto_maintenance_commit(cwd: &std::path::Path) {
        git(cwd, &["config", "maintenance.auto", "true"]);
        git(cwd, &["config", "gc.auto", "1"]);
        std::fs::write(cwd.join("tracked.txt"), "worker output\n").unwrap();
        git(cwd, &["add", "tracked.txt"]);
    }

    fn prepared_git_workspace(policy: &RepositoryPolicy) -> (PreparedWorkspace, WorkspaceIdentity) {
        let identity = WorkspaceIdentity::new();
        let path = policy.workspace_path(&identity);
        std::fs::create_dir(&path).unwrap();
        git(&path, &["init", "--quiet"]);
        git(&path, &["config", "user.name", "Rusty Fossil Tests"]);
        git(&path, &["config", "user.email", "tests@example.invalid"]);
        (
            PreparedWorkspace {
                identity: identity.clone(),
                path: path.clone(),
                repository_url: PILOT_REPOSITORY_URL.to_owned(),
                authorized_git_ref: "main".to_owned(),
                resolved_commit: String::new(),
            },
            identity,
        )
    }

    #[tokio::test]
    async fn workspace_change_inspection_returns_add_modify_delete_and_pinned_blobs() {
        let directory = tempdir().unwrap();
        let policy = policy(directory.path());
        let (mut workspace, _) = prepared_git_workspace(&policy);
        std::fs::write(workspace.path.join("modified.txt"), "before\n").unwrap();
        std::fs::write(workspace.path.join("deleted.txt"), "remove me\n").unwrap();
        std::fs::write(workspace.path.join(".gitignore"), "ignored.log\n").unwrap();
        git(
            &workspace.path,
            &["add", "modified.txt", "deleted.txt", ".gitignore"],
        );
        git(&workspace.path, &["commit", "--quiet", "-m", "fixture"]);
        workspace.resolved_commit = git(&workspace.path, &["rev-parse", "HEAD"]);

        std::fs::write(workspace.path.join("modified.txt"), "after\n").unwrap();
        std::fs::remove_file(workspace.path.join("deleted.txt")).unwrap();
        std::fs::write(workspace.path.join("added.txt"), "new file\n").unwrap();
        std::fs::write(workspace.path.join("ignored.log"), "ignored but real\n").unwrap();
        prepare_worker_access(&workspace.path).unwrap();

        let changes = policy.inspect_changes(&workspace).await.unwrap();

        assert_eq!(
            changes
                .iter()
                .map(|change| change.path.as_str())
                .collect::<Vec<_>>(),
            ["added.txt", "deleted.txt", "ignored.log", "modified.txt"]
        );
        assert_eq!(changes[0].status, 'A');
        assert_eq!(changes[0].new_mode, "100644");
        assert_eq!(changes[1].status, 'D');
        assert_eq!(changes[1].old_mode, "100644");
        assert_eq!(changes[1].old_blob_sha.len(), 40);
        assert_eq!(changes[2].status, 'A');
        assert_eq!(changes[3].status, 'M');
        assert_ne!(changes[3].old_blob_sha, changes[3].new_blob_sha);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn workspace_change_inspection_does_not_run_repository_clean_filters() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempdir().unwrap();
        let policy = policy(directory.path());
        let (mut workspace, _) = prepared_git_workspace(&policy);
        std::fs::write(workspace.path.join("tracked.txt"), "base\n").unwrap();
        std::fs::write(
            workspace.path.join(".gitattributes"),
            "*.txt filter=worker\n",
        )
        .unwrap();
        git(&workspace.path, &["add", "tracked.txt", ".gitattributes"]);
        git(&workspace.path, &["commit", "--quiet", "-m", "fixture"]);
        workspace.resolved_commit = git(&workspace.path, &["rev-parse", "HEAD"]);

        let sentinel = directory.path().join("filter-ran");
        let script = directory.path().join("clean-filter.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\ncat\n", sentinel.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        git(
            &workspace.path,
            &[
                "config",
                "filter.worker.clean",
                &format!("sh {}", script.display()),
            ],
        );
        std::fs::write(workspace.path.join("tracked.txt"), "worker output\n").unwrap();
        prepare_worker_access(&workspace.path).unwrap();

        let changes = policy.inspect_changes(&workspace).await.unwrap();

        assert_eq!(changes.len(), 1);
        assert!(!sentinel.exists(), "repository clean filter was executed");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn workspace_git_commands_disable_auto_maintenance_before_freeze() {
        let directory = tempdir().unwrap();
        let policy = policy(directory.path());
        let (mut workspace, _) = prepared_git_workspace(&policy);
        std::fs::write(workspace.path.join("tracked.txt"), "base\n").unwrap();
        git(&workspace.path, &["add", "tracked.txt"]);
        git(&workspace.path, &["commit", "--quiet", "-m", "base"]);
        workspace.resolved_commit = git(&workspace.path, &["rev-parse", "HEAD"]);

        let positive_control = directory.path().join("positive-control");
        std::fs::create_dir(&positive_control).unwrap();
        git(&positive_control, &["init", "--quiet"]);
        git(
            &positive_control,
            &["config", "user.name", "Rusty Fossil Tests"],
        );
        git(
            &positive_control,
            &["config", "user.email", "tests@example.invalid"],
        );
        std::fs::write(positive_control.join("tracked.txt"), "base\n").unwrap();
        git(&positive_control, &["add", "tracked.txt"]);
        git(&positive_control, &["commit", "--quiet", "-m", "base"]);
        stage_auto_maintenance_commit(&positive_control);

        let mut unguarded = Command::new("git");
        unguarded
            .current_dir(&positive_control)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
            .env("HOME", "/")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CEILING_DIRECTORIES", directory.path())
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .arg("-c")
            .arg("core.hooksPath=/dev/null");
        let git_version = Command::new("git")
            .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
            .arg("--version")
            .output()
            .expect("git --version must work for the positive control");
        assert!(git_version.status.success());
        let git_version = String::from_utf8_lossy(&git_version.stdout)
            .trim()
            .to_owned();
        let positive_trace = directory.path().join("positive-control-trace.json");
        traced_git_commit(
            tokio::process::Command::from(unguarded),
            &positive_trace,
            "unguarded positive control",
        )
        .await;
        let positive_argvs = auto_maintenance_argvs(&positive_trace, &git_version);
        assert!(
            !positive_argvs.is_empty(),
            "{git_version} did not emit a Trace2 child_start argv for automatic `git maintenance run --auto` or `git gc --auto` in the unguarded disposable positive control; this Git behavior is not covered by the regression"
        );

        stage_auto_maintenance_commit(&workspace.path);
        let policy_trace = directory.path().join("policy-command-trace.json");
        traced_git_commit(
            policy.git_command(&workspace.path, None),
            &policy_trace,
            "workspace policy command",
        )
        .await;
        let policy_argvs = auto_maintenance_argvs(&policy_trace, &git_version);
        assert!(
            policy_argvs.is_empty(),
            "{git_version} started automatic maintenance through RepositoryPolicy::git_command: {policy_argvs:?}"
        );

        let local_control = directory.path().join("local-command-control");
        std::fs::create_dir(&local_control).unwrap();
        git(&local_control, &["init", "--quiet"]);
        git(
            &local_control,
            &["config", "user.name", "Rusty Fossil Tests"],
        );
        git(
            &local_control,
            &["config", "user.email", "tests@example.invalid"],
        );
        std::fs::write(local_control.join("tracked.txt"), "base\n").unwrap();
        git(&local_control, &["add", "tracked.txt"]);
        git(&local_control, &["commit", "--quiet", "-m", "base"]);
        stage_auto_maintenance_commit(&local_control);
        let local_trace = directory.path().join("local-command-trace.json");
        traced_git_commit(
            tokio::process::Command::from(super::local_git_command(&local_control)),
            &local_trace,
            "local workspace command",
        )
        .await;
        let local_argvs = auto_maintenance_argvs(&local_trace, &git_version);
        assert!(
            local_argvs.is_empty(),
            "{git_version} started automatic maintenance through local_git_command: {local_argvs:?}"
        );

        assert_eq!(
            git(
                &workspace.path,
                &["config", "--local", "--get", "maintenance.auto"]
            ),
            "true",
            "the per-command maintenance override must not persist in repository config"
        );
        assert_eq!(
            git(&workspace.path, &["config", "--local", "--get", "gc.auto"]),
            "1",
            "the per-command legacy auto-gc override must not persist in repository config"
        );
        assert_eq!(
            git(
                &local_control,
                &["config", "--local", "--get", "maintenance.auto"]
            ),
            "true",
            "the local command override must not persist in repository config"
        );
        assert_eq!(
            git(&local_control, &["config", "--local", "--get", "gc.auto"]),
            "1",
            "the local legacy auto-gc override must not persist in repository config"
        );

        prepare_worker_access(&workspace.path).unwrap();
        assert!(matches!(
            policy.inspect_changes(&workspace).await,
            Err(WorkspaceError::WorkspaceHeadChanged)
        ));
    }

    #[tokio::test]
    async fn workspace_change_inspection_rejects_a_moved_head() {
        let directory = tempdir().unwrap();
        let policy = policy(directory.path());
        let (mut workspace, _) = prepared_git_workspace(&policy);
        std::fs::write(workspace.path.join("tracked.txt"), "base\n").unwrap();
        git(&workspace.path, &["add", "tracked.txt"]);
        git(&workspace.path, &["commit", "--quiet", "-m", "fixture"]);
        workspace.resolved_commit = git(&workspace.path, &["rev-parse", "HEAD"]);
        std::fs::write(workspace.path.join("tracked.txt"), "changed\n").unwrap();
        git(&workspace.path, &["add", "tracked.txt"]);
        git(
            &workspace.path,
            &[
                "commit",
                "--quiet",
                "-m",
                "must not publish a worker commit",
            ],
        );
        prepare_worker_access(&workspace.path).unwrap();

        assert!(matches!(
            policy.inspect_changes(&workspace).await,
            Err(WorkspaceError::WorkspaceHeadChanged)
        ));
    }

    #[tokio::test]
    async fn restore_prepared_workspace_accepts_dirty_files_but_keeps_base_identity() {
        let directory = tempdir().unwrap();
        let policy = policy(directory.path());
        let (mut workspace, identity) = prepared_git_workspace(&policy);
        std::fs::write(workspace.path.join("tracked.txt"), "base\n").unwrap();
        git(&workspace.path, &["add", "tracked.txt"]);
        git(&workspace.path, &["commit", "--quiet", "-m", "fixture"]);
        workspace.resolved_commit = git(&workspace.path, &["rev-parse", "HEAD"]);
        git(
            &workspace.path,
            &["remote", "add", "origin", PILOT_REPOSITORY_URL],
        );
        std::fs::write(workspace.path.join("tracked.txt"), "result\n").unwrap();
        prepare_worker_access(&workspace.path).unwrap();

        let restored = policy
            .restore_prepared_workspace(
                identity,
                PILOT_REPOSITORY_URL,
                "main",
                &workspace.resolved_commit,
            )
            .await
            .unwrap();

        assert_eq!(restored.path(), workspace.path);
        assert_eq!(restored.resolved_commit(), workspace.resolved_commit);
        assert_eq!(policy.inspect_changes(&restored).await.unwrap().len(), 1);
    }

    #[test]
    fn authorizes_only_the_pilot_repository_and_non_publishing_patch_requests() {
        let directory = tempdir().unwrap();
        let policy = policy(directory.path());
        let approved = policy
            .authorize_request(&request(PILOT_REPOSITORY_URL, "main", "none"))
            .unwrap();

        assert_eq!(approved.repository_url(), PILOT_REPOSITORY_URL);
        assert_eq!(approved.authorized_git_ref(), "main");
        assert_eq!(approved.fetch_ref(), "refs/heads/main");

        assert!(matches!(
            policy.authorize_request(&request(
                "https://github.com/another-owner/another-repository",
                "main",
                "none"
            )),
            Err(WorkspaceError::RepositoryNotApproved)
        ));
        assert!(matches!(
            policy.authorize_request(&request(PILOT_REPOSITORY_URL, "main", "branch")),
            Err(WorkspaceError::PublishModeNotAllowed)
        ));
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn pi_fixture_repository_is_the_requested_rusty_fossil_repository() {
        assert_eq!(
            TEST_PI_FIXTURE_REPOSITORY_URL,
            "https://github.com/CyanAutomation/rusty-fossil"
        );
        assert_ne!(TEST_PI_FIXTURE_REPOSITORY_URL, PILOT_REPOSITORY_URL);
    }

    #[test]
    fn rejects_inspect_and_missing_prompt_requests() {
        let directory = tempdir().unwrap();
        let policy = policy(directory.path());
        let inspect: SoyuzRunRequest = serde_json::from_value(json!({
            "repoUrl": PILOT_REPOSITORY_URL,
            "ref": "main",
            "taskPrompt": "Inspect this repository carefully.",
            "taskMode": "inspect",
            "publishMode": "none"
        }))
        .unwrap();
        assert!(matches!(
            policy.authorize_request(&inspect),
            Err(WorkspaceError::TaskModeNotAllowed)
        ));

        let startup_check: SoyuzRunRequest = serde_json::from_value(json!({
            "repoUrl": PILOT_REPOSITORY_URL,
            "ref": "main",
            "startupCheck": true,
            "taskMode": "patch",
            "publishMode": "none"
        }))
        .unwrap();
        assert!(matches!(
            policy.authorize_request(&startup_check),
            Err(WorkspaceError::MissingTaskPrompt)
        ));
    }

    #[test]
    fn rejects_credentialed_non_https_and_noncanonical_repository_urls() {
        let directory = tempdir().unwrap();
        let policy = policy(directory.path());
        for repository_url in [
            "http://github.com/CyanAutomation/somatic",
            "https://user:secret@github.com/CyanAutomation/somatic",
            "https://github.com/CyanAutomation/somatic?redirect=example.com",
            "https://github.com/CyanAutomation/somatic#fragment",
            "https://github.com/CyanAutomation/somatic/",
        ] {
            assert!(
                policy
                    .authorize_request(&request(repository_url, "main", "none"))
                    .is_err(),
                "unexpectedly accepted {repository_url}"
            );
        }
    }

    #[test]
    fn rejects_ip_literal_repositories_including_ipv6() {
        let root = tempdir().unwrap();
        let workspace_root = root.path().join("workspace");
        std::fs::create_dir(&workspace_root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&workspace_root, std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }

        for repository_url in [
            "https://127.0.0.1/CyanAutomation/somatic",
            "https://[::1]/CyanAutomation/somatic",
            "https://[fe80::1]/CyanAutomation/somatic",
        ] {
            assert!(
                RepositoryPolicy::new(&workspace_root, [repository_url]).is_err(),
                "accepted IP-literal repository {repository_url}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_workspace_root_readable_by_other_users() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempdir().unwrap();
        let workspace_root = directory.path().join("shared-workspaces");
        std::fs::create_dir(&workspace_root).unwrap();
        std::fs::set_permissions(&workspace_root, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(matches!(
            RepositoryPolicy::pilot(workspace_root),
            Err(WorkspaceError::UnsafeWorkspaceRootPermissions)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_workspace_root_that_is_inside_a_git_repository() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempdir().unwrap();
        let workspace_root = directory.path().join("workspaces");
        std::fs::create_dir(&workspace_root).unwrap();
        std::fs::set_permissions(&workspace_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir(workspace_root.join(".git")).unwrap();

        assert!(matches!(
            RepositoryPolicy::pilot(workspace_root),
            Err(WorkspaceError::InvalidWorkspaceRoot)
        ));
    }

    #[test]
    fn rejects_refspec_injection_and_non_branch_refs() {
        let directory = tempdir().unwrap();
        let policy = policy(directory.path());
        for git_ref in [
            "-upload-pack=evil",
            "main:refs/heads/evil",
            "refs/tags/v1",
            "main..other",
            "main@{yesterday}",
            "feature//branch",
            "feature\\branch",
            "main.lock",
        ] {
            assert!(
                policy
                    .authorize_request(&request(PILOT_REPOSITORY_URL, git_ref, "none"))
                    .is_err(),
                "unexpectedly accepted ref {git_ref}"
            );
        }
    }

    #[test]
    fn accepts_only_a_single_exact_advertised_branch_commit() {
        let commit = "a".repeat(40);
        assert_eq!(
            parse_ls_remote_result(
                format!("{commit}\trefs/heads/main\n").as_bytes(),
                "refs/heads/main"
            )
            .unwrap(),
            commit
        );
        assert!(
            parse_ls_remote_result(
                format!("{commit}\trefs/heads/main-extra\n").as_bytes(),
                "refs/heads/main"
            )
            .is_err()
        );
        assert!(
            parse_ls_remote_result(
                format!("{commit}\trefs/heads/main\n{commit}\trefs/heads/main\n").as_bytes(),
                "refs/heads/main"
            )
            .is_err()
        );
    }

    #[test]
    fn recovery_requires_the_persisted_identity_to_match_the_canonical_request() {
        let directory = tempdir().unwrap();
        let policy = policy(directory.path());
        let request = request(PILOT_REPOSITORY_URL, "main", "none");
        let commit = "a".repeat(40);
        let restored = policy
            .restore_for_request(&request, PILOT_REPOSITORY_URL, "main", &commit)
            .unwrap();
        assert_eq!(restored.resolved_commit(), commit);
        assert!(matches!(
            policy.restore_for_request(
                &request,
                "https://github.com/another-owner/another-repository",
                "main",
                &commit
            ),
            Err(WorkspaceError::RepositoryNotApproved)
        ));
        assert!(matches!(
            policy.restore_for_request(&request, PILOT_REPOSITORY_URL, "release", &commit),
            Err(WorkspaceError::RepositoryNotApproved)
        ));
    }

    #[test]
    fn rejects_private_loopback_link_local_and_metadata_destinations() {
        for address in [
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            "fc00::1".parse().unwrap(),
            "fe80::1".parse().unwrap(),
            "2001:db8::1".parse().unwrap(),
            "2001:0001:0001::1".parse().unwrap(),
            "3fff::1".parse().unwrap(),
            "3fff:0100::1".parse().unwrap(),
        ] {
            assert!(!is_public_destination(address), "accepted {address}");
        }
        assert!(is_public_destination(IpAddr::V4(Ipv4Addr::new(
            140, 82, 112, 4
        ))));
        assert!(is_public_destination(
            "2606:50c0:8000::153".parse().unwrap()
        ));
        assert!(is_public_destination("2001:0200::1".parse().unwrap()));
    }

    #[test]
    fn restricts_git_connect_proxy_to_one_https_host() {
        assert!(allowed_connect_authority("github.com:443", "github.com"));
        assert!(allowed_connect_authority("GITHUB.COM:443", "github.com"));
        for denied in [
            "github.com:80",
            "api.github.com:443",
            "127.0.0.1:443",
            "github.com.:443",
            "github.com:443:extra",
        ] {
            assert!(!allowed_connect_authority(denied, "github.com"));
        }
        assert!(!allowed_connect_authority(
            "github.com:8080:443",
            "github.com:8080"
        ));
    }

    #[test]
    fn proxy_error_reason_cannot_inject_response_headers() {
        let response = proxy_error_response(403, "Forbidden\r\nX-Injected: yes");
        assert_eq!(
            response,
            "HTTP/1.1 403 ForbiddenX-Injected: yes\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        );
    }

    #[tokio::test]
    async fn rejects_git_stdout_over_its_bound() {
        let (mut writer, mut reader) = tokio::io::duplex(16);
        writer.write_all(b"four").await.unwrap();
        assert!(matches!(
            read_bounded_output(&mut reader, 3).await,
            Err(WorkspaceError::GitOutputTooLarge)
        ));
    }

    #[test]
    fn parses_bounded_connect_headers_and_rejects_malformed_lines() {
        assert_eq!(
            parse_proxy_connect_request(
                b"CONNECT github.com:443 HTTP/1.1\r\nHost: github.com:443\r\n\r\n"
            )
            .unwrap(),
            "github.com:443"
        );
        assert!(parse_proxy_connect_request(b"CONNECT  github.com:443 HTTP/1.1\r\n\r\n").is_err());
        assert!(parse_proxy_connect_request(b"GET https://github.com/ HTTP/1.1\r\n\r\n").is_err());
        assert!(parse_proxy_connect_request(&vec![b'a'; 8193]).is_err());
    }

    #[test]
    fn filters_private_git_destinations_and_caps_dns_answers() {
        let addresses = (1..=20)
            .map(|octet| SocketAddr::from(([140, 82, 112, octet], 443)))
            .chain([
                SocketAddr::from(([127, 0, 0, 1], 443)),
                SocketAddr::from(([169, 254, 169, 254], 443)),
            ]);
        let filtered = public_git_destinations(addresses);
        assert_eq!(filtered.len(), 16);
        assert!(
            filtered
                .iter()
                .all(|address| is_public_destination(address.ip()))
        );
    }

    #[tokio::test]
    #[ignore = "requires loopback socket binding; run in a network-enabled environment"]
    async fn live_connect_proxy_denies_unapproved_destinations() {
        let proxy = GitConnectProxy::start("github.com".to_owned())
            .await
            .unwrap();
        let mut client = TcpStream::connect(proxy.address).await.unwrap();
        client
            .write_all(b"CONNECT 169.254.169.254:443 HTTP/1.1\r\nHost: 169.254.169.254:443\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        assert!(response.starts_with(b"HTTP/1.1 403 Forbidden\r\n"));
    }

    #[test]
    fn rejects_symlink_submodule_and_traversal_tree_entries() {
        for unsafe_entry in [
            b"120000 blob aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 1\tlink\0".as_slice(),
            b"160000 commit aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa -\tsubmodule\0".as_slice(),
            b"100644 blob aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 1\t../escape\0".as_slice(),
            b"100644 blob aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 1\tabsolute\\path\0".as_slice(),
        ] {
            assert!(matches!(
                validate_repository_tree(unsafe_entry),
                Err(WorkspaceError::UnsafeRepositoryTree)
            ));
        }
        assert!(
            validate_repository_tree(
                b"100644 blob aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 12\tsrc/lib.rs\0"
            )
            .is_ok()
        );
    }

    #[test]
    fn workspace_id_is_an_opaque_safe_single_path_component() {
        let id = WorkspaceIdentity::new();
        assert!(id.as_str().starts_with("wsp_"));
        assert_eq!(WorkspaceIdentity::parse(id.as_str()).unwrap(), id);
        for invalid in ["../outside", "wsp_../outside", "wsp_not-a-uuid"] {
            assert!(WorkspaceIdentity::parse(invalid).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_rejects_workspace_symlink_escape() {
        use std::os::unix::fs::symlink;

        let root = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let identity = WorkspaceIdentity::new();
        let policy = policy(root.path());
        let outside_file = outside.path().join("keep.txt");
        std::fs::write(&outside_file, "preserve").unwrap();
        symlink(outside.path(), policy.workspace_path(&identity)).unwrap();

        assert!(matches!(
            policy.cleanup(&identity),
            Err(WorkspaceError::UnsafeCleanupTarget)
        ));
        assert_eq!(std::fs::read_to_string(outside_file).unwrap(), "preserve");
    }

    #[cfg(feature = "test-support")]
    #[tokio::test]
    async fn local_fixture_checkout_and_prompt_are_pinned_reusable_and_cleanable() {
        use std::fs;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::path::Path;
        use std::process::Command;

        fn git(cwd: &Path, args: &[&str]) -> String {
            let output = Command::new("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        }

        let directory = tempdir().unwrap();
        let source = directory.path().join("fixture-source");
        fs::create_dir(&source).unwrap();
        git(&source, &["init", "--quiet", "-b", "main"]);
        git(&source, &["config", "user.name", "Rusty Fossil Fixture"]);
        git(
            &source,
            &["config", "user.email", "fixture@example.invalid"],
        );
        fs::write(
            source.join("README.md"),
            "# Pi pilot fixture\n\nOriginal line.\n",
        )
        .unwrap();
        git(&source, &["add", "README.md"]);
        let output = Command::new("git")
            .current_dir(&source)
            .env("GIT_AUTHOR_DATE", "2026-12-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-12-01T00:00:00Z")
            .args(["commit", "--quiet", "-m", "Seed Pi pilot fixture"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let commit = git(&source, &["rev-parse", "HEAD"]);

        let policy = policy(directory.path());
        let identity = WorkspaceIdentity::new();
        let request = request(PILOT_REPOSITORY_URL, "main", "none");
        let workspace = policy
            .prepare_local_fixture_for_test(&request, &source, &commit, identity.clone())
            .await
            .unwrap();
        assert_eq!(workspace.resolved_commit(), commit);
        let workspace_metadata = fs::metadata(&workspace.path).unwrap();
        let workspace_mode = workspace_metadata.permissions().mode() & 0o7777;
        assert_eq!(workspace_mode & 0o770, 0o770);
        assert_eq!(workspace_mode & 0o007, 0);
        assert!(matches!(workspace_mode & !0o777, 0 | 0o2000));
        assert_eq!(workspace_metadata.uid(), unsafe { libc::geteuid() });
        assert_eq!(workspace_metadata.gid(), unsafe { libc::getegid() });
        assert_eq!(
            fs::metadata(&policy.workspace_root)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let readme_metadata = fs::metadata(workspace.path.join("README.md")).unwrap();
        assert_eq!(readme_metadata.permissions().mode() & 0o777, 0o660);
        assert_eq!(readme_metadata.gid(), unsafe { libc::getegid() });
        assert_readonly_git_metadata(&workspace.path.join(".git"));
        assert_eq!(
            git(
                &workspace.path,
                &["config", "--local", "--get", "remote.origin.url"]
            ),
            PILOT_REPOSITORY_URL
        );

        let prompt = "Edit only README.md and replace the original line.\n";
        let payload = policy.stage_prompt_for_test(&identity, prompt).unwrap();
        assert_eq!(payload.byte_count, prompt.len());
        assert_eq!(fs::read(&payload.path).unwrap(), prompt.as_bytes());
        assert_eq!(
            fs::metadata(&payload.path).unwrap().permissions().mode() & 0o222,
            0
        );

        fs::write(
            workspace.path.join("README.md"),
            "# Pi pilot fixture\n\nUpdated by the real Pi worker.\n",
        )
        .unwrap();
        let changes = policy.inspect_changes(&workspace).await.unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "README.md");
        assert_eq!(changes[0].status, 'M');
        assert_eq!(
            fs::read_to_string(workspace.path.join("README.md")).unwrap(),
            "# Pi pilot fixture\n\nUpdated by the real Pi worker.\n"
        );

        policy.cleanup(&identity).unwrap();
        assert!(!policy.workspace_path(&identity).exists());
        assert!(!payload.path.exists());
    }

    #[cfg(feature = "test-support")]
    fn assert_readonly_git_metadata(root: &std::path::Path) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        fn visit(path: &std::path::Path) {
            let metadata = std::fs::symlink_metadata(path).unwrap();
            let mode = metadata.permissions().mode() & 0o7777;
            assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
            assert_eq!(metadata.gid(), unsafe { libc::getegid() });
            assert_eq!(mode & 0o222, 0, "writable Git metadata: {}", path.display());
            assert_eq!(
                mode & 0o007,
                0,
                "world-accessible Git metadata: {}",
                path.display()
            );
            if metadata.is_dir() {
                assert_eq!(
                    mode & 0o050,
                    0o050,
                    "worker cannot read Git directory: {}",
                    path.display()
                );
                for entry in std::fs::read_dir(path).unwrap() {
                    visit(&entry.unwrap().path());
                }
            } else {
                assert!(
                    metadata.is_file(),
                    "unsupported Git metadata: {}",
                    path.display()
                );
                assert_ne!(
                    mode & 0o040,
                    0,
                    "worker cannot read Git file: {}",
                    path.display()
                );
            }
        }

        visit(root);
    }
}
