use bollard::models::{ContainerCreateBody, HostConfig, HostConfigLogConfig};
use fossil_core::execution::SyntheticScenario;
use fossil_gateway::GatewayTokenSigner;
use fossil_storage::{ContainerLaunchRecord, WorkloadKind};
use fossil_workspace::{
    RepositoryPolicy, TESTACODA_REPOSITORY_URL, TestacodaPrPolicy, WorkspaceIdentity,
};
#[cfg(feature = "test-support")]
use fossil_workspace::{TEST_PI_FIXTURE_REPOSITORY_URL, TESTACODA_FIXTURE_REPOSITORY_URL};
#[cfg(feature = "test-support")]
use secrecy::ExposeSecret;
use secrecy::SecretString;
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
#[cfg(feature = "test-support")]
const TEST_PI_FIXTURE_COMMIT: &str = "13af0760607eb9a898ea4951515df3c10b93d138";
#[cfg(feature = "test-support")]
pub(crate) const TESTACODA_FIXTURE_COMMIT: &str = "f08cd57ae0fb3a92bc7c539ede83e8babd750504";

#[cfg(feature = "test-support")]
fn is_pinned_test_fixture_revision(repository_url: &str, git_ref: &str, commit: &str) -> bool {
    match repository_url {
        TEST_PI_FIXTURE_REPOSITORY_URL => git_ref == "main" && commit == TEST_PI_FIXTURE_COMMIT,
        TESTACODA_FIXTURE_REPOSITORY_URL => git_ref == "main" && commit == TESTACODA_FIXTURE_COMMIT,
        _ => false,
    }
}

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
    #[error("FOSSIL_SUPERVISOR_TESTACODA_PILOT_CONFIG_INVALID")]
    InvalidTestacodaPilot,
    #[error("FOSSIL_SUPERVISOR_TESTACODA_PILOT_WORKER_IMAGE_MISMATCH")]
    InvalidTestacodaPilotWorkerImage,
    #[error("FOSSIL_SUPERVISOR_TESTACODA_PILOT_WORKER_NETWORK_INVALID")]
    InvalidTestacodaPilotWorkerNetwork,
    #[error("FOSSIL_SUPERVISOR_TESTACODA_PILOT_MODEL_INVALID")]
    InvalidTestacodaPilotModel,
    #[error("FOSSIL_SUPERVISOR_TESTACODA_PILOT_SIGNING_KEY_INVALID")]
    InvalidTestacodaPilotSigningKey,
    #[error("FOSSIL_SUPERVISOR_TESTACODA_PILOT_WORKSPACE_INVALID")]
    InvalidTestacodaPilotWorkspace,
    #[error("FOSSIL_SUPERVISOR_TESTACODA_PILOT_CA_FILE_INVALID")]
    InvalidTestacodaPilotCaFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SupervisorExecutionMode {
    #[default]
    Disabled,
    Synthetic,
    TestacodaPilot,
    TestacodaPr,
    TestacodaPrV2,
    TestacodaPrV3,
    TestacodaPrV4,
}

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
#[error(
    "supervisor execution mode must be 'disabled', 'synthetic', 'testacoda_pilot', 'testacoda_pr', 'testacoda_pr_v2', 'testacoda_pr_v3', or 'testacoda_pr_v4'"
)]
pub struct SupervisorExecutionModeParseError;

impl FromStr for SupervisorExecutionMode {
    type Err = SupervisorExecutionModeParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "disabled" => Ok(Self::Disabled),
            "synthetic" => Ok(Self::Synthetic),
            "testacoda_pilot" => Ok(Self::TestacodaPilot),
            "testacoda_pr" => Ok(Self::TestacodaPr),
            "testacoda_pr_v2" => Ok(Self::TestacodaPrV2),
            "testacoda_pr_v3" => Ok(Self::TestacodaPrV3),
            "testacoda_pr_v4" => Ok(Self::TestacodaPrV4),
            _ => Err(SupervisorExecutionModeParseError),
        }
    }
}

impl SupervisorExecutionMode {
    pub const fn execution_enabled(self) -> bool {
        matches!(
            self,
            Self::Synthetic
                | Self::TestacodaPilot
                | Self::TestacodaPr
                | Self::TestacodaPrV2
                | Self::TestacodaPrV3
                | Self::TestacodaPrV4
        )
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
    testacoda_pilot: Option<TestacodaPilotRuntime>,
    testacoda_approval_file: Option<PathBuf>,
    #[cfg(feature = "test-support")]
    pi_fixture: Option<PiFixtureRuntime>,
    #[cfg(feature = "test-support")]
    test_barrier: Option<TestBarrierConfig>,
}

/// Operator-owned inputs for the fixed Testacoda README pilot. Repository,
/// prompt, validation, publication mode, and worker image are release policy;
/// none of those values are selected by Queue data.
#[derive(Debug, Clone)]
pub struct TestacodaPilotRuntime {
    pub workspace_root: PathBuf,
    pub worker_network: String,
    pub gateway_ca_certificate: PathBuf,
    pub gateway_signing_key: SecretString,
    pub model: String,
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
    pub repository_url: String,
    pub git_ref: String,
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
            SupervisorExecutionMode::TestacodaPilot
            | SupervisorExecutionMode::TestacodaPr
            | SupervisorExecutionMode::TestacodaPrV2
            | SupervisorExecutionMode::TestacodaPrV3
            | SupervisorExecutionMode::TestacodaPrV4 => {
                return Err(DockerConfigError::InvalidTestacodaPilot);
            }
        };
        Self::build(execution_mode, image, socket_path.into(), limits)
    }

    pub fn with_testacoda_pilot(
        image: impl Into<String>,
        socket_path: impl Into<PathBuf>,
        limits: SupervisorLimits,
        pilot: TestacodaPilotRuntime,
    ) -> Result<Self, DockerConfigError> {
        let image = image.into();
        if image != fossil_storage::trusted_pi_worker_image() {
            return Err(DockerConfigError::InvalidTestacodaPilotWorkerImage);
        }
        if pilot.worker_network.is_empty()
            || pilot.worker_network.len() > 64
            || !pilot
                .worker_network
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
        {
            return Err(DockerConfigError::InvalidTestacodaPilotWorkerNetwork);
        }
        if pilot.model.is_empty()
            || pilot.model.len() > 200
            || !pilot
                .model
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._:@/-".contains(&byte))
        {
            return Err(DockerConfigError::InvalidTestacodaPilotModel);
        }
        if GatewayTokenSigner::new(pilot.gateway_signing_key.clone()).is_err() {
            return Err(DockerConfigError::InvalidTestacodaPilotSigningKey);
        }
        RepositoryPolicy::new(&pilot.workspace_root, [TESTACODA_REPOSITORY_URL])
            .map_err(|_| DockerConfigError::InvalidTestacodaPilotWorkspace)?;
        validate_readonly_file(&pilot.gateway_ca_certificate)
            .map_err(|_| DockerConfigError::InvalidTestacodaPilotCaFile)?;
        let config = Self::build(
            SupervisorExecutionMode::TestacodaPilot,
            Some(image),
            socket_path.into(),
            limits,
        )?;
        Ok(Self {
            testacoda_pilot: Some(pilot),
            ..config
        })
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
            || !is_pinned_test_fixture_revision(
                &fixture.repository_url,
                &fixture.git_ref,
                &fixture.fixture_commit,
            )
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
            || !valid_pilot_secret(fixture.gateway_auth_token.expose_secret())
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

    /// Builds the fixed local Pi fixture profile against the release-owned
    /// worker digest. This constructor exists only in qualification builds;
    /// callers cannot supply a worker image or alter the fixture request.
    #[cfg(feature = "managed-fleet-qualification")]
    pub fn with_managed_fleet_fixture_for_qualification(
        socket_path: impl Into<PathBuf>,
        limits: SupervisorLimits,
        fixture: PiFixtureRuntime,
    ) -> Result<Self, DockerConfigError> {
        if !fixture.workspace_root.is_absolute()
            || !fixture.fixture_repository.is_absolute()
            || !fixture.gateway_ca_certificate.is_absolute()
            || !is_pinned_test_fixture_revision(
                &fixture.repository_url,
                &fixture.git_ref,
                &fixture.fixture_commit,
            )
            || fixture.fixture_commit.len() != 40
            || !fixture
                .fixture_commit
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || fixture.worker_network.is_empty()
            || fixture.worker_network.len() > 64
            || !fixture
                .worker_network
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
            || fixture.model != "gateway/disposable-test-model"
            || fixture.task_prompt != fossil_workspace::TEST_PI_FIXTURE_TASK_PROMPT
            || fixture.expected_file != "README.md"
            || fixture.expected_contents != fossil_workspace::TEST_PI_FIXTURE_EXPECTED_README
            || fixture.test_instance_id.len() != 32
            || !fixture
                .test_instance_id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || GatewayTokenSigner::new(fixture.gateway_signing_key.clone()).is_err()
            || !valid_pilot_secret(fixture.gateway_auth_token.expose_secret())
        {
            return Err(DockerConfigError::UnsupportedWorkload);
        }
        let image = fossil_storage::trusted_pi_worker_image().to_owned();
        let config = Self::build(
            SupervisorExecutionMode::Synthetic,
            Some(image),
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
            testacoda_pilot: None,
            testacoda_approval_file: None,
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

    pub(crate) fn testacoda_pr_enabled(&self) -> bool {
        self.testacoda_pr_policy().is_some()
    }

    pub(crate) fn testacoda_pr_policy(&self) -> Option<TestacodaPrPolicy> {
        match self.execution_mode {
            SupervisorExecutionMode::TestacodaPr => Some(TestacodaPrPolicy::MetricsV1),
            SupervisorExecutionMode::TestacodaPrV2 => Some(TestacodaPrPolicy::ApiV2),
            SupervisorExecutionMode::TestacodaPrV3 => Some(TestacodaPrPolicy::ApiV3),
            SupervisorExecutionMode::TestacodaPrV4 => Some(TestacodaPrPolicy::PortfolioV4),
            _ => None,
        }
    }

    pub(crate) fn testacoda_profile_version(&self) -> &'static str {
        self.testacoda_pr_policy()
            .map_or("pi-coding-v1", TestacodaPrPolicy::version)
    }

    pub(crate) fn testacoda_pilot(&self) -> Option<&TestacodaPilotRuntime> {
        self.testacoda_pilot.as_ref()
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

    pub fn with_testacoda_pr(
        image: impl Into<String>,
        socket_path: impl Into<PathBuf>,
        limits: SupervisorLimits,
        pilot: TestacodaPilotRuntime,
    ) -> Result<Self, DockerConfigError> {
        let mut config = Self::with_testacoda_pilot(image, socket_path, limits, pilot)?;
        config.execution_mode = SupervisorExecutionMode::TestacodaPr;
        Ok(config)
    }

    pub fn with_testacoda_pr_v2(
        image: impl Into<String>,
        socket_path: impl Into<PathBuf>,
        limits: SupervisorLimits,
        pilot: TestacodaPilotRuntime,
    ) -> Result<Self, DockerConfigError> {
        let mut config = Self::with_testacoda_pilot(image, socket_path, limits, pilot)?;
        config.execution_mode = SupervisorExecutionMode::TestacodaPrV2;
        Ok(config)
    }

    /// The operator file is independent of the Queue and is re-read when
    /// checking a launch or publication. A removed approval fails closed.
    pub(crate) fn approved_testacoda_task(
        &self,
        run_id: fossil_core::ids::RunId,
        commit: &str,
    ) -> Result<crate::testacoda_approval::TaskApproval, DockerConfigError> {
        let path = self
            .testacoda_approval_file
            .as_deref()
            .ok_or(DockerConfigError::InvalidTestacodaPilot)?;
        let approval = if self.execution_mode == SupervisorExecutionMode::TestacodaPrV4 {
            crate::testacoda_approval::TaskApproval::read_portfolio_v4(path)
        } else {
            crate::testacoda_approval::TaskApproval::read(path)
        }
        .map_err(|_| DockerConfigError::InvalidTestacodaPilot)?;
        if !approval.matches(run_id, commit) {
            return Err(DockerConfigError::InvalidTestacodaPilot);
        }
        Ok(approval)
    }

    pub fn with_testacoda_pr_v3(
        image: impl Into<String>,
        socket_path: impl Into<PathBuf>,
        limits: SupervisorLimits,
        pilot: TestacodaPilotRuntime,
        approval_file: PathBuf,
    ) -> Result<Self, DockerConfigError> {
        crate::testacoda_approval::TaskApproval::read(&approval_file)
            .map_err(|_| DockerConfigError::InvalidTestacodaPilot)?;
        let mut config = Self::with_testacoda_pilot(image, socket_path, limits, pilot)?;
        config.execution_mode = SupervisorExecutionMode::TestacodaPrV3;
        config.testacoda_approval_file = Some(approval_file);
        Ok(config)
    }

    pub fn with_testacoda_pr_v4(
        image: impl Into<String>,
        socket_path: impl Into<PathBuf>,
        limits: SupervisorLimits,
        pilot: TestacodaPilotRuntime,
        approval_file: PathBuf,
    ) -> Result<Self, DockerConfigError> {
        crate::testacoda_approval::TaskApproval::read_portfolio_v4(&approval_file)
            .map_err(|_| DockerConfigError::InvalidTestacodaPilot)?;
        let mut config = Self::with_testacoda_pilot(image, socket_path, limits, pilot)?;
        config.execution_mode = SupervisorExecutionMode::TestacodaPrV4;
        config.testacoda_approval_file = Some(approval_file);
        Ok(config)
    }

    pub(crate) fn effective_policy_json(&self) -> String {
        if let Some(pilot) = &self.testacoda_pilot {
            return serde_json::json!({
                "capabilities": "drop_all",
                "cpu_millicores": self.limits.cpu_millicores,
                "memory_mib": self.limits.memory_mib,
                "network_mode": pilot.worker_network,
                "no_new_privileges": true,
                "pid_limit": self.limits.pid_limit,
                "read_only_rootfs": true,
                "runtime_limit_ms": self.limits.max_runtime.as_millis(),
                "temporary_storage_mib": self.limits.temporary_storage_mib,
                "user": "65532:65532",
                "workload": match self.testacoda_pr_policy() {
                    Some(TestacodaPrPolicy::MetricsV1) => "testacoda-readme-pr-v1",
                    Some(TestacodaPrPolicy::ApiV2) => "testacoda-readme-pr-v2",
                    Some(TestacodaPrPolicy::ApiV3) => "testacoda-readme-pr-v3",
                    Some(TestacodaPrPolicy::PortfolioV4) => "testacoda-readme-pr-v4",
                    None => "testacoda-readme-pilot-v1",
                },
                "workspace_group_id": unsafe { libc::getegid() },
                "workspace_mount": "run-scoped-read-write",
                "prompt_mount": "read-only",
                "token_mount": "run-scoped-read-only",
                "gateway_ca_mount": "read-only"
            })
            .to_string();
        }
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
                "workspace_group_id": unsafe { libc::getegid() },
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
            if self.testacoda_pilot.is_some() {
                return self.testacoda_pilot_container_config(launch, image);
            }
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

    fn testacoda_pilot_container_config(
        &self,
        launch: &ContainerLaunchRecord,
        image: &str,
    ) -> Result<ContainerCreateBody, DockerConfigError> {
        let pilot = self
            .testacoda_pilot
            .as_ref()
            .ok_or(DockerConfigError::InvalidTestacodaPilot)?;
        let identity = WorkspaceIdentity::parse(
            launch
                .workspace_identity
                .as_deref()
                .ok_or(DockerConfigError::UnsupportedWorkload)?,
        )
        .map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        let expected_profile = self.testacoda_profile_version();
        if launch.workload_version != 1
            || launch.profile_version != expected_profile
            || image != fossil_storage::trusted_pi_worker_image()
            || launch.image_identity.as_deref() != Some(image)
            || launch.repository_url.as_deref() != Some(TESTACODA_REPOSITORY_URL)
            || launch.authorized_git_ref.as_deref() != Some("main")
            || !launch.resolved_commit.as_deref().is_some_and(is_git_commit)
        {
            return Err(DockerConfigError::UnsupportedWorkload);
        }
        let policy = RepositoryPolicy::new(&pilot.workspace_root, [TESTACODA_REPOSITORY_URL])
            .map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        let (workspace, git_metadata) = policy
            .validate_worker_mount_paths(&identity)
            .map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        let root = std::fs::canonicalize(&pilot.workspace_root)
            .map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        if workspace.parent() != Some(root.as_path()) {
            return Err(DockerConfigError::UnsupportedWorkload);
        }
        let prompt = validate_readonly_file(&policy.prompt_path(&identity))?;
        let token = validate_readonly_file(
            &pilot
                .workspace_root
                .join(format!("{}.gateway-token", identity.as_str())),
        )?;
        let ca = validate_readonly_file(&pilot.gateway_ca_certificate)?;
        let mounts = vec![
            format!("{}:/workspace:rw", workspace.display()),
            format!("{}:/workspace/.git:ro", git_metadata.display()),
            format!("{}:/run/fossil/task-prompt.txt:ro", prompt.display()),
            format!("{}:/run/fossil/gateway-token:ro", token.display()),
            format!("{}:/run/fossil/gateway-ca.pem:ro", ca.display()),
        ];
        pi_worker_container_config(
            launch,
            image,
            &pilot.worker_network,
            &pilot.model,
            self.limits,
            mounts,
            None,
        )
    }

    #[cfg(feature = "test-support")]
    fn pi_fixture_container_config(
        &self,
        launch: &ContainerLaunchRecord,
        image: &str,
    ) -> Result<ContainerCreateBody, DockerConfigError> {
        use fossil_workspace::{RepositoryPolicy, WorkspaceIdentity};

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
            || launch.repository_url.as_deref() != Some(fixture.repository_url.as_str())
            || launch.authorized_git_ref.as_deref() != Some("main")
            || launch.resolved_commit.as_deref() != Some(&fixture.fixture_commit)
        {
            return Err(DockerConfigError::UnsupportedWorkload);
        }
        let policy =
            RepositoryPolicy::new(&fixture.workspace_root, [fixture.repository_url.as_str()])
                .map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        let (workspace, git_metadata) = policy
            .validate_worker_mount_paths(&identity)
            .map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        let prompt = policy.prompt_path(&identity);
        let token = fixture
            .workspace_root
            .join(format!("{}.gateway-token", identity.as_str()));
        let root = std::fs::canonicalize(&fixture.workspace_root)
            .map_err(|_| DockerConfigError::UnsupportedWorkload)?;
        if workspace.parent() != Some(root.as_path()) {
            return Err(DockerConfigError::UnsupportedWorkload);
        }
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
            group_add: Some(vec![unsafe { libc::getegid() }.to_string()]),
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
fn valid_pilot_secret(value: &str) -> bool {
    (32..=4096).contains(&value.len()) && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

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

fn is_git_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn pi_worker_container_config(
    launch: &ContainerLaunchRecord,
    image: &str,
    network: &str,
    model: &str,
    limits: SupervisorLimits,
    mounts: Vec<String>,
    test_instance_id: Option<&str>,
) -> Result<ContainerCreateBody, DockerConfigError> {
    let mut labels = HashMap::from([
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
            launch.profile_version.clone(),
        ),
    ]);
    if let Some(instance_id) = test_instance_id {
        labels.insert(
            "io.rusty-fossil.test-pilot-instance".to_owned(),
            instance_id.to_owned(),
        );
    }
    let mut temporary_filesystems = HashMap::new();
    temporary_filesystems.insert(
        "/tmp".to_owned(),
        format!(
            "rw,noexec,nosuid,nodev,size={}",
            limits.temporary_storage_mib * 1024 * 1024
        ),
    );
    let mut logging_options = HashMap::new();
    logging_options.insert("max-size".to_owned(), "1m".to_owned());
    logging_options.insert("max-file".to_owned(), "1".to_owned());
    let memory_bytes = (limits.memory_mib * 1024 * 1024) as i64;
    let nano_cpus = (limits.cpu_millicores * 1_000_000) as i64;
    let host_config = HostConfig {
        auto_remove: Some(false),
        cap_drop: Some(vec!["ALL".to_owned()]),
        devices: None,
        binds: Some(mounts),
        memory: Some(memory_bytes),
        memory_swap: Some(memory_bytes),
        nano_cpus: Some(nano_cpus),
        oom_kill_disable: Some(false),
        pids_limit: Some(limits.pid_limit as i64),
        privileged: Some(false),
        readonly_rootfs: Some(true),
        security_opt: Some(vec!["no-new-privileges:true".to_owned()]),
        tmpfs: Some(temporary_filesystems),
        log_config: Some(HostConfigLogConfig {
            typ: Some("json-file".to_owned()),
            config: Some(logging_options),
        }),
        network_mode: Some(network.to_owned()),
        group_add: Some(vec![unsafe { libc::getegid() }.to_string()]),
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
        env: Some(vec![format!("FOSSIL_PI_MODEL={model}")]),
        labels: Some(labels),
        stop_timeout: Some(limits.cancellation_grace.as_secs() as i64),
        host_config: Some(host_config),
        ..Default::default()
    })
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

    fn valid_testacoda_pilot() -> (tempfile::TempDir, TestacodaPilotRuntime) {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let gateway_ca_certificate = directory.path().join("gateway-ca.pem");
        std::fs::write(&gateway_ca_certificate, b"test gateway CA").unwrap();
        std::fs::set_permissions(
            &gateway_ca_certificate,
            std::fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        let pilot = TestacodaPilotRuntime {
            workspace_root: directory.path().to_path_buf(),
            worker_network: "rusty-fossil-pi-worker-internal".to_owned(),
            gateway_ca_certificate,
            gateway_signing_key: SecretString::from("a".repeat(64)),
            model: "gateway/disposable-test-model".to_owned(),
        };
        (directory, pilot)
    }

    fn testacoda_pilot_error(pilot: TestacodaPilotRuntime) -> DockerConfigError {
        DockerRuntimeConfig::with_testacoda_pilot(
            fossil_storage::trusted_pi_worker_image().to_owned(),
            "/var/run/docker.sock",
            SupervisorLimits::default(),
            pilot,
        )
        .unwrap_err()
    }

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
        assert_eq!(
            "testacoda_pilot"
                .parse::<SupervisorExecutionMode>()
                .unwrap(),
            SupervisorExecutionMode::TestacodaPilot
        );
        assert!("pi".parse::<SupervisorExecutionMode>().is_err());
    }

    #[test]
    fn normal_pilot_rejects_shorthand_worker_reference_when_digest_matches() {
        let wrong_image = fossil_storage::trusted_pi_worker_image()
            .strip_prefix("docker.io/")
            .expect("release image uses the canonical registry")
            .to_owned();
        let pilot = TestacodaPilotRuntime {
            workspace_root: PathBuf::from("/unused/workspaces"),
            worker_network: "rusty-fossil-pi-worker-internal".to_owned(),
            gateway_ca_certificate: PathBuf::from("/unused/ca.pem"),
            gateway_signing_key: SecretString::from("pilot-signing-key-material".to_owned()),
            model: "gateway/disposable-test-model".to_owned(),
        };
        assert_eq!(
            DockerRuntimeConfig::with_testacoda_pilot(
                wrong_image,
                "/var/run/docker.sock",
                SupervisorLimits::default(),
                pilot,
            )
            .unwrap_err(),
            DockerConfigError::InvalidTestacodaPilotWorkerImage
        );
        assert_eq!(
            DockerRuntimeConfig::with_mode(
                SupervisorExecutionMode::TestacodaPilot,
                Some(fossil_storage::trusted_pi_worker_image().to_owned()),
                "/var/run/docker.sock",
                SupervisorLimits::default(),
            )
            .unwrap_err(),
            DockerConfigError::InvalidTestacodaPilot
        );
    }

    #[test]
    fn normal_pilot_reports_invalid_worker_network_with_specific_code() {
        let (_directory, mut pilot) = valid_testacoda_pilot();
        pilot.worker_network = "invalid/network".to_owned();

        assert_eq!(
            testacoda_pilot_error(pilot),
            DockerConfigError::InvalidTestacodaPilotWorkerNetwork
        );
    }

    #[test]
    fn normal_pilot_reports_invalid_model_with_specific_code() {
        let (_directory, mut pilot) = valid_testacoda_pilot();
        pilot.model = "model name with spaces".to_owned();

        assert_eq!(
            testacoda_pilot_error(pilot),
            DockerConfigError::InvalidTestacodaPilotModel
        );
    }

    #[test]
    fn normal_pilot_reports_invalid_signing_key_with_specific_code() {
        let (_directory, mut pilot) = valid_testacoda_pilot();
        pilot.gateway_signing_key = SecretString::from("short".to_owned());

        assert_eq!(
            testacoda_pilot_error(pilot),
            DockerConfigError::InvalidTestacodaPilotSigningKey
        );
    }

    #[test]
    fn normal_pilot_reports_invalid_workspace_with_specific_code() {
        let (directory, mut pilot) = valid_testacoda_pilot();
        pilot.workspace_root = directory.path().join("missing-workspaces");

        assert_eq!(
            testacoda_pilot_error(pilot),
            DockerConfigError::InvalidTestacodaPilotWorkspace
        );
    }

    #[test]
    fn normal_pilot_maps_an_unreadable_gateway_ca_to_ca_file_error() {
        let directory = tempfile::tempdir().unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let pilot = TestacodaPilotRuntime {
            workspace_root: directory.path().to_path_buf(),
            worker_network: "rusty-fossil-pi-worker-internal".to_owned(),
            gateway_ca_certificate: directory.path().join("missing-ca.pem"),
            gateway_signing_key: SecretString::from("a".repeat(64)),
            model: "gateway/disposable-test-model".to_owned(),
        };
        RepositoryPolicy::new(&pilot.workspace_root, [TESTACODA_REPOSITORY_URL]).unwrap();

        assert_eq!(
            DockerRuntimeConfig::with_testacoda_pilot(
                fossil_storage::trusted_pi_worker_image().to_owned(),
                "/var/run/docker.sock",
                SupervisorLimits::default(),
                pilot,
            )
            .unwrap_err(),
            DockerConfigError::InvalidTestacodaPilotCaFile
        );
    }

    #[cfg(feature = "managed-fleet-qualification")]
    #[test]
    fn managed_fleet_fixture_accepts_only_the_fixed_readme_task_and_release_worker() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let ca = directory.path().join("gateway-ca.pem");
        std::fs::write(&ca, b"fixture gateway CA").unwrap();
        std::fs::set_permissions(&ca, std::fs::Permissions::from_mode(0o400)).unwrap();
        let fixture = PiFixtureRuntime {
            workspace_root: directory.path().join("workspaces"),
            fixture_repository: directory.path().join("source"),
            repository_url: fossil_workspace::TEST_PI_FIXTURE_REPOSITORY_URL.to_owned(),
            git_ref: "main".to_owned(),
            fixture_commit: fossil_workspace::TEST_PI_FIXTURE_COMMIT.to_owned(),
            worker_network: "fixture_worker_internal".to_owned(),
            gateway_ca_certificate: ca,
            gateway_signing_key: SecretString::from("s".repeat(64)),
            gateway_auth_token: SecretString::from("t".repeat(64)),
            model: "gateway/disposable-test-model".to_owned(),
            task_prompt: fossil_workspace::TEST_PI_FIXTURE_TASK_PROMPT.to_owned(),
            expected_file: "README.md".to_owned(),
            expected_contents: fossil_workspace::TEST_PI_FIXTURE_EXPECTED_README.to_vec(),
            preserve_workspace_after_terminal: false,
            test_instance_id: "0123456789abcdef0123456789abcdef".to_owned(),
        };
        let config = DockerRuntimeConfig::with_managed_fleet_fixture_for_qualification(
            "/var/run/docker.sock",
            SupervisorLimits::default(),
            fixture.clone(),
        )
        .unwrap();
        assert_eq!(
            config.image(),
            Some(fossil_storage::trusted_pi_worker_image())
        );
        assert_eq!(config.execution_mode(), SupervisorExecutionMode::Synthetic);

        let mut broadened = fixture;
        broadened.task_prompt.push_str(" run arbitrary code");
        assert_eq!(
            DockerRuntimeConfig::with_managed_fleet_fixture_for_qualification(
                "/var/run/docker.sock",
                SupervisorLimits::default(),
                broadened,
            )
            .unwrap_err(),
            DockerConfigError::UnsupportedWorkload
        );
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
    fn test_support_fixture_sources_require_exact_repository_ref_and_commit() {
        assert!(is_pinned_test_fixture_revision(
            TEST_PI_FIXTURE_REPOSITORY_URL,
            "main",
            TEST_PI_FIXTURE_COMMIT,
        ));
        assert!(is_pinned_test_fixture_revision(
            TESTACODA_FIXTURE_REPOSITORY_URL,
            "main",
            TESTACODA_FIXTURE_COMMIT,
        ));
        assert!(!is_pinned_test_fixture_revision(
            TESTACODA_FIXTURE_REPOSITORY_URL,
            "release",
            TESTACODA_FIXTURE_COMMIT,
        ));
        assert!(!is_pinned_test_fixture_revision(
            TESTACODA_FIXTURE_REPOSITORY_URL,
            "main",
            TEST_PI_FIXTURE_COMMIT,
        ));
        assert!(!is_pinned_test_fixture_revision(
            "https://github.com/attacker/testacoda",
            "main",
            TESTACODA_FIXTURE_COMMIT,
        ));
    }

    #[test]
    fn testacoda_pr_container_config_requires_and_labels_the_pr_profile() {
        use fossil_workspace::WorkspaceIdentity;
        use std::os::unix::fs::PermissionsExt;

        let (directory, pilot) = valid_testacoda_pilot();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let identity = WorkspaceIdentity::new();
        let workspace = directory.path().join(identity.as_str());
        std::fs::create_dir(&workspace).unwrap();
        #[cfg(target_os = "linux")]
        let workspace_mode = 0o2770;
        #[cfg(not(target_os = "linux"))]
        let workspace_mode = 0o770;
        std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(workspace_mode))
            .unwrap();
        let git_metadata = workspace.join(".git");
        std::fs::create_dir(&git_metadata).unwrap();
        std::fs::set_permissions(&git_metadata, std::fs::Permissions::from_mode(0o550)).unwrap();
        for suffix in ["task-prompt", "gateway-token"] {
            let path = directory
                .path()
                .join(format!("{}.{suffix}", identity.as_str()));
            std::fs::write(&path, b"test").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o440)).unwrap();
        }
        let image = fossil_storage::trusted_pi_worker_image().to_owned();
        let config = DockerRuntimeConfig::with_testacoda_pr(
            image.clone(),
            "/var/run/docker.sock",
            SupervisorLimits::default(),
            pilot.clone(),
        )
        .unwrap();
        let mut launch = ContainerLaunchRecord {
            run_id: fossil_core::ids::RunId::parse(&uuid::Uuid::now_v7().to_string()).unwrap(),
            worker_id: fossil_core::ids::WorkerId::parse("test-worker").unwrap(),
            claim_callback_id: fossil_core::ids::ClaimCallbackId::new(),
            start_callback_id: fossil_core::ids::EventId::new(),
            workload_kind: WorkloadKind::PiCodingV1,
            workload_version: 1,
            scenario: SyntheticScenario::Success,
            image_identity: Some(image),
            profile_version: "testacoda-pr-v1".to_owned(),
            effective_policy_json: config.effective_policy_json(),
            repository_url: Some(TESTACODA_REPOSITORY_URL.to_owned()),
            authorized_git_ref: Some("main".to_owned()),
            resolved_commit: Some("a".repeat(40)),
            workspace_identity: Some(identity.as_str().to_owned()),
            runtime_limit_ms: Some(config.limits().max_runtime.as_millis() as i64),
            effective_deadline_at_ms: None,
            container_name: "rusty-fossil-test-worker".to_owned(),
            container_id: None,
            state: fossil_storage::ContainerLaunchState::LaunchIntentPersisted,
            exit_code: None,
            outcome_class: None,
            diagnostic_summary: None,
            output_truncated: false,
            terminal_callback_id: None,
            stop_reason: None,
            stop_requested_at_ms: None,
            started_at_ms: None,
            completed_at_ms: None,
            updated_at_ms: 0,
        };
        let body = config.container_config(&launch).unwrap();
        assert_eq!(
            body.labels
                .as_ref()
                .unwrap()
                .get("io.rusty-fossil.workload-version")
                .map(String::as_str),
            Some("testacoda-pr-v1")
        );
        launch.profile_version = "pi-coding-v1".to_owned();
        assert!(config.container_config(&launch).is_err());
        let v2_config = DockerRuntimeConfig::with_testacoda_pr_v2(
            fossil_storage::trusted_pi_worker_image().to_owned(),
            "/var/run/docker.sock",
            SupervisorLimits::default(),
            pilot.clone(),
        )
        .unwrap();
        launch.profile_version = "testacoda-pr-v1".to_owned();
        assert!(v2_config.container_config(&launch).is_err());
        launch.profile_version = "testacoda-pr-v2".to_owned();
        assert!(config.container_config(&launch).is_err());
        assert_eq!(
            v2_config
                .container_config(&launch)
                .unwrap()
                .labels
                .unwrap()
                .get("io.rusty-fossil.workload-version")
                .map(String::as_str),
            Some("testacoda-pr-v2")
        );
        launch.profile_version = "pi-coding-v1".to_owned();
        let pilot_config = DockerRuntimeConfig::with_testacoda_pilot(
            fossil_storage::trusted_pi_worker_image().to_owned(),
            "/var/run/docker.sock",
            SupervisorLimits::default(),
            pilot,
        )
        .unwrap();
        let body = pilot_config.container_config(&launch).unwrap();
        assert_eq!(
            body.labels
                .as_ref()
                .unwrap()
                .get("io.rusty-fossil.workload-version")
                .map(String::as_str),
            Some("pi-coding-v1")
        );
        launch.profile_version = "testacoda-pr-v1".to_owned();
        assert!(pilot_config.container_config(&launch).is_err());
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn pi_fixture_container_config_uses_the_configured_repository_for_mounts() {
        use fossil_workspace::{TESTACODA_FIXTURE_REPOSITORY_URL, WorkspaceIdentity};
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let workspace_root = directory.path().join("workspaces");
        std::fs::create_dir(&workspace_root).unwrap();
        std::fs::set_permissions(&workspace_root, std::fs::Permissions::from_mode(0o700)).unwrap();

        let identity = WorkspaceIdentity::new();
        let workspace = workspace_root.join(identity.as_str());
        std::fs::create_dir(&workspace).unwrap();
        #[cfg(target_os = "linux")]
        let workspace_mode = 0o2770;
        #[cfg(not(target_os = "linux"))]
        let workspace_mode = 0o770;
        std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(workspace_mode))
            .unwrap();
        let git_metadata = workspace.join(".git");
        std::fs::create_dir(&git_metadata).unwrap();
        std::fs::write(
            git_metadata.join("config"),
            "[core]\nrepositoryformatversion = 0\n",
        )
        .unwrap();
        std::fs::set_permissions(
            git_metadata.join("config"),
            std::fs::Permissions::from_mode(0o440),
        )
        .unwrap();
        std::fs::set_permissions(&git_metadata, std::fs::Permissions::from_mode(0o550)).unwrap();

        let prompt = workspace_root.join(format!("{}.task-prompt", identity.as_str()));
        std::fs::write(&prompt, "Update the README link.").unwrap();
        std::fs::set_permissions(&prompt, std::fs::Permissions::from_mode(0o440)).unwrap();
        let token = workspace_root.join(format!("{}.gateway-token", identity.as_str()));
        std::fs::write(&token, "a".repeat(64)).unwrap();
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o440)).unwrap();
        let ca = directory.path().join("gateway-ca.pem");
        std::fs::write(&ca, "test CA").unwrap();
        std::fs::set_permissions(&ca, std::fs::Permissions::from_mode(0o444)).unwrap();
        let fixture_repository = directory.path().join("testacoda-source");
        std::fs::create_dir(&fixture_repository).unwrap();

        let image_id = format!("sha256:{}", "a".repeat(64));
        let fixture = PiFixtureRuntime {
            workspace_root,
            fixture_repository,
            repository_url: TESTACODA_FIXTURE_REPOSITORY_URL.to_owned(),
            git_ref: "main".to_owned(),
            fixture_commit: TESTACODA_FIXTURE_COMMIT.to_owned(),
            worker_network: "rustyfossilpilot-test_pi_worker_internal".to_owned(),
            gateway_ca_certificate: ca,
            gateway_signing_key: SecretString::from("a".repeat(64)),
            gateway_auth_token: SecretString::from("b".repeat(64)),
            model: "gateway/disposable-test-model".to_owned(),
            task_prompt: "Update the README link.".to_owned(),
            expected_file: "README.md".to_owned(),
            expected_contents: b"metrics link\n".to_vec(),
            preserve_workspace_after_terminal: true,
            test_instance_id: "c".repeat(32),
        };
        let config = DockerRuntimeConfig::with_pi_fixture_for_test(
            image_id.clone(),
            "/var/run/docker.sock",
            SupervisorLimits::default(),
            fixture.clone(),
        )
        .unwrap();
        let launch = ContainerLaunchRecord {
            run_id: fossil_core::ids::RunId::parse(&uuid::Uuid::now_v7().to_string()).unwrap(),
            worker_id: fossil_core::ids::WorkerId::parse("test-worker").unwrap(),
            claim_callback_id: fossil_core::ids::ClaimCallbackId::new(),
            start_callback_id: fossil_core::ids::EventId::new(),
            workload_kind: WorkloadKind::PiCodingV1,
            workload_version: 1,
            scenario: SyntheticScenario::Success,
            image_identity: Some(image_id),
            profile_version: "pi-coding-v1".to_owned(),
            effective_policy_json: config.effective_policy_json(),
            repository_url: Some(TESTACODA_FIXTURE_REPOSITORY_URL.to_owned()),
            authorized_git_ref: Some("main".to_owned()),
            resolved_commit: Some(TESTACODA_FIXTURE_COMMIT.to_owned()),
            workspace_identity: Some(identity.as_str().to_owned()),
            runtime_limit_ms: Some(config.limits().max_runtime.as_millis() as i64),
            effective_deadline_at_ms: None,
            container_name: "rusty-fossil-test-worker".to_owned(),
            container_id: None,
            state: fossil_storage::ContainerLaunchState::LaunchIntentPersisted,
            exit_code: None,
            outcome_class: None,
            diagnostic_summary: None,
            output_truncated: false,
            terminal_callback_id: None,
            stop_reason: None,
            stop_requested_at_ms: None,
            started_at_ms: None,
            completed_at_ms: None,
            updated_at_ms: 0,
        };

        let body = config.container_config(&launch).unwrap();
        let binds = body.host_config.unwrap().binds.unwrap();
        assert!(binds.iter().any(|bind| bind.ends_with(":/workspace:rw")));
        assert!(
            binds
                .iter()
                .any(|bind| bind.ends_with(":/workspace/.git:ro"))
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
