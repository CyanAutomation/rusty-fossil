use fossil_core::ids::WorkerId;
use fossil_queue::CloudflareQueueConfig;
use fossil_senku::{SenkuClient, SenkuClientConfig};
use fossil_soyuz::{SoyuzClient, SoyuzClientConfig};
use fossil_supervisor::SupervisorIpcClient;
use secrecy::{ExposeSecret, SecretString};
use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;
use thiserror::Error;
use url::Url;

const MAX_SECRET_BYTES: usize = 4096;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("configuration value {0} is invalid")]
    InvalidValue(&'static str),
    #[error("required execution configuration is missing: {0}")]
    MissingRequiredConfiguration(String),
    #[error("secret file configured by {0} could not be read safely")]
    InvalidSecretFile(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DeploymentMode {
    Development,
    Production,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueIntakeMode {
    /// Recovery and callback replay may run, but no new Queue leases are pulled.
    Paused,
    /// Explicitly enabled for an operator-controlled, isolated Queue.
    Controlled,
}

impl QueueIntakeMode {
    fn parse(value: Option<&str>) -> Result<Self, ConfigError> {
        match value.unwrap_or("paused") {
            "paused" => Ok(Self::Paused),
            "controlled" => Ok(Self::Controlled),
            _ => Err(ConfigError::InvalidValue("RUSTY_FOSSIL_QUEUE_INTAKE")),
        }
    }
}

impl DeploymentMode {
    fn parse(value: Option<&str>) -> Result<Self, ConfigError> {
        match value.unwrap_or("production") {
            "development" => Ok(Self::Development),
            "production" => Ok(Self::Production),
            _ => Err(ConfigError::InvalidValue("RUSTY_FOSSIL_ENV")),
        }
    }
}

impl fmt::Debug for DeploymentMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Development => "Development",
            Self::Production => "Production",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    fn parse(value: Option<&str>) -> Result<Self, ConfigError> {
        match value.unwrap_or("info") {
            "error" => Ok(Self::Error),
            "warn" => Ok(Self::Warn),
            "info" => Ok(Self::Info),
            "debug" => Ok(Self::Debug),
            "trace" => Ok(Self::Trace),
            _ => Err(ConfigError::InvalidValue("RUSTY_FOSSIL_LOG_LEVEL")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

#[derive(Clone)]
pub struct AppConfig {
    pub mode: DeploymentMode,
    pub soyuz_api_origin: Option<Url>,
    pub worker_api_token: Option<SecretString>,
    pub cloudflare_account_id: Option<String>,
    pub cloudflare_queue_id: Option<String>,
    pub controlled_queue_id: Option<String>,
    pub cloudflare_queue_token: Option<SecretString>,
    pub cloudflare_queue_visibility_timeout_ms: u32,
    pub worker_id: Option<WorkerId>,
    pub senku_api_origin: Option<Url>,
    pub senku_api_token: Option<SecretString>,
    pub supervisor_socket_path: Option<PathBuf>,
    pub supervisor_ipc_token_file: Option<PathBuf>,
    pub testacoda_pilot_enabled: bool,
    pub testacoda_pr_enabled: bool,
    pub testacoda_pr_v2_enabled: bool,
    pub testacoda_pr_v3_enabled: bool,
    pub testacoda_pr_v4_enabled: bool,
    pub testacoda_approval_file: Option<PathBuf>,
    pub queue_intake_mode: QueueIntakeMode,
    pub managed_fleet_enabled: bool,
    pub managed_fleet_synthetic_fixture_enabled: bool,
    pub managed_fleet_fixture_ca_file: Option<PathBuf>,
    pub fleet_identity_file: Option<PathBuf>,
    pub fleet_generation: Option<u32>,
    pub managed_fleet_heartbeat_interval: Duration,
    pub polling_interval: Duration,
    pub request_timeout: Duration,
    pub state_dir: PathBuf,
    pub log_level: LogLevel,
    pub bind: SocketAddr,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("mode", &self.mode)
            .field(
                "soyuz_api_origin_configured",
                &self.soyuz_api_origin.is_some(),
            )
            .field(
                "worker_api_token",
                &self.worker_api_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "cloudflare_account_id_configured",
                &self.cloudflare_account_id.is_some(),
            )
            .field(
                "cloudflare_queue_id_configured",
                &self.cloudflare_queue_id.is_some(),
            )
            .field(
                "cloudflare_queue_token",
                &self.cloudflare_queue_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("worker_id_configured", &self.worker_id.is_some())
            .field(
                "senku_api_origin_configured",
                &self.senku_api_origin.is_some(),
            )
            .field(
                "senku_api_token",
                &self.senku_api_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "supervisor_socket_configured",
                &self.supervisor_socket_path.is_some(),
            )
            .field(
                "supervisor_ipc_token_file_configured",
                &self.supervisor_ipc_token_file.is_some(),
            )
            .field("queue_intake_mode", &self.queue_intake_mode)
            .field("managed_fleet_enabled", &self.managed_fleet_enabled)
            .field(
                "managed_fleet_synthetic_fixture_enabled",
                &self.managed_fleet_synthetic_fixture_enabled,
            )
            .field(
                "managed_fleet_fixture_ca_file_configured",
                &self.managed_fleet_fixture_ca_file.is_some(),
            )
            .field(
                "fleet_identity_file_configured",
                &self.fleet_identity_file.is_some(),
            )
            .field("fleet_generation", &self.fleet_generation)
            .field(
                "managed_fleet_heartbeat_interval",
                &self.managed_fleet_heartbeat_interval,
            )
            .field("testacoda_pilot_enabled", &self.testacoda_pilot_enabled)
            .field("testacoda_pr_enabled", &self.testacoda_pr_enabled)
            .field("testacoda_pr_v2_enabled", &self.testacoda_pr_v2_enabled)
            .field("testacoda_pr_v3_enabled", &self.testacoda_pr_v3_enabled)
            .field("testacoda_pr_v4_enabled", &self.testacoda_pr_v4_enabled)
            .field(
                "controlled_queue_id_configured",
                &self.controlled_queue_id.is_some(),
            )
            .field(
                "cloudflare_queue_visibility_timeout_ms",
                &self.cloudflare_queue_visibility_timeout_ms,
            )
            .field("polling_interval", &self.polling_interval)
            .field("request_timeout", &self.request_timeout)
            .field(
                "state_dir_configured",
                &!self.state_dir.as_os_str().is_empty(),
            )
            .field("log_level", &self.log_level)
            .field("bind", &self.bind)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadinessReport {
    pub ready: bool,
    pub execution_ready: bool,
    pub execution_handoff_ready: bool,
    pub state_store_ready: bool,
    pub soyuz_configured: bool,
    pub queue_configured: bool,
    pub queue_transport_healthy: Option<bool>,
    pub recovery_backlog_healthy: bool,
    pub outbox_backpressured: bool,
    pub callbacks_pending: u64,
    pub callbacks_blocked: u64,
    pub oldest_pending_callback_age_ms: Option<u64>,
    pub docker_supervisor_available: Option<bool>,
    pub synthetic_execution_available: bool,
    pub production_coding_execution_ready: bool,
    pub senku_configured: bool,
    pub senku_advisory_healthy: Option<bool>,
    pub runtime_coordinator_active: bool,
    pub recovery_active: bool,
    pub callback_replay_active: bool,
    pub queue_intake_active: bool,
    pub supervisor_ipc_configured: bool,
    pub missing_dependencies: Vec<String>,
    pub limitations: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuntimeStatus {
    pub coordinator_active: bool,
    pub recovery_active: bool,
    pub callback_replay_active: bool,
    pub queue_intake_active: bool,
}

impl AppConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_pairs(std::env::vars())
    }

    pub fn from_pairs(
        pairs: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, ConfigError> {
        let values: HashMap<String, String> = pairs.into_iter().collect();
        let get = |key: &str| {
            values
                .get(key)
                .map(String::as_str)
                .filter(|v| !v.trim().is_empty())
        };
        let mode = DeploymentMode::parse(get("RUSTY_FOSSIL_ENV"))?;
        let managed_fleet_enabled = match get("RUSTY_FOSSIL_MANAGED_FLEET_ENABLED") {
            None | Some("false") => false,
            Some("true") => true,
            _ => {
                return Err(ConfigError::InvalidValue(
                    "RUSTY_FOSSIL_MANAGED_FLEET_ENABLED",
                ));
            }
        };
        let managed_fleet_synthetic_fixture_enabled =
            match get("RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE") {
                None | Some("false") => false,
                Some("true") => true,
                _ => {
                    return Err(ConfigError::InvalidValue(
                        "RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE",
                    ));
                }
            };
        #[cfg(feature = "managed-fleet-qualification")]
        let managed_fleet_fixture_ca_file = get("SOYUZ_FLEET_FIXTURE_CA_FILE").map(PathBuf::from);
        #[cfg(not(feature = "managed-fleet-qualification"))]
        let managed_fleet_fixture_ca_file = None;
        let soyuz_api_origin = get("SOYUZ_API_ORIGIN")
            .map(|value| parse_api_origin(value, mode))
            .transpose()?;
        let worker_api_token = if managed_fleet_enabled {
            None
        } else {
            read_secret(
                &values,
                "SOYUZ_WORKER_API_TOKEN_FILE",
                "SOYUZ_WORKER_API_TOKEN",
            )?
        };
        let cloudflare_queue_token = if managed_fleet_enabled {
            None
        } else {
            read_secret(
                &values,
                "CLOUDFLARE_QUEUE_TOKEN_FILE",
                "CLOUDFLARE_QUEUE_TOKEN",
            )?
        };
        let cloudflare_account_id = get("CLOUDFLARE_ACCOUNT_ID")
            .map(|value| parse_resource_id(value, "CLOUDFLARE_ACCOUNT_ID"))
            .transpose()?;
        let cloudflare_queue_id = get("CLOUDFLARE_QUEUE_ID")
            .map(|value| parse_resource_id(value, "CLOUDFLARE_QUEUE_ID"))
            .transpose()?;
        let controlled_queue_id = get("RUSTY_FOSSIL_CONTROLLED_QUEUE_ID")
            .map(|value| parse_resource_id(value, "RUSTY_FOSSIL_CONTROLLED_QUEUE_ID"))
            .transpose()?;
        let worker_id = get("SOYUZ_WORKER_ID")
            .map(|value| {
                WorkerId::parse(value).map_err(|_| ConfigError::InvalidValue("SOYUZ_WORKER_ID"))
            })
            .transpose()?;
        let fleet_identity_file = get("SOYUZ_FLEET_IDENTITY_FILE").map(PathBuf::from);
        let fleet_generation = get("SOYUZ_FLEET_GENERATION")
            .map(|value| {
                parse_bounded_u32(Some(value), 1, 1, 999_999_999, "SOYUZ_FLEET_GENERATION")
            })
            .transpose()?;
        let senku_api_origin = get("SENKU_API_ORIGIN")
            .map(|value| parse_senku_api_origin(value, mode))
            .transpose()?;
        let senku_api_token =
            read_secret(&values, "SENKU_CLIENT_TOKEN_FILE", "SENKU_CLIENT_TOKEN")?;
        let supervisor_socket_path = get("RUSTY_FOSSIL_SUPERVISOR_SOCKET").map(PathBuf::from);
        let supervisor_ipc_token_file =
            get("RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE").map(PathBuf::from);
        let testacoda_pilot_enabled = match get("RUSTY_FOSSIL_TESTACODA_PILOT") {
            None | Some("false") => false,
            Some("true") => true,
            _ => return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PILOT")),
        };
        let testacoda_pr_enabled = match get("RUSTY_FOSSIL_TESTACODA_PR") {
            None | Some("false") => false,
            Some("true") => true,
            _ => return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR")),
        };
        let testacoda_pr_v2_enabled = match get("RUSTY_FOSSIL_TESTACODA_PR_V2") {
            None | Some("false") => false,
            Some("true") => true,
            _ => return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V2")),
        };
        let testacoda_pr_v3_enabled = match get("RUSTY_FOSSIL_TESTACODA_PR_V3") {
            None | Some("false") => false,
            Some("true") => true,
            _ => return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V3")),
        };
        let testacoda_pr_v4_enabled = match get("RUSTY_FOSSIL_TESTACODA_PR_V4") {
            None | Some("false") => false,
            Some("true") => true,
            _ => return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V4")),
        };
        if testacoda_pr_v4_enabled
            && (testacoda_pr_v3_enabled
                || testacoda_pr_v2_enabled
                || testacoda_pr_enabled
                || testacoda_pilot_enabled)
        {
            return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V4"));
        }
        if testacoda_pr_v3_enabled
            && (testacoda_pr_v2_enabled || testacoda_pr_enabled || testacoda_pilot_enabled)
        {
            return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V3"));
        }
        if testacoda_pr_enabled && testacoda_pilot_enabled {
            return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR"));
        }
        if testacoda_pr_v2_enabled && (testacoda_pr_enabled || testacoda_pilot_enabled) {
            return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V2"));
        }
        let queue_intake_mode = QueueIntakeMode::parse(get("RUSTY_FOSSIL_QUEUE_INTAKE"))?;
        if supervisor_socket_path.is_some() != supervisor_ipc_token_file.is_some() {
            return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_SUPERVISOR_IPC"));
        }
        if senku_api_token.as_ref().is_some_and(|token| {
            let token = token.expose_secret();
            !(32..=1_024).contains(&token.len())
                || !token.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
        }) {
            return Err(ConfigError::InvalidValue("SENKU_CLIENT_TOKEN"));
        }
        let cloudflare_queue_visibility_timeout_ms = parse_bounded_u32(
            get("CLOUDFLARE_QUEUE_VISIBILITY_TIMEOUT_MS"),
            60_000,
            1_000,
            43_200_000,
            "CLOUDFLARE_QUEUE_VISIBILITY_TIMEOUT_MS",
        )?;
        let polling_interval = parse_seconds(
            get("RUSTY_FOSSIL_POLL_INTERVAL_SECONDS"),
            5,
            1,
            3600,
            "RUSTY_FOSSIL_POLL_INTERVAL_SECONDS",
        )?;
        let request_timeout = parse_seconds(
            get("RUSTY_FOSSIL_REQUEST_TIMEOUT_SECONDS"),
            10,
            1,
            300,
            "RUSTY_FOSSIL_REQUEST_TIMEOUT_SECONDS",
        )?;
        let managed_fleet_heartbeat_interval = parse_seconds(
            get("RUSTY_FOSSIL_MANAGED_HEARTBEAT_SECONDS"),
            60,
            15,
            300,
            "RUSTY_FOSSIL_MANAGED_HEARTBEAT_SECONDS",
        )?;
        let state_dir = PathBuf::from(get("RUSTY_FOSSIL_STATE_DIR").unwrap_or("./state"));
        let log_level = LogLevel::parse(get("RUSTY_FOSSIL_LOG_LEVEL"))?;
        let bind = get("RUSTY_FOSSIL_BIND")
            .unwrap_or("127.0.0.1:8080")
            .parse::<SocketAddr>()
            .map_err(|_| ConfigError::InvalidValue("RUSTY_FOSSIL_BIND"))?;

        let config = Self {
            mode,
            soyuz_api_origin,
            worker_api_token,
            cloudflare_account_id,
            cloudflare_queue_id,
            controlled_queue_id,
            cloudflare_queue_token,
            cloudflare_queue_visibility_timeout_ms,
            worker_id,
            senku_api_origin,
            senku_api_token,
            supervisor_socket_path,
            supervisor_ipc_token_file,
            testacoda_pilot_enabled,
            testacoda_pr_enabled,
            testacoda_pr_v2_enabled,
            testacoda_pr_v3_enabled,
            testacoda_pr_v4_enabled,
            testacoda_approval_file: get("RUSTY_FOSSIL_TESTACODA_APPROVAL_FILE").map(PathBuf::from),
            queue_intake_mode,
            managed_fleet_enabled,
            managed_fleet_synthetic_fixture_enabled,
            managed_fleet_fixture_ca_file,
            fleet_identity_file,
            fleet_generation,
            managed_fleet_heartbeat_interval,
            polling_interval,
            request_timeout,
            state_dir,
            log_level,
            bind,
        };
        if managed_fleet_enabled {
            if config.soyuz_api_origin.is_none()
                || config.worker_id.is_none()
                || config.fleet_identity_file.is_none()
                || config.fleet_generation.is_none()
                || config.supervisor_socket_path.is_none()
                || config.supervisor_ipc_token_file.is_none()
            {
                return Err(ConfigError::MissingRequiredConfiguration(
                    "managed fleet requires signed Soyuz identity and authenticated supervisor IPC configuration".to_owned(),
                ));
            }
            if config
                .soyuz_api_origin
                .as_ref()
                .is_some_and(|origin| fossil_soyuz::fleet::validate_origin(origin).is_err())
            {
                return Err(ConfigError::InvalidValue("SOYUZ_API_ORIGIN"));
            }
            if config
                .fleet_identity_file
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
            {
                return Err(ConfigError::InvalidValue("SOYUZ_FLEET_IDENTITY_FILE"));
            }
            if config.queue_intake_mode == QueueIntakeMode::Controlled {
                return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_QUEUE_INTAKE"));
            }
        }
        if config.managed_fleet_synthetic_fixture_enabled {
            #[cfg(not(feature = "managed-fleet-qualification"))]
            return Err(ConfigError::InvalidValue(
                "RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE",
            ));
            #[cfg(feature = "managed-fleet-qualification")]
            {
                if !config.managed_fleet_enabled
                    || config.queue_intake_mode != QueueIntakeMode::Paused
                    || config.testacoda_pilot_enabled
                    || config.testacoda_pr_enabled
                    || config.testacoda_pr_v2_enabled
                    || config.testacoda_pr_v3_enabled
                    || config.testacoda_pr_v4_enabled
                {
                    return Err(ConfigError::InvalidValue(
                        "RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE",
                    ));
                }
                let path = config.managed_fleet_fixture_ca_file.as_deref().ok_or(
                    ConfigError::MissingRequiredConfiguration(
                        "managed-fleet fixture requires SOYUZ_FLEET_FIXTURE_CA_FILE".to_owned(),
                    ),
                )?;
                if !path.is_absolute() {
                    return Err(ConfigError::InvalidValue("SOYUZ_FLEET_FIXTURE_CA_FILE"));
                }
            }
        } else if config.managed_fleet_fixture_ca_file.is_some() {
            return Err(ConfigError::InvalidValue("SOYUZ_FLEET_FIXTURE_CA_FILE"));
        }
        if config.testacoda_pilot_enabled
            || config.testacoda_pr_enabled
            || config.testacoda_pr_v2_enabled
            || config.testacoda_pr_v3_enabled
            || config.testacoda_pr_v4_enabled
        {
            let soyuz_identity_configured = config.soyuz_api_origin.is_some()
                && config.worker_id.is_some()
                && if config.managed_fleet_enabled {
                    config.fleet_identity_file.is_some() && config.fleet_generation.is_some()
                } else {
                    config.worker_api_token.is_some()
                };
            let supervisor_configured = config.supervisor_socket_path.is_some()
                && config.supervisor_ipc_token_file.is_some();
            if !(soyuz_identity_configured && supervisor_configured) {
                return Err(ConfigError::MissingRequiredConfiguration(
                    "Testacoda profiles require Soyuz identity and authenticated supervisor IPC"
                        .to_owned(),
                ));
            }
        }
        if config.testacoda_pr_v3_enabled || config.testacoda_pr_v4_enabled {
            let path =
                config
                    .testacoda_approval_file
                    .as_deref()
                    .ok_or(ConfigError::InvalidValue(
                        "RUSTY_FOSSIL_TESTACODA_APPROVAL_FILE",
                    ))?;
            let approval = if config.testacoda_pr_v4_enabled {
                fossil_supervisor::TaskApproval::read_portfolio_v4(path)
            } else {
                fossil_supervisor::TaskApproval::read(path)
            };
            approval
                .map_err(|_| ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_APPROVAL_FILE"))?;
        }
        if config.queue_intake_mode == QueueIntakeMode::Controlled {
            let queue_configured = config.cloudflare_account_id.is_some()
                && config.controlled_queue_id.is_some()
                && config.cloudflare_queue_token.is_some();
            let soyuz_configured = config.soyuz_api_origin.is_some()
                && config.worker_api_token.is_some()
                && config.worker_id.is_some();
            let supervisor_configured = config.supervisor_socket_path.is_some()
                && config.supervisor_ipc_token_file.is_some();
            if !(queue_configured && soyuz_configured && supervisor_configured) {
                return Err(ConfigError::MissingRequiredConfiguration(
                    "controlled Queue intake requires Soyuz, Cloudflare Queue, worker ID, and authenticated supervisor IPC".to_owned(),
                ));
            }
            if config.controlled_queue_id == config.cloudflare_queue_id {
                return Err(ConfigError::InvalidValue(
                    "RUSTY_FOSSIL_CONTROLLED_QUEUE_ID",
                ));
            }
        }
        Ok(config)
    }

    pub fn readiness_report(&self, state_store_ready: bool) -> ReadinessReport {
        self.readiness_report_with_state(state_store_ready, false, None)
    }

    pub fn cloudflare_queue_config(&self) -> Result<Option<CloudflareQueueConfig>, ConfigError> {
        if self.managed_fleet_enabled {
            return Ok(None);
        }
        let queue_id = match self.queue_intake_mode {
            QueueIntakeMode::Paused => self.cloudflare_queue_id.as_ref(),
            QueueIntakeMode::Controlled => self.controlled_queue_id.as_ref(),
        };
        let (Some(account_id), Some(queue_id), Some(api_token)) = (
            self.cloudflare_account_id.as_ref(),
            queue_id,
            self.cloudflare_queue_token.as_ref(),
        ) else {
            return Ok(None);
        };
        CloudflareQueueConfig::new(
            account_id.clone(),
            queue_id.clone(),
            api_token.clone(),
            self.request_timeout,
            self.cloudflare_queue_visibility_timeout_ms,
        )
        .map(Some)
        .map_err(|_| ConfigError::InvalidValue("Cloudflare Queue configuration"))
    }

    pub fn senku_client(&self) -> Result<Option<SenkuClient>, ConfigError> {
        let (Some(origin), Some(token)) = (&self.senku_api_origin, &self.senku_api_token) else {
            return Ok(None);
        };
        let config = SenkuClientConfig::new(origin.clone(), token.clone(), self.request_timeout)
            .map_err(|_| ConfigError::InvalidValue("SENKU_API_CONFIGURATION"))?;
        SenkuClient::new(config)
            .map(Some)
            .map_err(|_| ConfigError::InvalidValue("SENKU_API_CONFIGURATION"))
    }

    pub fn soyuz_client(&self) -> Result<Option<SoyuzClient>, ConfigError> {
        if self.managed_fleet_enabled {
            return Ok(None);
        }
        let (Some(origin), Some(token)) = (&self.soyuz_api_origin, &self.worker_api_token) else {
            return Ok(None);
        };
        let config = SoyuzClientConfig::new(origin.clone(), token.clone(), self.request_timeout)
            .map_err(|_| ConfigError::InvalidValue("SOYUZ_API_CONFIGURATION"))?;
        SoyuzClient::new(config)
            .map(Some)
            .map_err(|_| ConfigError::InvalidValue("SOYUZ_API_CONFIGURATION"))
    }

    pub fn managed_fleet_client(&self) -> Result<Option<SoyuzClient>, ConfigError> {
        if !self.managed_fleet_enabled {
            return Ok(None);
        }
        let (Some(origin), Some(worker_id), Some(identity_file), Some(generation)) = (
            &self.soyuz_api_origin,
            &self.worker_id,
            &self.fleet_identity_file,
            self.fleet_generation,
        ) else {
            return Err(ConfigError::MissingRequiredConfiguration(
                "managed fleet identity is incomplete".to_owned(),
            ));
        };
        let identity =
            fossil_soyuz::fleet::Identity::open(identity_file, worker_id.clone(), generation)
                .map_err(|_| ConfigError::InvalidSecretFile("SOYUZ_FLEET_IDENTITY_FILE"))?;
        #[cfg(feature = "managed-fleet-qualification")]
        if self.managed_fleet_synthetic_fixture_enabled {
            let path = self
                .managed_fleet_fixture_ca_file
                .as_deref()
                .ok_or(ConfigError::InvalidValue("SOYUZ_FLEET_FIXTURE_CA_FILE"))?;
            let ca_pem = read_fixture_ca_file(path)?;
            return fossil_soyuz::SoyuzClient::signed_with_fixture_ca(
                origin.clone(),
                identity,
                &ca_pem,
                self.request_timeout,
            )
            .map(Some)
            .map_err(|_| ConfigError::InvalidValue("SOYUZ_API_CONFIGURATION"));
        }
        SoyuzClient::signed_with_timeout(origin.clone(), identity, self.request_timeout)
            .map(Some)
            .map_err(|_| ConfigError::InvalidValue("SOYUZ_API_CONFIGURATION"))
    }

    pub fn supervisor_client(&self) -> Result<Option<SupervisorIpcClient>, ConfigError> {
        let (Some(socket), Some(token_file)) = (
            &self.supervisor_socket_path,
            &self.supervisor_ipc_token_file,
        ) else {
            return Ok(None);
        };
        if !socket.is_absolute() {
            return Err(ConfigError::InvalidValue("RUSTY_FOSSIL_SUPERVISOR_SOCKET"));
        }
        SupervisorIpcClient::from_token_file(socket, token_file)
            .map(Some)
            .map_err(|_| ConfigError::InvalidSecretFile("RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE"))
    }

    pub fn readiness_report_with_state(
        &self,
        state_store_ready: bool,
        recovery_backlog_healthy: bool,
        queue_transport_healthy: Option<bool>,
    ) -> ReadinessReport {
        self.readiness_report_with_runtime(
            state_store_ready,
            recovery_backlog_healthy,
            queue_transport_healthy,
            RuntimeStatus::default(),
        )
    }

    pub fn readiness_report_with_runtime(
        &self,
        state_store_ready: bool,
        recovery_backlog_healthy: bool,
        queue_transport_healthy: Option<bool>,
        runtime: RuntimeStatus,
    ) -> ReadinessReport {
        let soyuz_identity_configured = self.soyuz_api_origin.is_some()
            && self.worker_id.is_some()
            && if self.managed_fleet_enabled {
                self.fleet_identity_file.is_some() && self.fleet_generation.is_some()
            } else {
                self.worker_api_token.is_some()
            };
        let soyuz_configured = soyuz_identity_configured;
        let queue_id_configured = match self.queue_intake_mode {
            QueueIntakeMode::Paused => self.cloudflare_queue_id.is_some(),
            QueueIntakeMode::Controlled => self.controlled_queue_id.is_some(),
        };
        let queue_configured = self.cloudflare_account_id.is_some()
            && queue_id_configured
            && self.cloudflare_queue_token.is_some();
        let mut missing_dependencies = Vec::new();
        let mut required_configuration = vec![
            (self.soyuz_api_origin.is_some(), "soyuz_api_origin"),
            (self.worker_id.is_some(), "soyuz_worker_id"),
        ];
        if self.managed_fleet_enabled {
            required_configuration.extend([
                (
                    self.fleet_identity_file.is_some(),
                    "soyuz_fleet_identity_file",
                ),
                (self.fleet_generation.is_some(), "soyuz_fleet_generation"),
            ]);
        } else {
            required_configuration
                .push((self.worker_api_token.is_some(), "soyuz_worker_api_token"));
            required_configuration.extend([
                (
                    self.cloudflare_account_id.is_some(),
                    "cloudflare_account_id",
                ),
                (queue_id_configured, "cloudflare_queue_id"),
                (
                    self.cloudflare_queue_token.is_some(),
                    "cloudflare_queue_token",
                ),
            ]);
        }
        for (configured, name) in required_configuration {
            if !configured {
                missing_dependencies.push(name.to_owned());
            }
        }
        if !state_store_ready {
            missing_dependencies.push("state_store".to_owned());
        }
        let supervisor_configured =
            self.supervisor_socket_path.is_some() && self.supervisor_ipc_token_file.is_some();
        let mut limitations = vec![
            "queue_transport_not_probed".to_owned(),
            "production_coding_execution_unavailable".to_owned(),
        ];
        if !runtime.coordinator_active {
            limitations.push("runtime_coordinator_inactive".to_owned());
        }
        if !runtime.recovery_active {
            limitations.push("recovery_inactive".to_owned());
        }
        if !runtime.callback_replay_active {
            limitations.push("callback_replay_inactive".to_owned());
        }
        if !runtime.queue_intake_active {
            limitations.push("queue_intake_paused".to_owned());
        }
        if !supervisor_configured {
            limitations.push("synthetic_supervisor_not_wired".to_owned());
        }
        if self.queue_intake_mode == QueueIntakeMode::Controlled && !supervisor_configured {
            missing_dependencies.push("supervisor_ipc".to_owned());
        }
        let execution_handoff_ready = state_store_ready
            && soyuz_configured
            && queue_configured
            && runtime.queue_intake_active
            && supervisor_configured
            && recovery_backlog_healthy
            && queue_transport_healthy == Some(true)
            && runtime.coordinator_active
            && runtime.recovery_active
            && runtime.callback_replay_active
            && !limitations.contains(&"queue_intake_paused".to_owned());
        let execution_ready = execution_handoff_ready;
        // Service readiness is local availability: the state store works and
        // there is no unresolved recovery backlog. Execution readiness is a
        // separate gate because Queue or workload support may be disabled.
        let ready = state_store_ready && recovery_backlog_healthy;
        ReadinessReport {
            ready,
            execution_ready,
            execution_handoff_ready,
            state_store_ready,
            soyuz_configured,
            queue_configured,
            queue_transport_healthy,
            recovery_backlog_healthy,
            outbox_backpressured: false,
            callbacks_pending: 0,
            callbacks_blocked: 0,
            oldest_pending_callback_age_ms: None,
            docker_supervisor_available: None,
            synthetic_execution_available: false,
            production_coding_execution_ready: false,
            senku_configured: self.senku_api_origin.is_some() && self.senku_api_token.is_some(),
            senku_advisory_healthy: None,
            runtime_coordinator_active: runtime.coordinator_active,
            recovery_active: runtime.recovery_active,
            callback_replay_active: runtime.callback_replay_active,
            queue_intake_active: runtime.queue_intake_active,
            supervisor_ipc_configured: supervisor_configured,
            missing_dependencies,
            limitations,
        }
    }

    pub fn require_execution_configuration(&self) -> Result<(), ConfigError> {
        let report = self.readiness_report(true);
        if report.missing_dependencies.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::MissingRequiredConfiguration(
                report.missing_dependencies.join(", "),
            ))
        }
    }
}

fn parse_api_origin(value: &str, mode: DeploymentMode) -> Result<Url, ConfigError> {
    let url = Url::parse(value).map_err(|_| ConfigError::InvalidValue("SOYUZ_API_ORIGIN"))?;
    let https = url.scheme() == "https";
    let development_loopback =
        mode == DeploymentMode::Development && url.scheme() == "http" && is_loopback(&url);
    if (!https && !development_loopback)
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ConfigError::InvalidValue("SOYUZ_API_ORIGIN"));
    }
    Ok(url)
}

fn parse_senku_api_origin(value: &str, mode: DeploymentMode) -> Result<Url, ConfigError> {
    let url = Url::parse(value).map_err(|_| ConfigError::InvalidValue("SENKU_API_ORIGIN"))?;
    let https = url.scheme() == "https";
    let development_loopback =
        mode == DeploymentMode::Development && url.scheme() == "http" && is_loopback(&url);
    if (!https && !development_loopback)
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ConfigError::InvalidValue("SENKU_API_ORIGIN"));
    }
    Ok(url)
}

fn is_loopback(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .parse::<IpAddr>()
            .map(|address| address.is_loopback())
            .unwrap_or(false),
        None => false,
    }
}

fn parse_resource_id(value: &str, name: &'static str) -> Result<String, ConfigError> {
    if value.is_empty()
        || value.len() > 32
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(ConfigError::InvalidValue(name));
    }
    Ok(value.to_owned())
}

fn parse_seconds(
    value: Option<&str>,
    default: u64,
    min: u64,
    max: u64,
    name: &'static str,
) -> Result<Duration, ConfigError> {
    let parsed = value
        .map(str::parse::<u64>)
        .transpose()
        .map_err(|_| ConfigError::InvalidValue(name))?
        .unwrap_or(default);
    if !(min..=max).contains(&parsed) {
        return Err(ConfigError::InvalidValue(name));
    }
    Ok(Duration::from_secs(parsed))
}

fn parse_bounded_u32(
    value: Option<&str>,
    default: u32,
    minimum: u32,
    maximum: u32,
    name: &'static str,
) -> Result<u32, ConfigError> {
    let Some(value) = value else {
        return Ok(default);
    };
    let parsed = value
        .parse::<u32>()
        .map_err(|_| ConfigError::InvalidValue(name))?;
    if !(minimum..=maximum).contains(&parsed) {
        return Err(ConfigError::InvalidValue(name));
    }
    Ok(parsed)
}

#[cfg(feature = "managed-fleet-qualification")]
fn read_fixture_ca_file(path: &std::path::Path) -> Result<Vec<u8>, ConfigError> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| ConfigError::InvalidSecretFile("SOYUZ_FLEET_FIXTURE_CA_FILE"))?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.permissions().mode() & 0o022 != 0
        || metadata.len() == 0
        || metadata.len() > 64 * 1024
    {
        return Err(ConfigError::InvalidSecretFile(
            "SOYUZ_FLEET_FIXTURE_CA_FILE",
        ));
    }
    let mut ca = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(64 * 1024 + 1).read_to_end(&mut ca))
        .map_err(|_| ConfigError::InvalidSecretFile("SOYUZ_FLEET_FIXTURE_CA_FILE"))?;
    if ca.is_empty() || ca.len() > 64 * 1024 {
        return Err(ConfigError::InvalidSecretFile(
            "SOYUZ_FLEET_FIXTURE_CA_FILE",
        ));
    }
    Ok(ca)
}

fn read_secret(
    values: &HashMap<String, String>,
    file_key: &'static str,
    env_key: &'static str,
) -> Result<Option<SecretString>, ConfigError> {
    if let Some(path) = values.get(file_key).filter(|path| !path.trim().is_empty()) {
        let file =
            std::fs::File::open(path).map_err(|_| ConfigError::InvalidSecretFile(file_key))?;
        return read_secret_contents(file, file_key);
    }
    values
        .get(env_key)
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .map(|value| normalize_secret(value, env_key))
        .transpose()
        .map(Option::flatten)
}

fn read_secret_contents(
    reader: impl Read,
    file_key: &'static str,
) -> Result<Option<SecretString>, ConfigError> {
    let mut value = String::new();
    reader
        .take((MAX_SECRET_BYTES + 1) as u64)
        .read_to_string(&mut value)
        .map_err(|_| ConfigError::InvalidSecretFile(file_key))?;
    if value.len() > MAX_SECRET_BYTES {
        return Err(ConfigError::InvalidSecretFile(file_key));
    }
    normalize_secret(value, file_key)
}

fn normalize_secret(
    value: String,
    name: &'static str,
) -> Result<Option<SecretString>, ConfigError> {
    let value = value.trim().to_owned();
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() > 4096 || value.chars().any(char::is_whitespace) {
        return Err(ConfigError::InvalidValue(name));
    }
    Ok(Some(SecretString::from(value)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    struct CountingReader {
        remaining: usize,
        bytes_read: usize,
    }

    impl Read for CountingReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = self.remaining.min(buffer.len());
            buffer[..count].fill(b'x');
            self.remaining -= count;
            self.bytes_read += count;
            Ok(count)
        }
    }

    #[test]
    fn oversized_secret_stream_is_rejected_after_a_bounded_read() {
        let mut reader = CountingReader {
            remaining: MAX_SECRET_BYTES * 8,
            bytes_read: 0,
        };

        let result = read_secret_contents(&mut reader, "SOYUZ_WORKER_API_TOKEN_FILE");

        assert!(matches!(
            result,
            Err(ConfigError::InvalidSecretFile(
                "SOYUZ_WORKER_API_TOKEN_FILE"
            ))
        ));
        assert_eq!(reader.bytes_read, MAX_SECRET_BYTES + 1);
    }

    #[test]
    fn queue_visibility_timeout_uses_a_bounded_configurable_default() {
        let default = AppConfig::from_pairs([]).unwrap();
        assert_eq!(default.cloudflare_queue_visibility_timeout_ms, 60_000);
        assert_eq!(default.queue_intake_mode, QueueIntakeMode::Paused);
        assert!(!default.managed_fleet_enabled);
        assert_eq!(
            default.managed_fleet_heartbeat_interval,
            Duration::from_secs(60)
        );
        assert!(!default.testacoda_pilot_enabled);
        assert!(!default.managed_fleet_synthetic_fixture_enabled);
        assert!(default.managed_fleet_fixture_ca_file.is_none());

        let configured = AppConfig::from_pairs([(
            "CLOUDFLARE_QUEUE_VISIBILITY_TIMEOUT_MS".to_owned(),
            "90000".to_owned(),
        )])
        .unwrap();
        assert_eq!(configured.cloudflare_queue_visibility_timeout_ms, 90_000);
        assert!(matches!(
            AppConfig::from_pairs([(
                "CLOUDFLARE_QUEUE_VISIBILITY_TIMEOUT_MS".to_owned(),
                "999".to_owned(),
            )]),
            Err(ConfigError::InvalidValue(
                "CLOUDFLARE_QUEUE_VISIBILITY_TIMEOUT_MS"
            ))
        ));
    }

    #[test]
    fn managed_fleet_is_explicit_default_off_and_ignores_legacy_transport_secrets() {
        let incomplete = AppConfig::from_pairs([(
            "RUSTY_FOSSIL_MANAGED_FLEET_ENABLED".to_owned(),
            "true".to_owned(),
        )]);
        assert!(matches!(
            incomplete,
            Err(ConfigError::MissingRequiredConfiguration(_))
        ));

        let managed = AppConfig::from_pairs([
            (
                "RUSTY_FOSSIL_MANAGED_FLEET_ENABLED".to_owned(),
                "true".to_owned(),
            ),
            (
                "SOYUZ_API_ORIGIN".to_owned(),
                "https://soyuz.example".to_owned(),
            ),
            ("SOYUZ_WORKER_ID".to_owned(), "node_lab_1".to_owned()),
            (
                "SOYUZ_FLEET_IDENTITY_FILE".to_owned(),
                "/var/lib/rusty-fossil/fleet/node_lab_1-1.pk8".to_owned(),
            ),
            ("SOYUZ_FLEET_GENERATION".to_owned(), "1".to_owned()),
            (
                "RUSTY_FOSSIL_SUPERVISOR_SOCKET".to_owned(),
                "/run/rusty-fossil/supervisor.sock".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE".to_owned(),
                "/run/secrets/fossil_supervisor_ipc_token".to_owned(),
            ),
            (
                "SOYUZ_WORKER_API_TOKEN".to_owned(),
                "legacy-token-must-not-be-read-or-used".to_owned(),
            ),
            (
                "CLOUDFLARE_QUEUE_TOKEN_FILE".to_owned(),
                "/does/not/exist".to_owned(),
            ),
        ])
        .unwrap();
        assert!(managed.managed_fleet_enabled);
        assert!(managed.worker_api_token.is_none());
        assert!(managed.cloudflare_queue_token.is_none());
        assert!(managed.soyuz_client().unwrap().is_none());
        assert!(managed.cloudflare_queue_config().unwrap().is_none());
        assert_eq!(managed.fleet_generation, Some(1));
        assert_eq!(
            managed.managed_fleet_heartbeat_interval,
            Duration::from_secs(60)
        );
    }

    #[test]
    fn managed_fleet_rejects_http_and_conflicting_queue_intake() {
        let base = [
            (
                "RUSTY_FOSSIL_MANAGED_FLEET_ENABLED".to_owned(),
                "true".to_owned(),
            ),
            ("SOYUZ_WORKER_ID".to_owned(), "node_lab_1".to_owned()),
            (
                "SOYUZ_FLEET_IDENTITY_FILE".to_owned(),
                "/var/lib/rusty-fossil/fleet/node_lab_1-1.pk8".to_owned(),
            ),
            ("SOYUZ_FLEET_GENERATION".to_owned(), "1".to_owned()),
            (
                "RUSTY_FOSSIL_SUPERVISOR_SOCKET".to_owned(),
                "/run/rusty-fossil/supervisor.sock".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE".to_owned(),
                "/run/secrets/fossil_supervisor_ipc_token".to_owned(),
            ),
        ];
        let mut http = base.to_vec();
        http.push((
            "SOYUZ_API_ORIGIN".to_owned(),
            "http://127.0.0.1:8787".to_owned(),
        ));
        assert!(matches!(
            AppConfig::from_pairs(http),
            Err(ConfigError::InvalidValue("SOYUZ_API_ORIGIN"))
        ));

        let mut queue = base.to_vec();
        queue.extend([
            (
                "SOYUZ_API_ORIGIN".to_owned(),
                "https://soyuz.example".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_QUEUE_INTAKE".to_owned(),
                "controlled".to_owned(),
            ),
        ]);
        assert!(AppConfig::from_pairs(queue).is_err());
    }

    #[cfg(not(feature = "managed-fleet-qualification"))]
    #[test]
    fn managed_fleet_fixture_switch_is_rejected_by_normal_builds() {
        assert!(matches!(
            AppConfig::from_pairs([(
                "RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE".to_owned(),
                "true".to_owned(),
            )]),
            Err(ConfigError::InvalidValue(
                "RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE"
            ))
        ));
    }

    #[cfg(feature = "managed-fleet-qualification")]
    #[test]
    fn managed_fleet_fixture_is_explicit_and_requires_managed_identity_and_scoped_ca() {
        let base = [
            (
                "RUSTY_FOSSIL_MANAGED_FLEET_ENABLED".to_owned(),
                "true".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE".to_owned(),
                "true".to_owned(),
            ),
            (
                "SOYUZ_API_ORIGIN".to_owned(),
                "https://soyuz-fixture.example.test".to_owned(),
            ),
            ("SOYUZ_WORKER_ID".to_owned(), "node_lab_1".to_owned()),
            (
                "SOYUZ_FLEET_IDENTITY_FILE".to_owned(),
                "/var/lib/rusty-fossil/fleet/node_lab_1-1.pk8".to_owned(),
            ),
            ("SOYUZ_FLEET_GENERATION".to_owned(), "1".to_owned()),
            (
                "SOYUZ_FLEET_FIXTURE_CA_FILE".to_owned(),
                "/run/rusty-fossil-fixture/ca.pem".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_SUPERVISOR_SOCKET".to_owned(),
                "/run/rusty-fossil/supervisor.sock".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE".to_owned(),
                "/run/secrets/fossil_supervisor_ipc_token".to_owned(),
            ),
        ];
        let configured = AppConfig::from_pairs(base.clone()).unwrap();
        assert!(configured.managed_fleet_enabled);
        assert!(configured.managed_fleet_synthetic_fixture_enabled);
        assert_eq!(
            configured.managed_fleet_fixture_ca_file.as_deref(),
            Some(std::path::Path::new("/run/rusty-fossil-fixture/ca.pem"))
        );
        assert!(configured.cloudflare_queue_config().unwrap().is_none());

        let without_managed_identity = AppConfig::from_pairs([(
            "RUSTY_FOSSIL_MANAGED_FLEET_SYNTHETIC_FIXTURE".to_owned(),
            "true".to_owned(),
        )]);
        assert!(without_managed_identity.is_err());

        let without_ca = base
            .iter()
            .filter(|(key, _)| key != "SOYUZ_FLEET_FIXTURE_CA_FILE")
            .cloned()
            .collect::<Vec<_>>();
        assert!(matches!(
            AppConfig::from_pairs(without_ca),
            Err(ConfigError::MissingRequiredConfiguration(_))
        ));
    }

    #[test]
    fn testacoda_pilot_is_default_off_and_requires_authorized_runtime_inputs() {
        assert!(matches!(
            AppConfig::from_pairs([("RUSTY_FOSSIL_TESTACODA_PILOT".to_owned(), "true".to_owned())]),
            Err(ConfigError::MissingRequiredConfiguration(_))
        ));
        assert!(matches!(
            AppConfig::from_pairs([("RUSTY_FOSSIL_TESTACODA_PILOT".to_owned(), "yes".to_owned())]),
            Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PILOT"))
        ));

        let configured = AppConfig::from_pairs([
            ("RUSTY_FOSSIL_TESTACODA_PILOT".to_owned(), "true".to_owned()),
            (
                "SOYUZ_API_ORIGIN".to_owned(),
                "https://soyuz.example".to_owned(),
            ),
            (
                "SOYUZ_WORKER_API_TOKEN".to_owned(),
                "test-worker-token".to_owned(),
            ),
            (
                "SOYUZ_WORKER_ID".to_owned(),
                "testacoda-pilot-worker".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_SUPERVISOR_SOCKET".to_owned(),
                "/tmp/supervisor.sock".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE".to_owned(),
                "/tmp/supervisor-token".to_owned(),
            ),
        ])
        .unwrap();
        assert!(configured.testacoda_pilot_enabled);
        assert_eq!(configured.queue_intake_mode, QueueIntakeMode::Paused);
    }

    #[test]
    fn testacoda_pr_v3_requires_its_own_opt_in_and_runtime() {
        let key = "RUSTY_FOSSIL_TESTACODA_PR_V3";
        assert!(matches!(
            AppConfig::from_pairs([(key.to_owned(), "yes".to_owned())]),
            Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V3"))
        ));
        assert!(matches!(
            AppConfig::from_pairs([(key.to_owned(), "true".to_owned())]),
            Err(ConfigError::MissingRequiredConfiguration(_))
        ));
        for other in [
            "RUSTY_FOSSIL_TESTACODA_PILOT",
            "RUSTY_FOSSIL_TESTACODA_PR",
            "RUSTY_FOSSIL_TESTACODA_PR_V2",
        ] {
            assert!(matches!(
                AppConfig::from_pairs([
                    (key.to_owned(), "true".to_owned()),
                    (other.to_owned(), "true".to_owned())
                ]),
                Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V3"))
            ));
        }
    }

    #[test]
    fn testacoda_pr_v4_requires_exclusive_opt_in_and_its_own_approval() {
        use std::os::unix::fs::PermissionsExt;

        let key = "RUSTY_FOSSIL_TESTACODA_PR_V4";
        assert!(matches!(
            AppConfig::from_pairs([(key.to_owned(), "yes".to_owned())]),
            Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V4"))
        ));
        for other in [
            "RUSTY_FOSSIL_TESTACODA_PILOT",
            "RUSTY_FOSSIL_TESTACODA_PR",
            "RUSTY_FOSSIL_TESTACODA_PR_V2",
            "RUSTY_FOSSIL_TESTACODA_PR_V3",
        ] {
            assert!(matches!(
                AppConfig::from_pairs([
                    (key.to_owned(), "true".to_owned()),
                    (other.to_owned(), "true".to_owned())
                ]),
                Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V4"))
            ));
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approval.json");
        let mut approval = serde_json::json!({
            "schemaVersion": 1, "runId": uuid::Uuid::now_v7().to_string(),
            "commit": "a".repeat(40), "readmeBlob": "b".repeat(40)
        });
        std::fs::write(&path, serde_json::to_vec(&approval).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let configured = || {
            AppConfig::from_pairs([
                (key.to_owned(), "true".to_owned()),
                (
                    "SOYUZ_API_ORIGIN".to_owned(),
                    "https://soyuz.example".to_owned(),
                ),
                (
                    "SOYUZ_WORKER_API_TOKEN".to_owned(),
                    "test-worker-token".to_owned(),
                ),
                (
                    "SOYUZ_WORKER_ID".to_owned(),
                    "testacoda-pilot-worker".to_owned(),
                ),
                (
                    "RUSTY_FOSSIL_SUPERVISOR_SOCKET".to_owned(),
                    "/tmp/supervisor.sock".to_owned(),
                ),
                (
                    "RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE".to_owned(),
                    "/tmp/supervisor-token".to_owned(),
                ),
                (
                    "RUSTY_FOSSIL_TESTACODA_APPROVAL_FILE".to_owned(),
                    path.to_str().unwrap().to_owned(),
                ),
            ])
        };
        assert!(matches!(
            configured(),
            Err(ConfigError::InvalidValue(
                "RUSTY_FOSSIL_TESTACODA_APPROVAL_FILE"
            ))
        ));
        approval["schemaVersion"] = serde_json::json!(2);
        std::fs::write(&path, serde_json::to_vec(&approval).unwrap()).unwrap();
        let config = configured().unwrap();
        assert!(config.testacoda_pr_v4_enabled);
        assert_eq!(config.queue_intake_mode, QueueIntakeMode::Paused);
    }

    #[test]
    fn testacoda_pr_v3_requires_a_private_approval_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approval.json");
        let pairs = || {
            vec![
                ("RUSTY_FOSSIL_TESTACODA_PR_V3".to_owned(), "true".to_owned()),
                (
                    "SOYUZ_API_ORIGIN".to_owned(),
                    "https://soyuz.example".to_owned(),
                ),
                (
                    "SOYUZ_WORKER_API_TOKEN".to_owned(),
                    "test-worker-token".to_owned(),
                ),
                (
                    "SOYUZ_WORKER_ID".to_owned(),
                    "testacoda-pilot-worker".to_owned(),
                ),
                (
                    "RUSTY_FOSSIL_SUPERVISOR_SOCKET".to_owned(),
                    "/tmp/supervisor.sock".to_owned(),
                ),
                (
                    "RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE".to_owned(),
                    "/tmp/supervisor-token".to_owned(),
                ),
            ]
        };
        let key = "RUSTY_FOSSIL_TESTACODA_APPROVAL_FILE";
        assert!(
            matches!(AppConfig::from_pairs(pairs()), Err(ConfigError::InvalidValue(k)) if k == key)
        );
        let configured = || {
            let mut values = pairs();
            values.push((key.to_owned(), path.to_str().unwrap().to_owned()));
            AppConfig::from_pairs(values)
        };
        assert!(matches!(configured(), Err(ConfigError::InvalidValue(k)) if k == key));
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "schemaVersion": 1, "runId": uuid::Uuid::now_v7().to_string(),
                "commit": "a".repeat(40), "readmeBlob": "b".repeat(40)
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(configured(), Err(ConfigError::InvalidValue(k)) if k == key));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(configured().unwrap().testacoda_pr_v3_enabled);
    }

    #[test]
    fn testacoda_pr_v2_requires_its_own_opt_in_and_runtime() {
        let key = "RUSTY_FOSSIL_TESTACODA_PR_V2";
        assert!(matches!(
            AppConfig::from_pairs([(key.to_owned(), "yes".to_owned())]),
            Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V2"))
        ));
        assert!(matches!(
            AppConfig::from_pairs([(key.to_owned(), "true".to_owned())]),
            Err(ConfigError::MissingRequiredConfiguration(_))
        ));
        assert!(matches!(
            AppConfig::from_pairs([
                (key.to_owned(), "true".to_owned()),
                ("RUSTY_FOSSIL_TESTACODA_PR".to_owned(), "true".to_owned()),
            ]),
            Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR_V2"))
        ));
    }

    #[test]
    fn testacoda_pr_requires_explicit_separate_opt_in() {
        assert!(matches!(
            AppConfig::from_pairs([("RUSTY_FOSSIL_TESTACODA_PR".to_owned(), "true".to_owned())]),
            Err(ConfigError::MissingRequiredConfiguration(_))
        ));
        assert!(matches!(
            AppConfig::from_pairs([("RUSTY_FOSSIL_TESTACODA_PR".to_owned(), "yes".to_owned())]),
            Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR"))
        ));
        assert!(matches!(
            AppConfig::from_pairs([
                ("RUSTY_FOSSIL_TESTACODA_PR".to_owned(), "true".to_owned()),
                ("RUSTY_FOSSIL_TESTACODA_PILOT".to_owned(), "true".to_owned()),
            ]),
            Err(ConfigError::InvalidValue("RUSTY_FOSSIL_TESTACODA_PR"))
        ));
        let configured = AppConfig::from_pairs([
            ("RUSTY_FOSSIL_TESTACODA_PR".to_owned(), "true".to_owned()),
            (
                "SOYUZ_API_ORIGIN".to_owned(),
                "https://soyuz.example".to_owned(),
            ),
            (
                "SOYUZ_WORKER_API_TOKEN".to_owned(),
                "test-worker-token".to_owned(),
            ),
            (
                "SOYUZ_WORKER_ID".to_owned(),
                "testacoda-pr-worker".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_SUPERVISOR_SOCKET".to_owned(),
                "/tmp/supervisor.sock".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE".to_owned(),
                "/tmp/supervisor-token".to_owned(),
            ),
        ])
        .unwrap();
        assert!(configured.testacoda_pr_enabled);
        assert!(!configured.testacoda_pilot_enabled);
        assert_eq!(configured.queue_intake_mode, QueueIntakeMode::Paused);
    }

    #[test]
    fn controlled_queue_intake_requires_the_full_authorized_runtime() {
        assert!(matches!(
            AppConfig::from_pairs([(
                "RUSTY_FOSSIL_QUEUE_INTAKE".to_owned(),
                "controlled".to_owned(),
            )]),
            Err(ConfigError::MissingRequiredConfiguration(_))
        ));
        assert!(matches!(
            AppConfig::from_pairs([(
                "RUSTY_FOSSIL_QUEUE_INTAKE".to_owned(),
                "production".to_owned(),
            )]),
            Err(ConfigError::InvalidValue("RUSTY_FOSSIL_QUEUE_INTAKE"))
        ));

        let controlled = AppConfig::from_pairs([
            (
                "RUSTY_FOSSIL_QUEUE_INTAKE".to_owned(),
                "controlled".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_CONTROLLED_QUEUE_ID".to_owned(),
                "isolated-queue".to_owned(),
            ),
            (
                "CLOUDFLARE_QUEUE_ID".to_owned(),
                "production-queue".to_owned(),
            ),
            ("CLOUDFLARE_ACCOUNT_ID".to_owned(), "account-123".to_owned()),
            (
                "CLOUDFLARE_QUEUE_TOKEN".to_owned(),
                "separate-queue-token".to_owned(),
            ),
            (
                "SOYUZ_API_ORIGIN".to_owned(),
                "https://soyuz.example.test".to_owned(),
            ),
            (
                "SOYUZ_WORKER_ID".to_owned(),
                "rusty-fossil-agentlab".to_owned(),
            ),
            (
                "SOYUZ_WORKER_API_TOKEN".to_owned(),
                "soyuz-worker-token-with-more-than-32-chars".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_SUPERVISOR_SOCKET".to_owned(),
                "/run/rusty-fossil/supervisor.sock".to_owned(),
            ),
            (
                "RUSTY_FOSSIL_SUPERVISOR_IPC_TOKEN_FILE".to_owned(),
                "/run/secrets/ipc-token".to_owned(),
            ),
        ])
        .unwrap();
        let queue_debug = format!(
            "{:?}",
            controlled.cloudflare_queue_config().unwrap().unwrap()
        );
        assert!(queue_debug.contains("isolated-queue"));
        assert!(!queue_debug.contains("production-queue"));
    }

    #[test]
    fn supervisor_ipc_configuration_must_be_a_pair() {
        assert!(matches!(
            AppConfig::from_pairs([(
                "RUSTY_FOSSIL_SUPERVISOR_SOCKET".to_owned(),
                "/run/rusty-fossil/supervisor.sock".to_owned(),
            )]),
            Err(ConfigError::InvalidValue("RUSTY_FOSSIL_SUPERVISOR_IPC"))
        ));
    }

    #[test]
    fn queue_transport_configuration_uses_the_dedicated_token_and_timeout() {
        let config = AppConfig::from_pairs([
            ("CLOUDFLARE_ACCOUNT_ID".to_owned(), "account-123".to_owned()),
            ("CLOUDFLARE_QUEUE_ID".to_owned(), "queue-123".to_owned()),
            (
                "CLOUDFLARE_QUEUE_TOKEN".to_owned(),
                "separate-queue-token".to_owned(),
            ),
            (
                "CLOUDFLARE_QUEUE_VISIBILITY_TIMEOUT_MS".to_owned(),
                "90000".to_owned(),
            ),
        ])
        .unwrap();
        let queue_config = config.cloudflare_queue_config().unwrap().unwrap();
        let debug = format!("{queue_config:?}");
        assert!(debug.contains("visibility_timeout_ms: 90000"));
        assert!(!debug.contains("separate-queue-token"));
        assert!(
            AppConfig::from_pairs([])
                .unwrap()
                .cloudflare_queue_config()
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn senku_configuration_is_optional_separate_and_redacted() {
        let absent = AppConfig::from_pairs([]).unwrap();
        assert!(!absent.readiness_report(true).senku_configured);
        assert!(absent.senku_client().unwrap().is_none());

        let configured = AppConfig::from_pairs([
            (
                "SENKU_API_ORIGIN".to_owned(),
                "https://senku.example.test".to_owned(),
            ),
            (
                "SENKU_CLIENT_TOKEN".to_owned(),
                "synthetic-senku-token-000000000000".to_owned(),
            ),
        ])
        .unwrap();
        assert!(configured.readiness_report(true).senku_configured);
        assert!(configured.senku_client().unwrap().is_some());
        assert!(!format!("{configured:?}").contains("synthetic-senku-token"));
        assert!(
            !configured
                .readiness_report(true)
                .missing_dependencies
                .contains(&"senku".to_owned())
        );
    }

    #[test]
    fn senku_rejects_remote_loopback_http_and_malformed_credentials() {
        assert!(matches!(
            AppConfig::from_pairs([(
                "SENKU_API_ORIGIN".to_owned(),
                "http://senku.example.test".to_owned(),
            )]),
            Err(ConfigError::InvalidValue("SENKU_API_ORIGIN"))
        ));
        assert!(matches!(
            AppConfig::from_pairs([("SENKU_CLIENT_TOKEN".to_owned(), "too-short".to_owned(),)]),
            Err(ConfigError::InvalidValue("SENKU_CLIENT_TOKEN"))
        ));
        assert!(
            AppConfig::from_pairs([
                ("RUSTY_FOSSIL_ENV".to_owned(), "development".to_owned()),
                (
                    "SENKU_API_ORIGIN".to_owned(),
                    "http://127.0.0.1:8787".to_owned()
                ),
            ])
            .is_ok()
        );
    }
}
