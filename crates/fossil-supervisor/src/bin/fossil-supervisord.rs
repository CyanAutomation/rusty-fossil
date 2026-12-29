use fossil_core::execution::SyntheticScenario;
use fossil_core::ids::WorkerId;
use fossil_soyuz::{SoyuzClient, SoyuzClientConfig};
use fossil_storage::SqliteStore;
#[cfg(feature = "managed-fleet-qualification")]
use fossil_supervisor::PiFixtureRuntime;
use fossil_supervisor::{
    DockerRuntimeConfig, DockerSupervisor, SupervisorExecutionMode, SupervisorIpcServer,
    SupervisorLimitSettings, SupervisorLimits, TestacodaPilotRuntime, read_ipc_token_file,
};
use secrecy::SecretString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tracing_subscriber::EnvFilter;
use url::Url;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let socket_path = required_path("FOSSIL_SUPERVISOR_SOCKET")?;
    let state_database = required_path("FOSSIL_SUPERVISOR_STATE_DB")?;
    let execution_mode = std::env::var("FOSSIL_SUPERVISOR_EXECUTION_MODE")
        .unwrap_or_else(|_| "disabled".to_owned())
        .parse::<SupervisorExecutionMode>()?;
    let image = std::env::var("FOSSIL_SUPERVISOR_IMAGE")
        .ok()
        .filter(|image| !image.trim().is_empty());
    let worker_id = WorkerId::parse(required("SOYUZ_WORKER_ID")?)?;
    let origin = Url::parse(&required("SOYUZ_API_ORIGIN")?)?;
    let managed_fleet_enabled = match std::env::var("RUSTY_FOSSIL_MANAGED_FLEET_ENABLED") {
        Ok(value) if value == "true" => true,
        Ok(value) if value == "false" => false,
        Ok(_) => return Err("RUSTY_FOSSIL_MANAGED_FLEET_ENABLED must be true or false".into()),
        Err(std::env::VarError::NotPresent) => false,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err("RUSTY_FOSSIL_MANAGED_FLEET_ENABLED must be valid UTF-8".into());
        }
    };
    let managed_fleet_fixture_enabled =
        match std::env::var("RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE") {
            Ok(value) if value == "true" => true,
            Ok(value) if value == "false" => false,
            Ok(_) => {
                return Err(
                    "RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE must be true or false".into(),
                );
            }
            Err(std::env::VarError::NotPresent) => false,
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(
                    "RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE must be valid UTF-8".into(),
                );
            }
        };
    #[cfg(not(feature = "managed-fleet-qualification"))]
    if managed_fleet_fixture_enabled {
        return Err("managed-fleet fixture support is not compiled into this binary".into());
    }
    if managed_fleet_fixture_enabled
        && (!managed_fleet_enabled || execution_mode != SupervisorExecutionMode::Synthetic)
    {
        return Err(
            "managed-fleet fixture requires signed managed fleet and synthetic supervisor mode"
                .into(),
        );
    }
    let soyuz = if managed_fleet_enabled {
        let identity_path = required_path("SOYUZ_FLEET_IDENTITY_FILE")?;
        if !identity_path.is_absolute() {
            return Err("SOYUZ_FLEET_IDENTITY_FILE must be an absolute path".into());
        }
        let generation = required("SOYUZ_FLEET_GENERATION")?
            .parse::<u32>()
            .ok()
            .filter(|generation| (1..=999_999_999).contains(generation))
            .ok_or("SOYUZ_FLEET_GENERATION is invalid")?;
        let identity =
            fossil_soyuz::fleet::Identity::open(&identity_path, worker_id.clone(), generation)?;
        #[cfg(feature = "managed-fleet-qualification")]
        if managed_fleet_fixture_enabled {
            let ca = read_fixture_ca_file(&required_path("SOYUZ_FLEET_FIXTURE_CA_FILE")?)?;
            SoyuzClient::signed_with_fixture_ca(origin, identity, &ca, Duration::from_secs(10))?
        } else {
            SoyuzClient::signed(origin, identity)?
        }
        #[cfg(not(feature = "managed-fleet-qualification"))]
        SoyuzClient::signed(origin, identity)?
    } else {
        let soyuz_token = read_secret_file("SOYUZ_WORKER_API_TOKEN_FILE")?;
        let soyuz_config = SoyuzClientConfig::new(origin, soyuz_token, Duration::from_secs(10))?;
        SoyuzClient::new(soyuz_config)?
    };
    let ipc_token = read_ipc_token_file(required_path("FOSSIL_SUPERVISOR_IPC_TOKEN_FILE")?)?;
    let scenario = if managed_fleet_fixture_enabled {
        if std::env::var("FOSSIL_SUPERVISOR_SCENARIO").as_deref() != Ok("success") {
            return Err("managed-fleet fixture scenario must be success".into());
        }
        SyntheticScenario::Success
    } else if execution_mode == SupervisorExecutionMode::Synthetic {
        parse_scenario(&required("FOSSIL_SUPERVISOR_SCENARIO")?)?
    } else {
        SyntheticScenario::Success
    };
    let docker_socket = std::env::var_os("FOSSIL_SUPERVISOR_DOCKER_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/run/docker.sock"));
    let defaults = SupervisorLimitSettings::default();
    let mut settings = SupervisorLimitSettings {
        cpu_millicores: optional_u64("FOSSIL_SUPERVISOR_CPU_MILLICORES", defaults.cpu_millicores)?,
        memory_mib: optional_u64("FOSSIL_SUPERVISOR_MEMORY_MIB", defaults.memory_mib)?,
        pid_limit: optional_u64("FOSSIL_SUPERVISOR_PID_LIMIT", defaults.pid_limit)?,
        temporary_storage_mib: optional_u64(
            "FOSSIL_SUPERVISOR_TEMPORARY_STORAGE_MIB",
            defaults.temporary_storage_mib,
        )?,
        max_runtime: Duration::from_secs(optional_u64(
            "FOSSIL_SUPERVISOR_MAX_RUNTIME_SECONDS",
            defaults.max_runtime.as_secs(),
        )?),
        cancellation_grace: Duration::from_secs(optional_u64(
            "FOSSIL_SUPERVISOR_CANCELLATION_GRACE_SECONDS",
            defaults.cancellation_grace.as_secs(),
        )?),
        monitor_cadence: Duration::from_millis(optional_u64(
            "FOSSIL_SUPERVISOR_MONITOR_CADENCE_MILLIS",
            defaults.monitor_cadence.as_millis() as u64,
        )?),
        soyuz_unavailable_grace: Duration::from_secs(optional_u64(
            "FOSSIL_SUPERVISOR_SOYUZ_OUTAGE_GRACE_SECONDS",
            defaults.soyuz_unavailable_grace.as_secs(),
        )?),
        max_output_bytes: usize::try_from(optional_u64(
            "FOSSIL_SUPERVISOR_MAX_OUTPUT_BYTES",
            defaults.max_output_bytes as u64,
        )?)
        .map_err(|_| "FOSSIL_SUPERVISOR_MAX_OUTPUT_BYTES is too large")?,
    };
    if managed_fleet_fixture_enabled {
        settings.cpu_millicores = settings.cpu_millicores.min(500);
        settings.memory_mib = settings.memory_mib.min(256);
        settings.pid_limit = settings.pid_limit.min(32);
        settings.temporary_storage_mib = settings.temporary_storage_mib.min(16);
        settings.max_runtime = settings.max_runtime.min(Duration::from_secs(300));
        settings.cancellation_grace = settings.cancellation_grace.min(Duration::from_secs(10));
        settings.monitor_cadence = settings
            .monitor_cadence
            .clamp(Duration::from_millis(100), Duration::from_secs(1));
        settings.soyuz_unavailable_grace = settings
            .soyuz_unavailable_grace
            .min(Duration::from_secs(30));
        settings.max_output_bytes = settings.max_output_bytes.min(64 * 1024);
    }
    let limits = SupervisorLimits::new(settings)?;

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let store = SqliteStore::open(state_database)?;
    let soyuz = Arc::new(soyuz);
    let docker_config = runtime_config(
        execution_mode,
        image,
        docker_socket,
        limits,
        managed_fleet_fixture_enabled,
    )?;
    let supervisor =
        DockerSupervisor::connect(docker_config, store.clone(), soyuz, worker_id).await?;
    let server =
        SupervisorIpcServer::new(socket_path.clone(), ipc_token, scenario, store, supervisor)?;
    tracing::info!(
        socket = %socket_path.display(),
        execution_mode = ?execution_mode,
        "restricted supervisor IPC listening"
    );
    server.serve_until(shutdown_signal()).await?;
    Ok(())
}

fn runtime_config(
    execution_mode: SupervisorExecutionMode,
    image: Option<String>,
    docker_socket: PathBuf,
    limits: SupervisorLimits,
    _managed_fleet_fixture_enabled: bool,
) -> Result<DockerRuntimeConfig, Box<dyn std::error::Error>> {
    #[cfg(feature = "managed-fleet-qualification")]
    if _managed_fleet_fixture_enabled {
        if image.as_deref() != Some(fossil_storage::trusted_pi_worker_image()) {
            return Err("managed-fleet fixture requires the release-pinned Pi worker".into());
        }
        let fixture = PiFixtureRuntime {
            workspace_root: required_path("FOSSIL_SUPERVISOR_PI_WORKSPACE_ROOT")?,
            fixture_repository: required_path("FOSSIL_SUPERVISOR_PI_FIXTURE_SOURCE")?,
            repository_url: fossil_workspace::TEST_PI_FIXTURE_REPOSITORY_URL.to_owned(),
            git_ref: "main".to_owned(),
            fixture_commit: fossil_workspace::TEST_PI_FIXTURE_COMMIT.to_owned(),
            worker_network: required("FOSSIL_SUPERVISOR_PI_WORKER_NETWORK")?,
            gateway_ca_certificate: required_path("FOSSIL_SUPERVISOR_GATEWAY_CA_FILE")?,
            gateway_signing_key: read_secret_file("FOSSIL_SUPERVISOR_GATEWAY_SIGNING_KEY_FILE")?,
            gateway_auth_token: read_secret_file("FOSSIL_SUPERVISOR_GATEWAY_AUTH_TOKEN_FILE")?,
            model: "gateway/disposable-test-model".to_owned(),
            task_prompt: fossil_workspace::TEST_PI_FIXTURE_TASK_PROMPT.to_owned(),
            expected_file: "README.md".to_owned(),
            expected_contents: fossil_workspace::TEST_PI_FIXTURE_EXPECTED_README.to_vec(),
            preserve_workspace_after_terminal: false,
            test_instance_id: required("FOSSIL_SUPERVISOR_TEST_INSTANCE_ID")?,
        };
        return Ok(
            DockerRuntimeConfig::with_managed_fleet_fixture_for_qualification(
                docker_socket,
                limits,
                fixture,
            )?,
        );
    }
    if matches!(
        execution_mode,
        SupervisorExecutionMode::TestacodaPilot
            | SupervisorExecutionMode::TestacodaPr
            | SupervisorExecutionMode::TestacodaPrV2
            | SupervisorExecutionMode::TestacodaPrV3
            | SupervisorExecutionMode::TestacodaPrV4
    ) {
        let workspace_root = required_path("FOSSIL_SUPERVISOR_PI_WORKSPACE_ROOT")?;
        let worker_network = required("FOSSIL_SUPERVISOR_PI_WORKER_NETWORK")?;
        let gateway_ca_certificate = required_path("FOSSIL_SUPERVISOR_GATEWAY_CA_FILE")?;
        let gateway_signing_key = read_secret_file("FOSSIL_SUPERVISOR_GATEWAY_SIGNING_KEY_FILE")?;
        let model = required("FOSSIL_SUPERVISOR_PI_MODEL")?;
        let image = image.ok_or("FOSSIL_SUPERVISOR_IMAGE must be the trusted Pi worker digest")?;
        let pilot = TestacodaPilotRuntime {
            workspace_root,
            worker_network,
            gateway_ca_certificate,
            gateway_signing_key,
            model,
        };
        if execution_mode == SupervisorExecutionMode::TestacodaPrV3 {
            return Ok(DockerRuntimeConfig::with_testacoda_pr_v3(
                image,
                docker_socket,
                limits,
                pilot,
                required_path("FOSSIL_SUPERVISOR_TESTACODA_APPROVAL_FILE")?,
            )?);
        }
        if execution_mode == SupervisorExecutionMode::TestacodaPrV4 {
            return Ok(DockerRuntimeConfig::with_testacoda_pr_v4(
                image,
                docker_socket,
                limits,
                pilot,
                required_path("FOSSIL_SUPERVISOR_TESTACODA_APPROVAL_FILE")?,
            )?);
        }
        let constructor = if execution_mode == SupervisorExecutionMode::TestacodaPrV2 {
            DockerRuntimeConfig::with_testacoda_pr_v2
        } else if execution_mode == SupervisorExecutionMode::TestacodaPr {
            DockerRuntimeConfig::with_testacoda_pr
        } else {
            DockerRuntimeConfig::with_testacoda_pilot
        };
        return Ok(constructor(image, docker_socket, limits, pilot)?);
    }
    #[cfg(feature = "test-support")]
    if execution_mode == SupervisorExecutionMode::Synthetic
        && let Ok(test_image_id) = std::env::var("FOSSIL_SUPERVISOR_TEST_IMAGE_ID")
    {
        return Ok(DockerRuntimeConfig::with_test_image_id(
            test_image_id,
            docker_socket,
            limits,
        )?);
    }

    Ok(DockerRuntimeConfig::with_mode(
        execution_mode,
        image,
        docker_socket,
        limits,
    )?)
}

#[cfg(feature = "managed-fleet-qualification")]
fn read_fixture_ca_file(path: &std::path::Path) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.permissions().mode() & 0o022 != 0
        || metadata.len() == 0
        || metadata.len() > 64 * 1024
    {
        return Err(
            "SOYUZ_FLEET_FIXTURE_CA_FILE must be a regular, bounded, non-writable CA file".into(),
        );
    }
    Ok(std::fs::read(path)?)
}

fn required(name: &'static str) -> Result<String, Box<dyn std::error::Error>> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("missing required configuration {name}").into())
}

fn required_path(name: &'static str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let path = PathBuf::from(required(name)?);
    if !path.is_absolute() {
        return Err(format!("{name} must be an absolute path").into());
    }
    Ok(path)
}

fn optional_u64(name: &'static str, default: u64) -> Result<u64, Box<dyn std::error::Error>> {
    match std::env::var(name) {
        Ok(value) => value
            .parse::<u64>()
            .map_err(|_| format!("{name} must be an integer").into()),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(format!("{name} must be valid Unicode").into())
        }
    }
}

fn parse_scenario(value: &str) -> Result<SyntheticScenario, Box<dyn std::error::Error>> {
    match value {
        "success" => Ok(SyntheticScenario::Success),
        "controlled_failure" => Ok(SyntheticScenario::ControlledFailure),
        "timeout" => Ok(SyntheticScenario::Timeout),
        "cancellation" => Ok(SyntheticScenario::Cancellation),
        "bounded_output" => Ok(SyntheticScenario::BoundedOutput),
        "unexpected_termination" => Ok(SyntheticScenario::UnexpectedTermination),
        _ => Err("FOSSIL_SUPERVISOR_SCENARIO is not a supported synthetic scenario".into()),
    }
}

fn read_secret_file(variable: &'static str) -> Result<SecretString, Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    let path = PathBuf::from(required(variable)?);
    let metadata = std::fs::symlink_metadata(&path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(format!("{variable} must reference a regular file").into());
    }
    if metadata.permissions().mode() & 0o077 != 0 || metadata.len() > 4096 {
        return Err(format!("{variable} must be private and no larger than 4 KiB").into());
    }
    let mut value = std::fs::read_to_string(path)?;
    while value.ends_with('\n') || value.ends_with('\r') {
        value.pop();
    }
    if !(1..=4096).contains(&value.len())
        || !value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(format!("{variable} contains an invalid token").into());
    }
    Ok(SecretString::from(value))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("register SIGTERM handler");
        signal.recv().await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
