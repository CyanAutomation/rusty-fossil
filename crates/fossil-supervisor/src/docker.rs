use bollard::models::{ContainerCreateBody, HostConfig, HostConfigLogConfig};
use fossil_core::execution::SyntheticScenario;
#[cfg(feature = "test-support")]
use fossil_gateway::GatewayTokenSigner;
use fossil_storage::{ContainerLaunchRecord, WorkloadKind};
#[cfg(feature = "test-support")]
use secrecy::{ExposeSecret, SecretString};
use std::collections::HashMap;
#[cfg(feature = "test-support")]
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;
use thiserror::Error;

const MEMORY_MIB_MIN: u64 = 64;
const MEMORY_MIB_MAX: u64 = 512;
const CPU_MILLICORES_MIN: u64 = 100;
const CPU_MILLICORES_MAX: u64 = 1_000;
const PID_LIMIT_MIN: u64 = 8;
const PID_LIMIT_MAX: u64 = 64;
const TMPFS_MIB_MIN: u64 = 1;
const TMPFS_MIB_MAX: u64 = 64;
const TRUSTED_WORKER_IMAGE: &str = "ghcr.io/cyanautomation/rusty-fossil-synthetic-worker";

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DockerConfigError {
    #[error("synthetic worker image must be pinned by a sha256 digest")]
    ImageNotPinned,
    #[error("synthetic execution requires a pinned worker image")]
    ImageRequired,
    #[error("worker container creation is disabled")]
    ExecutionDisabled,
    #[error("Docker socket must be an absolute Unix socket path")]
    InvalidSocketPath,
    #[error("Docker resource limits are outside the supported safe bounds")]
    InvalidLimits,
    #[error("Docker runtime only accepts the configured synthetic workload")]
    UnsupportedWorkload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SupervisorExecutionMode {
    #[default]
    Disabled,
    Synthetic,
}

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
#[error("supervisor execution mode must be 'disabled' or 'synthetic'")]
pub struct SupervisorExecutionModeParseError;

impl FromStr for SupervisorExecutionMode {
    type Err = SupervisorExecutionModeParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "disabled" => Ok(Self::Disabled),
            "synthetic" => Ok(Self::Synthetic),
            _ => Err(SupervisorExecutionModeParseError),
        }
    }
}

impl SupervisorExecutionMode {
    pub const fn execution_enabled(self) -> bool {
        matches!(self, Self::Synthetic)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisorLimits {
    pub(crate) cpu_millicores: u64,
    pub(crate) memory_mib: u64,
    pub(crate) pid_limit: u64,
    pub(crate) temporary_storage_mib: u64,
    pub(crate) max_runtime: Duration,
    pub(crate) cancellation_grace: Duration,
    pub(crate) monitor_cadence: Duration,
    pub(crate) soyuz_unavailable_grace: Duration,
    pub(crate) max_output_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisorLimitSettings {
    pub cpu_millicores: u64,
    pub memory_mib: u64,
    pub pid_limit: u64,
    pub temporary_storage_mib: u64,
    pub max_runtime: Duration,
    pub cancellation_grace: Duration,
    pub monitor_cadence: Duration,
    pub soyuz_unavailable_grace: Duration,
    pub max_output_bytes: usize,
}

impl Default for SupervisorLimitSettings {
    fn default() -> Self {
        Self {
            cpu_millicores: 500,
            memory_mib: 256,
            pid_limit: 32,
            temporary_storage_mib: 16,
            max_runtime: Duration::from_secs(15 * 60),
            cancellation_grace: Duration::from_secs(5),
            monitor_cadence: Duration::from_millis(500),
            soyuz_unavailable_grace: Duration::from_secs(30),
            max_output_bytes: 64 * 1024,
        }
    }
}

impl SupervisorLimits {
    pub fn new(settings: SupervisorLimitSettings) -> Result<Self, DockerConfigError> {
        if !(CPU_MILLICORES_MIN..=CPU_MILLICORES_MAX).contains(&settings.cpu_millicores)
            || !(MEMORY_MIB_MIN..=MEMORY_MIB_MAX).contains(&settings.memory_mib)
            || !(PID_LIMIT_MIN..=PID_LIMIT_MAX).contains(&settings.pid_limit)
            || !(TMPFS_MIB_MIN..=TMPFS_MIB_MAX).contains(&settings.temporary_storage_mib)
            || !(Duration::from_secs(1)..=Duration::from_secs(30 * 60))
                .contains(&settings.max_runtime)
            || !(Duration::from_secs(1)..=Duration::from_secs(30))
                .contains(&settings.cancellation_grace)
            || !(Duration::from_millis(100)..=Duration::from_secs(5))
                .contains(&settings.monitor_cadence)
            || !(Duration::from_secs(1)..=Duration::from_secs(120))
                .contains(&settings.soyuz_unavailable_grace)
            || !(1024..=256 * 1024).contains(&settings.max_output_bytes)
        {
            return Err(DockerConfigError::InvalidLimits);
        }
        Ok(Self {
            cpu_millicores: settings.cpu_millicores,
            memory_mib: settings.memory_mib,
            pid_limit: settings.pid_limit,
            temporary_storage_mib: settings.temporary_storage_mib,
            max_runtime: settings.max_runtime,
            cancellation_grace: settings.cancellation_grace,
            monitor_cadence: settings.monitor_cadence,
            soyuz_unavailable_grace: settings.soyuz_unavailable_grace,
            max_output_bytes: settings.max_output_bytes,
        })
    }
}

impl Default for SupervisorLimits {
    fn default() -> Self {
        let settings = SupervisorLimitSettings::default();
        Self {
            cpu_millicores: settings.cpu_millicores,
            memory_mib: settings.memory_mib,
            pid_limit: settings.pid_limit,
            temporary_storage_mib: settings.temporary_storage_mib,
            max_runtime: settings.max_runtime,
            cancellation_grace: settings.cancellation_grace,
            monitor_cadence: settings.monitor_cadence,
            soyuz_unavailable_grace: settings.soyuz_unavailable_grace,
            max_output_bytes: settings.max_output_bytes,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DockerRuntimeConfig {
    execution_mode: SupervisorExecutionMode,
    image: Option<String>,
    socket_path: PathBuf,
    limits: SupervisorLimits,
    #[cfg(feature = "test-support")]
    pi_fixture: Option<PiFixtureRuntime>,
    #[cfg(feature = "test-support")]
    test_barrier: Option<TestBarrierConfig>,
}

#[cfg(feature = "test-support")]
#[derive(Debug, Clone)]
struct TestBarrierConfig {
    checkpoint: String,
    marker: PathBuf,
}

#[cfg(feature = "test-support")]
const TEST_BARRIER_CHECKPOINTS: &[&str] = &[
    "after_create_requested_commit",
    "after_docker_create_before_identity_commit",
    "after_container_identity_commit",
    "after_create_requested_missing_container",
    "after_start_requested_commit",
    "after_docker_start_before_running_commit",
    "while_container_running",
    "after_docker_exit_before_terminal_persist",
    "after_terminal_persist_before_cleanup",
    "after_docker_remove_before_cleanup_commit",
    "before_launch_intent_commit",
    "after_launch_intent_commit",
];

/// Inputs for the exact Docker-only Pi fixture pilot. This type and its
/// constructor are excluded from production builds.
#[cfg(feature = "test-support")]
#[derive(Debug, Clone)]
pub struct PiFixtureRuntime {
    pub workspace_root: PathBuf,
    pub fixture_repository: PathBuf,
    pub fixture_commit: String,
    pub worker_network: String,
    pub gateway_ca_certificate: PathBuf,
    pub gateway_signing_key: SecretString,
    pub gateway_auth_token: SecretString,
    pub model: String,
    pub task_prompt: String,
    pub expected_file: String,
    pub expected_contents: Vec<u8>,
    pub preserve_workspace_after_terminal: bool,
    pub test_instance_id: String,
}

impl DockerRuntimeConfig {
    pub fn new(
        image: impl Into<String>,
        socket_path: impl Into<PathBuf>,
    ) -> Result<Self, DockerConfigError> {
        Self::with_limits(image, socket_path, SupervisorLimits::default())
    }

    pub fn with_limits(
        image: impl Into<String>,
        socket_path: impl Into<PathBuf>,
        limits: SupervisorLimits,
    ) -> Result<Self, DockerConfigError> {
        let image = image.into();
        Self::with_mode(
            SupervisorExecutionMode::Synthetic,
            Some(image),
            socket_path,
            limits,
        )
    }

    pub fn disabled(
        socket_path: impl Into<PathBuf>,
        limits: SupervisorLimits,
    ) -> Result<Self, DockerConfigError> {
        Self::with_mode(SupervisorExecutionMode::Disabled, None, socket_path, limits)
    }

    pub fn with_mode(
        execution_mode: SupervisorExecutionMode,
        image: Option<String>,
        socket_path: impl Into<PathBuf>,
        limits: SupervisorLimits,
    ) -> Result<Self, DockerConfigError> {
        let image = match execution_mode {
            SupervisorExecutionMode::Disabled => None,
            SupervisorExecutionMode::Synthetic => {
                let image = image
                    .filter(|image| !image.trim().is_empty())
                    .ok_or(DockerConfigError::ImageRequired)?;
                if !is_digest_pinned_image(&image) {
                    return Err(DockerConfigError::ImageNotPinned);
                }
                Some(image)
            }
        };
        Self::build(execution_mode, image, socket_path.into(), limits)
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn with_pi_fixture_for_test(
        image_id: impl Into<String>,
        socket_path: impl Into<PathBuf>,
        limits: SupervisorLimits,
        fixture: PiFixtureRuntime,
    ) -> Result<Self, DockerConfigError> {
        let image_id = image_id.into();
        if !is_local_image_id(&image_id)
            || !fixture.workspace_root.is_absolute()
            || !fixture.fixture_repository.is_absolute()
            || !fixture.gateway_ca_certificate.is_absolute()
            || fixture.fixture_commit.len() != 40
            || !fixture
                .fixture_commit
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
            || fixture.worker_network.is_empty()
            || fixture.worker_network.len() > 64
            || !fixture
                .worker_network
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            || fixture.model != "gateway/disposable-test-model"
            || fixture.task_prompt.is_empty()
            || fixture.task_prompt.len() > 32 * 1024
            || fixture.expected_file != "README.md"
            || fixture.expected_contents.is_empty()
            || fixture.expected_contents.len() > 4096
            || fixture.test_instance_id.len() != 32
            || !fixture
                .test_instance_id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || GatewayTokenSigner::new(fixture.gateway_signing_key.clone()).is_err()
            || !valid_fixture_secret(fixture.gateway_auth_token.expose_secret())
        {
            return Err(DockerConfigError::UnsupportedWorkload);
        }
        let config = Self::build(
            SupervisorExecutionMode::Synthetic,
            Some(image_id),
            socket_path.into(),
            limits,
        )?;
        let ca_metadata = fs::symlink_metadata(&fixture.gateway_ca_certificate)
            .map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        if ca_metadata.file_type().is_symlink() || !ca_metadata.is_file() {
            return Err(DockerConfigError::UnsupportedWorkload);
        }
        Ok(Self {
            pi_fixture: Some(fixture),
            ..config
        })
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn with_test_image_id(
        image_id: impl Into<String>,
        socket_path: impl Into<PathBuf>,
        limits: SupervisorLimits,
    ) -> Result<Self, DockerConfigError> {
        let image_id = image_id.into();
        if !is_local_image_id(&image_id) {
            return Err(DockerConfigError::ImageNotPinned);
        }
        Self::build(
            SupervisorExecutionMode::Synthetic,
            Some(image_id),
            socket_path.into(),
            limits,
        )
    }

    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn with_test_barrier_for_test(
        mut self,
        checkpoint: impl Into<String>,
        marker: impl Into<PathBuf>,
    ) -> Result<Self, DockerConfigError> {
        let checkpoint = checkpoint.into();
        let marker = marker.into();
        if !TEST_BARRIER_CHECKPOINTS.contains(&checkpoint.as_str()) || !marker.is_absolute() {
            return Err(DockerConfigError::UnsupportedWorkload);
        }
        self.test_barrier = Some(TestBarrierConfig { checkpoint, marker });
        Ok(self)
    }

    fn build(
        execution_mode: SupervisorExecutionMode,
        image: Option<String>,
        socket_path: PathBuf,
        limits: SupervisorLimits,
    ) -> Result<Self, DockerConfigError> {
        if !socket_path.is_absolute()
            || socket_path.to_string_lossy().contains('\0')
            || !matches!(socket_path.to_string_lossy().as_ref(), path if path.starts_with('/'))
        {
            return Err(DockerConfigError::InvalidSocketPath);
        }
        Ok(Self {
            execution_mode,
            image,
            socket_path,
            limits,
            #[cfg(feature = "test-support")]
            pi_fixture: None,
            #[cfg(feature = "test-support")]
            test_barrier: None,
        })
    }

    pub fn image(&self) -> Option<&str> {
        self.image.as_deref()
    }

    pub const fn execution_mode(&self) -> SupervisorExecutionMode {
        self.execution_mode
    }

    pub const fn execution_enabled(&self) -> bool {
        self.execution_mode.execution_enabled()
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn limits(&self) -> SupervisorLimits {
        self.limits
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn pi_fixture(&self) -> Option<&PiFixtureRuntime> {
        self.pi_fixture.as_ref()
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn test_barrier(&self) -> Option<(&str, &Path)> {
        self.test_barrier
            .as_ref()
            .map(|barrier| (barrier.checkpoint.as_str(), barrier.marker.as_path()))
    }

    pub(crate) fn effective_policy_json(&self) -> String {
        #[cfg(feature = "test-support")]
        if let Some(fixture) = &self.pi_fixture {
            return serde_json::json!({
                "capabilities": "drop_all",
                "cpu_millicores": self.limits.cpu_millicores,
                "memory_mib": self.limits.memory_mib,
                "network_mode": fixture.worker_network,
                "no_new_privileges": true,
                "pid_limit": self.limits.pid_limit,
                "read_only_rootfs": true,
                "runtime_limit_ms": self.limits.max_runtime.as_millis(),
                "temporary_storage_mib": self.limits.temporary_storage_mib,
                "user": "65532:65532",
                "workload": "pi-coding-v1",
                "workspace_mount": "run-scoped-read-write",
                "prompt_mount": "read-only",
                "token_mount": "run-scoped-read-only",
                "gateway_ca_mount": "read-only"
            })
            .to_string();
        }
        serde_json::json!({
            "capabilities": "drop_all",
            "cancellation_grace_ms": self.limits.cancellation_grace.as_millis(),
            "cpu_millicores": self.limits.cpu_millicores,
            "max_output_bytes": self.limits.max_output_bytes,
            "memory_mib": self.limits.memory_mib,
            "network_mode": "none",
            "no_new_privileges": true,
            "pid_limit": self.limits.pid_limit,
            "read_only_rootfs": true,
            "runtime_limit_ms": self.limits.max_runtime.as_millis(),
            "temporary_storage_mib": self.limits.temporary_storage_mib,
            "user": "65532:65532"
        })
        .to_string()
    }

    pub fn container_config(
        &self,
        launch: &ContainerLaunchRecord,
    ) -> Result<ContainerCreateBody, DockerConfigError> {
        let image = self.image().ok_or(DockerConfigError::ExecutionDisabled)?;
        if launch.workload_kind == WorkloadKind::PiCodingV1 {
            #[cfg(feature = "test-support")]
            {
                return self.pi_fixture_container_config(launch, image);
            }
            #[cfg(not(feature = "test-support"))]
            {
                return Err(DockerConfigError::UnsupportedWorkload);
            }
        }
        if launch.workload_kind != WorkloadKind::Synthetic
            || launch.workload_version != 1
            || launch.profile_version != "synthetic-v1"
            || launch.image_identity.as_deref() != Some(image)
            || launch.repository_url.is_some()
            || launch.authorized_git_ref.is_some()
            || launch.resolved_commit.is_some()
            || launch.workspace_identity.is_some()
        {
            return Err(DockerConfigError::UnsupportedWorkload);
        }
        let labels = HashMap::from([
            ("io.rusty-fossil.managed".to_owned(), "true".to_owned()),
            (
                "io.rusty-fossil.run-id".to_owned(),
                launch.run_id.to_string(),
            ),
            (
                "io.rusty-fossil.worker-id".to_owned(),
                launch.worker_id.to_string(),
            ),
            (
                "io.rusty-fossil.claim-callback-id".to_owned(),
                launch.claim_callback_id.to_string(),
            ),
            (
                "io.rusty-fossil.start-callback-id".to_owned(),
                launch.start_callback_id.to_string(),
            ),
            (
                "io.rusty-fossil.workload-version".to_owned(),
                "synthetic-v1".to_owned(),
            ),
        ]);
        let mut temporary_filesystems = HashMap::new();
        temporary_filesystems.insert(
            "/tmp".to_owned(),
            format!(
                "rw,noexec,nosuid,nodev,size={}",
                self.limits
                    .temporary_storage_mib
                    .saturating_mul(1024 * 1024)
            ),
        );
        let mut logging_options = HashMap::new();
        logging_options.insert("max-size".to_owned(), "1m".to_owned());
        logging_options.insert("max-file".to_owned(), "1".to_owned());
        let memory_bytes = (self.limits.memory_mib * 1024 * 1024) as i64;
        let nano_cpus = (self.limits.cpu_millicores * 1_000_000) as i64;
        let host_config = HostConfig {
            auto_remove: Some(false),
            cap_drop: Some(vec!["ALL".to_owned()]),
            devices: None,
            binds: None,
            memory: Some(memory_bytes),
            memory_swap: Some(memory_bytes),
            nano_cpus: Some(nano_cpus),
            oom_kill_disable: Some(false),
            pids_limit: Some(self.limits.pid_limit as i64),
            privileged: Some(false),
            readonly_rootfs: Some(true),
            security_opt: Some(vec!["no-new-privileges:true".to_owned()]),
            tmpfs: Some(temporary_filesystems),
            log_config: Some(HostConfigLogConfig {
                typ: Some("json-file".to_owned()),
                config: Some(logging_options),
            }),
            network_mode: Some("none".to_owned()),
            ..Default::default()
        };
        Ok(ContainerCreateBody {
            image: Some(image.to_owned()),
            user: Some("65532:65532".to_owned()),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            attach_stdin: Some(false),
            open_stdin: Some(false),
            tty: Some(false),
            env: Some(vec![format!(
                "FOSSIL_SCENARIO={}",
                launch.scenario.as_str()
            )]),
            labels: Some(labels),
            stop_timeout: Some(self.limits.cancellation_grace.as_secs() as i64),
            host_config: Some(host_config),
            ..Default::default()
        })
    }

    #[cfg(feature = "test-support")]
    fn pi_fixture_container_config(
        &self,
        launch: &ContainerLaunchRecord,
        image: &str,
    ) -> Result<ContainerCreateBody, DockerConfigError> {
        use fossil_workspace::{
            RepositoryPolicy, TEST_PI_FIXTURE_REPOSITORY_URL, WorkspaceIdentity,
        };

        let fixture = self
            .pi_fixture
            .as_ref()
            .ok_or(DockerConfigError::UnsupportedWorkload)?;
        let identity = WorkspaceIdentity::parse(
            launch
                .workspace_identity
                .as_deref()
                .ok_or(DockerConfigError::UnsupportedWorkload)?,
        )
        .map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        if launch.workload_version != 1
            || launch.profile_version != "pi-coding-v1"
            || launch.image_identity.as_deref() != Some(image)
            || launch.repository_url.as_deref() != Some(TEST_PI_FIXTURE_REPOSITORY_URL)
            || launch.authorized_git_ref.as_deref() != Some("main")
            || launch.resolved_commit.as_deref() != Some(&fixture.fixture_commit)
        {
            return Err(DockerConfigError::UnsupportedWorkload);
        }
        let policy =
            RepositoryPolicy::new(&fixture.workspace_root, [TEST_PI_FIXTURE_REPOSITORY_URL])
                .map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        let workspace = policy.workspace_path(&identity);
        let prompt = policy.prompt_path(&identity);
        let token = fixture
            .workspace_root
            .join(format!("{}.gateway-token", identity.as_str()));
        let root = std::fs::canonicalize(&fixture.workspace_root)
            .map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        let workspace =
            std::fs::canonicalize(workspace).map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        if workspace.parent() != Some(root.as_path()) {
            return Err(DockerConfigError::UnsupportedWorkload);
        }
        let git_metadata = validate_readonly_directory(&workspace.join(".git"))?;
        let prompt = validate_readonly_file(&prompt)?;
        let token = validate_readonly_file(&token)?;
        let ca = validate_readonly_file(&fixture.gateway_ca_certificate)?;
        let mounts = vec![
            format!("{}:/workspace:rw", workspace.display()),
            format!("{}:/workspace/.git:ro", git_metadata.display()),
            format!("{}:/run/fossil/task-prompt.txt:ro", prompt.display()),
            format!("{}:/run/fossil/gateway-token:ro", token.display()),
            format!("{}:/run/fossil/gateway-ca.pem:ro", ca.display()),
        ];
        let labels = HashMap::from([
            ("io.rusty-fossil.managed".to_owned(), "true".to_owned()),
            (
                "io.rusty-fossil.run-id".to_owned(),
                launch.run_id.to_string(),
            ),
            (
                "io.rusty-fossil.worker-id".to_owned(),
                launch.worker_id.to_string(),
            ),
            (
                "io.rusty-fossil.claim-callback-id".to_owned(),
                launch.claim_callback_id.to_string(),
            ),
            (
                "io.rusty-fossil.start-callback-id".to_owned(),
                launch.start_callback_id.to_string(),
            ),
            (
                "io.rusty-fossil.workload-version".to_owned(),
                "pi-coding-v1".to_owned(),
            ),
            (
                "io.rusty-fossil.test-pilot-instance".to_owned(),
                fixture.test_instance_id.clone(),
            ),
        ]);
        let mut temporary_filesystems = HashMap::new();
        temporary_filesystems.insert(
            "/tmp".to_owned(),
            format!(
                "rw,noexec,nosuid,nodev,size={}",
                self.limits.temporary_storage_mib * 1024 * 1024
            ),
        );
        let mut logging_options = HashMap::new();
        logging_options.insert("max-size".to_owned(), "1m".to_owned());
        logging_options.insert("max-file".to_owned(), "1".to_owned());
        let memory_bytes = (self.limits.memory_mib * 1024 * 1024) as i64;
        let nano_cpus = (self.limits.cpu_millicores * 1_000_000) as i64;
        let host_config = HostConfig {
            auto_remove: Some(false),
            cap_drop: Some(vec!["ALL".to_owned()]),
            devices: None,
            binds: Some(mounts),
            memory: Some(memory_bytes),
            memory_swap: Some(memory_bytes),
            nano_cpus: Some(nano_cpus),
            oom_kill_disable: Some(false),
            pids_limit: Some(self.limits.pid_limit as i64),
            privileged: Some(false),
            readonly_rootfs: Some(true),
            security_opt: Some(vec!["no-new-privileges:true".to_owned()]),
            tmpfs: Some(temporary_filesystems),
            log_config: Some(HostConfigLogConfig {
                typ: Some("json-file".to_owned()),
                config: Some(logging_options),
            }),
            network_mode: Some(fixture.worker_network.clone()),
            ..Default::default()
        };
        Ok(ContainerCreateBody {
            image: Some(image.to_owned()),
            user: Some("65532:65532".to_owned()),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            attach_stdin: Some(false),
            open_stdin: Some(false),
            tty: Some(false),
            env: Some(vec![format!("FOSSIL_PI_MODEL={}", fixture.model)]),
            labels: Some(labels),
            stop_timeout: Some(self.limits.cancellation_grace.as_secs() as i64),
            host_config: Some(host_config),
            ..Default::default()
        })
    }
}

#[cfg(feature = "test-support")]
fn valid_fixture_secret(value: &str) -> bool {
    (32..=4096).contains(&value.len()) && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

#[cfg(feature = "test-support")]
fn validate_readonly_file(path: &Path) -> Result<PathBuf, DockerConfigError> {
    use std::os::unix::fs::PermissionsExt;
    let metadata =
        std::fs::symlink_metadata(path).map_err(|_| DockerConfigError::UnsupportedWorkload)?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.permissions().mode() & 0o222 != 0
    {
        return Err(DockerConfigError::UnsupportedWorkload);
    }
    std::fs::canonicalize(path).map_err(|_| DockerConfigError::UnsupportedWorkload)
}

#[cfg(feature = "test-support")]
fn validate_readonly_directory(path: &Path) -> Result<PathBuf, DockerConfigError> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|_| DockerConfigError::UnsupportedWorkload)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(DockerConfigError::UnsupportedWorkload);
    }
    std::fs::canonicalize(path).map_err(|_| DockerConfigError::UnsupportedWorkload)
}

fn is_digest_pinned_image(image: &str) -> bool {
    let Some((repository, digest)) = image.rsplit_once("@sha256:") else {
        return false;
    };
    repository == TRUSTED_WORKER_IMAGE && valid_sha256(digest)
}

#[cfg(feature = "test-support")]
fn is_local_image_id(image: &str) -> bool {
    image.strip_prefix("sha256:").is_some_and(valid_sha256)
}

fn valid_sha256(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn outcome_for_exit(exit_code: i32) -> (Option<i32>, &'static str, &'static str) {
    if exit_code == 0 {
        (Some(0), "success", "synthetic workload completed")
    } else {
        (Some(exit_code), "nonzero_exit", "synthetic workload failed")
    }
}

pub(crate) fn classify_status(
    scenario: SyntheticScenario,
    exit_code: i32,
    oom_killed: bool,
) -> (Option<i32>, &'static str, &'static str) {
    if oom_killed {
        return (
            Some(exit_code),
            "resource_limit_failure",
            "synthetic workload exceeded its resource limit",
        );
    }
    match scenario {
        SyntheticScenario::Timeout | SyntheticScenario::Cancellation => (
            Some(exit_code),
            "unexpected_termination",
            "synthetic workload terminated before its supervisor stop request",
        ),
        SyntheticScenario::UnexpectedTermination => (
            Some(exit_code),
            "unexpected_termination",
            "synthetic workload terminated unexpectedly",
        ),
        _ => outcome_for_exit(exit_code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_and_cancellation_require_a_durable_supervisor_stop_intent() {
        assert_eq!(
            classify_status(SyntheticScenario::Timeout, 137, false).1,
            "unexpected_termination"
        );
        assert_eq!(
            classify_status(SyntheticScenario::Cancellation, 137, false).1,
            "unexpected_termination"
        );
        assert_eq!(
            classify_status(SyntheticScenario::Timeout, 137, true).1,
            "resource_limit_failure"
        );
    }

    #[test]
    fn runtime_limits_reject_values_outside_the_supported_bounds() {
        assert_eq!(
            SupervisorLimits::new(SupervisorLimitSettings {
                cpu_millicores: 1_001,
                ..SupervisorLimitSettings::default()
            })
            .unwrap_err(),
            DockerConfigError::InvalidLimits
        );
        assert!(SupervisorLimits::new(SupervisorLimitSettings::default()).is_ok());
    }

    #[test]
    fn only_the_fixed_worker_repository_digest_is_accepted() {
        let digest = "a".repeat(64);
        let trusted = format!("{TRUSTED_WORKER_IMAGE}@sha256:{digest}");
        assert!(DockerRuntimeConfig::new(trusted, "/var/run/docker.sock").is_ok());
        assert!(
            DockerRuntimeConfig::new(format!("sha256:{digest}"), "/var/run/docker.sock").is_err()
        );
        assert_eq!(
            DockerRuntimeConfig::new("alpine:latest", "/var/run/docker.sock").unwrap_err(),
            DockerConfigError::ImageNotPinned
        );
    }

    #[test]
    fn disabled_mode_does_not_require_or_select_a_worker_image() {
        let config = DockerRuntimeConfig::with_mode(
            SupervisorExecutionMode::Disabled,
            None,
            "/var/run/docker.sock",
            SupervisorLimits::default(),
        )
        .unwrap();

        assert_eq!(config.execution_mode(), SupervisorExecutionMode::Disabled);
        assert_eq!(config.image(), None);
        assert!(!config.execution_enabled());
    }

    #[test]
    fn synthetic_mode_requires_the_pinned_worker_image() {
        assert_eq!(
            DockerRuntimeConfig::with_mode(
                SupervisorExecutionMode::Synthetic,
                None,
                "/var/run/docker.sock",
                SupervisorLimits::default(),
            )
            .unwrap_err(),
            DockerConfigError::ImageRequired
        );
    }

    #[test]
    fn execution_mode_parser_accepts_only_explicit_modes() {
        assert_eq!(
            "disabled".parse::<SupervisorExecutionMode>().unwrap(),
            SupervisorExecutionMode::Disabled
        );
        assert_eq!(
            "synthetic".parse::<SupervisorExecutionMode>().unwrap(),
            SupervisorExecutionMode::Synthetic
        );
        assert!("pi".parse::<SupervisorExecutionMode>().is_err());
    }

    #[test]
    fn effective_policy_identity_covers_resource_and_runtime_limits() {
        let digest = "a".repeat(64);
        let config = DockerRuntimeConfig::new(
            format!("{TRUSTED_WORKER_IMAGE}@sha256:{digest}"),
            "/var/run/docker.sock",
        )
        .unwrap();
        let policy: serde_json::Value =
            serde_json::from_str(&config.effective_policy_json()).unwrap();

        assert_eq!(policy["cpu_millicores"], 500);
        assert_eq!(policy["memory_mib"], 256);
        assert_eq!(policy["pid_limit"], 32);
        assert_eq!(policy["runtime_limit_ms"], 900_000);
        assert_eq!(policy["network_mode"], "none");
        assert!(policy["read_only_rootfs"].as_bool().unwrap());
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn test_support_accepts_only_an_immutable_local_image_id() {
        let image_id = format!("sha256:{}", "a".repeat(64));
        assert!(
            DockerRuntimeConfig::with_test_image_id(
                image_id,
                "/var/run/docker.sock",
                SupervisorLimits::default()
            )
            .is_ok()
        );
        assert!(
            DockerRuntimeConfig::with_test_image_id(
                "rusty-fossil-synthetic-worker:test",
                "/var/run/docker.sock",
                SupervisorLimits::default()
            )
            .is_err()
        );
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn test_barrier_is_selected_only_by_explicit_test_configuration() {
        let image_id = format!("sha256:{}", "b".repeat(64));
        let marker = PathBuf::from("/tmp/rusty-fossil-test-barrier");
        let config = DockerRuntimeConfig::with_test_image_id(
            image_id,
            "/var/run/docker.sock",
            SupervisorLimits::default(),
        )
        .unwrap()
        .with_test_barrier_for_test("after_docker_exit_before_terminal_persist", &marker)
        .unwrap();

        assert_eq!(
            config.test_barrier(),
            Some((
                "after_docker_exit_before_terminal_persist",
                marker.as_path()
            ))
        );
        assert!(
            config
                .clone()
                .with_test_barrier_for_test("unknown_checkpoint", &marker)
                .is_err()
        );
        assert!(
            config
                .clone()
                .with_test_barrier_for_test("after_docker_exit_before_terminal_persist", "relative")
                .is_err()
        );
    }
}
