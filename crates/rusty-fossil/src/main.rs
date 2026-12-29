use axum::serve;
use clap::Parser;
use fossil_queue::CloudflareQueueClient;
use fossil_soyuz::ManagedFleetAssignmentApi;
use fossil_storage::{SqliteStore, WorkloadKind};
use rusty_fossil::api::{ApiState, router};
use rusty_fossil::config::{AppConfig, QueueIntakeMode, RuntimeStatus};
use rusty_fossil::coordinator::AuthorizationCoordinator;
use rusty_fossil::managed_fleet::ManagedFleetRuntime;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "rusty-fossil",
    about = "Soyuz-authorized repository worker controller"
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// Override the diagnostics bind address. Defaults to loopback.
    #[arg(long)]
    bind: Option<SocketAddr>,
    /// Override the durable local state directory.
    #[arg(long)]
    state_dir: Option<PathBuf>,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    /// Request paused enrollment without starting a controller or worker.
    Enroll {
        #[arg(long)]
        origin: url::Url,
        #[arg(long)]
        worker_id: String,
        /// Existing private directory (0700), outside all disposable worker mounts.
        #[arg(long)]
        directory: PathBuf,
        #[arg(long, default_value_t = 1)]
        generation: u32,
        #[cfg(feature = "managed-fleet-qualification")]
        #[arg(long)]
        fixture_ca_file: Option<PathBuf>,
    },
    /// Stage the next identity and request operator rotation approval without starting a worker.
    StageRotation {
        #[arg(long)]
        origin: url::Url,
        #[arg(long)]
        worker_id: String,
        /// Existing private directory containing the current identity.
        #[arg(long)]
        directory: PathBuf,
        #[arg(long)]
        current_generation: u32,
        #[cfg(feature = "managed-fleet-qualification")]
        #[arg(long)]
        fixture_ca_file: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    match args.command {
        Some(Command::Enroll {
            origin,
            worker_id,
            directory,
            generation,
            #[cfg(feature = "managed-fleet-qualification")]
            fixture_ca_file,
        }) => {
            if origin.scheme() != "https" {
                return Err("HTTPS required".into());
            }
            if fossil_soyuz::fleet::validate_origin(&origin).is_err() {
                return Err(
                "HTTPS origin must not include credentials, a non-root path, a query, or a fragment"
                    .into(),
            );
            }
            let node = fossil_core::ids::WorkerId::parse(worker_id)?;
            let path = directory.join(format!("{}-{generation}.pk8", node.as_str()));
            let identity = fossil_soyuz::fleet::Identity::open(&path, node, generation)?;
            println!(
                "Compare this public key in Soyuz Fleet before approval: {}",
                identity.public_key()
            );
            let client = signed_cli_client(
                origin,
                identity,
                #[cfg(feature = "managed-fleet-qualification")]
                fixture_ca_file,
            )?;
            println!("Enrollment state: {}", client.enroll().await?);
            return Ok(());
        }
        Some(Command::StageRotation {
            origin,
            worker_id,
            directory,
            current_generation,
            #[cfg(feature = "managed-fleet-qualification")]
            fixture_ca_file,
        }) => {
            fossil_soyuz::fleet::validate_origin(&origin)?;
            let next_generation = current_generation
                .checked_add(1)
                .filter(|value| *value <= 999_999_999)
                .ok_or("invalid next generation")?;
            let node = fossil_core::ids::WorkerId::parse(worker_id)?;
            let current_path =
                directory.join(format!("{}-{current_generation}.pk8", node.as_str()));
            let current = fossil_soyuz::fleet::Identity::open_existing(
                &current_path,
                node.clone(),
                current_generation,
            )?;
            let next_path = directory.join(format!("{}-{next_generation}.pk8", node.as_str()));
            let staged = fossil_soyuz::fleet::Identity::open(&next_path, node, next_generation)?;
            if staged.fingerprint() == current.fingerprint() {
                return Err("staged identity must differ from the current identity".into());
            }
            println!(
                "Staged generation {next_generation} fingerprint: {}",
                staged.fingerprint()
            );
            let client = signed_cli_client(
                origin,
                staged,
                #[cfg(feature = "managed-fleet-qualification")]
                fixture_ca_file,
            )?;
            let receipt = client.request_rotation().await?;
            println!(
                "Rotation proof pending operator approval until {}",
                receipt.expires_at
            );
            return Ok(());
        }
        None => {}
    }
    let mut config = AppConfig::from_env()?;
    if let Some(bind) = args.bind {
        config.bind = bind;
    }
    if let Some(state_dir) = args.state_dir {
        config.state_dir = state_dir;
    }

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new(config.log_level.as_str()))
        .with_target(false)
        .init();

    let store = SqliteStore::open(config.state_dir.join("fossil.sqlite3"))?;

    let (shutdown_sender, shutdown_receiver) = watch::channel(false);
    let mut runtime_tasks = Vec::new();
    let mut runtime_status = RuntimeStatus::default();
    let (soyuz, managed_assignment_api) = if config.managed_fleet_enabled {
        let client = config
            .managed_fleet_client()?
            .ok_or("managed fleet client configuration is incomplete")?;
        let assignment_api: Arc<dyn ManagedFleetAssignmentApi> = Arc::new(client.clone());
        (Some(client), Some(assignment_api))
    } else {
        (config.soyuz_client()?, None)
    };
    let worker_id = config.worker_id.clone();
    if let (Some(soyuz), Some(worker_id)) = (soyuz, worker_id) {
        let mut coordinator =
            AuthorizationCoordinator::new(Arc::new(soyuz), store.clone(), worker_id.clone());
        #[cfg(feature = "managed-fleet-qualification")]
        if config.managed_fleet_synthetic_fixture_enabled {
            coordinator = coordinator.with_managed_fleet_synthetic_fixture_for_test();
        }
        if config.testacoda_pr_v4_enabled {
            coordinator = coordinator.with_testacoda_pr_v4(
                config
                    .testacoda_approval_file
                    .clone()
                    .ok_or("Testacoda v4 approval file is required")?,
            );
        } else if config.testacoda_pr_v3_enabled {
            coordinator = coordinator.with_testacoda_pr_v3(
                config
                    .testacoda_approval_file
                    .clone()
                    .ok_or("Testacoda v3 approval file is required")?,
            );
        } else if config.testacoda_pr_v2_enabled {
            coordinator = coordinator.with_testacoda_pr_v2();
        } else if config.testacoda_pr_enabled {
            coordinator = coordinator.with_testacoda_pr();
        } else if config.testacoda_pilot_enabled {
            coordinator = coordinator.with_testacoda_pilot();
        }
        if let Some(supervisor) = config.supervisor_client()? {
            coordinator = coordinator.with_supervisor_client(supervisor);
        }
        if let Some(senku) = config.senku_client()? {
            coordinator = coordinator.with_decision_service(Arc::new(senku));
        }
        let coordinator = Arc::new(coordinator);
        runtime_status.coordinator_active = true;
        runtime_status.recovery_active = true;
        runtime_status.callback_replay_active = true;

        runtime_tasks.push(tokio::spawn(
            Arc::clone(&coordinator)
                .run_recovery(config.polling_interval, shutdown_receiver.clone()),
        ));
        tracing::info!(
            queue_intake = "paused",
            recovery = "active",
            callback_replay = "active",
            "authorized runtime recovery started"
        );

        if let Some(assignment_api) = managed_assignment_api {
            let runtime = ManagedFleetRuntime::new(
                worker_id.clone(),
                assignment_api,
                Arc::clone(&coordinator),
                store.clone(),
                config.managed_fleet_heartbeat_interval,
            );
            runtime_tasks.push(tokio::spawn(runtime.run(shutdown_receiver.clone())));
            tracing::warn!(
                assignment_transport = "signed_managed_fleet",
                queue_pull = "disabled",
                "managed fleet assignment runtime started; Soyuz node state still controls admission"
            );
        } else if config.queue_intake_mode == QueueIntakeMode::Controlled {
            if fossil_supervisor::supports_workload(WorkloadKind::PiCodingV1)
                || config.testacoda_pilot_enabled
                || config.testacoda_pr_enabled
                || config.testacoda_pr_v2_enabled
                || config.testacoda_pr_v3_enabled
                || config.testacoda_pr_v4_enabled
            {
                let queue_config = config
                    .cloudflare_queue_config()?
                    .expect("controlled mode validates complete Queue configuration");
                #[cfg(feature = "offline-queue-fixture")]
                let queue_config = match std::env::var("RUSTY_FOSSIL_OFFLINE_QUEUE_FIXTURE_ORIGIN")
                {
                    Ok(origin) => {
                        tracing::warn!(
                            queue_transport = "offline_fixture",
                            "offline Queue transport fixture is enabled"
                        );
                        queue_config.with_offline_fixture_origin(origin)?
                    }
                    Err(std::env::VarError::NotPresent) => queue_config,
                    Err(std::env::VarError::NotUnicode(_)) => {
                        return Err(
                            "RUSTY_FOSSIL_OFFLINE_QUEUE_FIXTURE_ORIGIN must be valid UTF-8".into(),
                        );
                    }
                };
                let queue = CloudflareQueueClient::new(queue_config)?;
                runtime_status.queue_intake_active = true;
                let queue_runtime = Arc::clone(&coordinator);
                let poll_interval = config.polling_interval;
                let queue_shutdown = shutdown_receiver.clone();
                runtime_tasks.push(tokio::spawn(async move {
                    queue_runtime
                        .run_queue(&queue, poll_interval, queue_shutdown)
                        .await;
                }));
                tracing::warn!(
                    queue_intake = "controlled",
                    "controlled Queue intake is enabled; verify this is an isolated test Queue"
                );
            } else {
                tracing::warn!(
                    queue_intake = "paused",
                    workload = "pi_coding_v1",
                    "controlled Queue intake remains paused because the Pi workload is unsupported"
                );
            }
        }
    } else {
        tracing::warn!(
            queue_intake = "paused",
            recovery = "inactive",
            callback_replay = "inactive",
            "authorized runtime is not configured; diagnostics service only"
        );
    }

    let listener = TcpListener::bind(config.bind).await?;
    tracing::info!(address = %config.bind, "diagnostic service listening");

    let signal_sender = shutdown_sender.clone();
    let server_result = serve(
        listener,
        router(ApiState::new(config, store).with_runtime_status(runtime_status)),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        let _ = signal_sender.send(true);
    })
    .await;
    let _ = shutdown_sender.send(true);
    for task in runtime_tasks {
        if let Err(error) = task.await {
            tracing::error!(error = %error, "runtime task stopped unexpectedly");
        }
    }
    server_result?;
    Ok(())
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

#[cfg(feature = "managed-fleet-qualification")]
fn signed_cli_client(
    origin: url::Url,
    identity: fossil_soyuz::fleet::Identity,
    fixture_ca_file: Option<PathBuf>,
) -> Result<fossil_soyuz::SoyuzClient, Box<dyn std::error::Error>> {
    let Some(path) = fixture_ca_file else {
        return Ok(fossil_soyuz::SoyuzClient::signed(origin, identity)?);
    };
    if !path.is_absolute() {
        return Err("--fixture-ca-file must be an absolute path".into());
    }
    let ca_pem = read_fixture_ca_file(&path)?;
    Ok(fossil_soyuz::SoyuzClient::signed_with_fixture_ca(
        origin,
        identity,
        &ca_pem,
        std::time::Duration::from_secs(15),
    )?)
}

#[cfg(not(feature = "managed-fleet-qualification"))]
fn signed_cli_client(
    origin: url::Url,
    identity: fossil_soyuz::fleet::Identity,
) -> Result<fossil_soyuz::SoyuzClient, Box<dyn std::error::Error>> {
    Ok(fossil_soyuz::SoyuzClient::signed(origin, identity)?)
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
        return Err("fixture CA must be a regular, bounded, non-writable file".into());
    }
    Ok(std::fs::read(path)?)
}
