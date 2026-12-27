//! Disposable simulator for the operator-owned isolated qualification.
//! The process must stay running across controller restarts. Its audit file is
//! an observation, not a database from which the simulator can recover.

#[allow(dead_code)]
#[path = "../tests/support/soyuz_simulator.rs"]
mod soyuz_simulator;

use fossil_core::ids::RunId;
use fossil_core::queue::SoyuzRunRequest;
use fossil_workspace::{TESTACODA_PORTFOLIO_TASK_PROMPT, TESTACODA_REPOSITORY_URL};
use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::net::{TcpListener, TcpStream};

fn portfolio_request() -> Result<SoyuzRunRequest, serde_json::Error> {
    serde_json::from_value(serde_json::json!({
        "repoUrl": TESTACODA_REPOSITORY_URL, "ref": "main",
        "taskMode": "patch", "publishMode": "pr",
        "taskPrompt": TESTACODA_PORTFOLIO_TASK_PROMPT,
        "changedFilesAllowlist": ["README.md"], "maxDiffBytes": 8192,
        "timeoutSeconds": 1800
    }))
}

// The released clients accept HTTP only on loopback. Each service gets its
// own relay in its network namespace, connected to the isolated fake network.
async fn relay() -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:18088").await?;
    loop {
        let (mut downstream, _) = listener.accept().await?;
        tokio::spawn(async move {
            if let Ok(mut upstream) = TcpStream::connect("fake-soyuz:8080").await {
                let _ = tokio::io::copy_bidirectional(&mut downstream, &mut upstream).await;
            }
        });
    }
}

fn write_audit(dir: &Path, value: &serde_json::Value) -> Result<(), Box<dyn std::error::Error>> {
    let mut file = NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(dir.join("audit.json"))?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().ok_or("missing run ID")?;
    if first == "relay" {
        if args.next().is_some() {
            return Err("unexpected relay argument".into());
        }
        return relay().await;
    }
    let run_id = RunId::parse(&first.to_string_lossy())?;
    let token_file = PathBuf::from(args.next().ok_or("missing synthetic token file")?);
    let audit_dir = PathBuf::from(args.next().ok_or("missing private audit directory")?);
    if args.next().is_some() {
        return Err("unexpected argument".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let dir = fs::symlink_metadata(&audit_dir)?;
        let token_meta = fs::symlink_metadata(&token_file)?;
        if !dir.is_dir()
            || dir.mode() & 0o077 != 0
            || !token_meta.is_file()
            || token_meta.mode() & 0o077 != 0
        {
            return Err("audit directory and synthetic token file must be private".into());
        }
    }
    let token = fs::read_to_string(token_file)?;
    let token = token.trim();
    if token.len() < 32 || token.chars().any(char::is_whitespace) {
        return Err("invalid synthetic token".into());
    }
    let address: SocketAddr = std::env::var("RF_FAKE_SOYUZ_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:0".to_owned())
        .parse()?;
    let simulator = soyuz_simulator::SoyuzSimulator::start_on(token, address).await?;
    if std::env::var("RF_FAKE_PORTFOLIO_V4").as_deref() == Ok("1") {
        let base = std::env::var("RF_FAKE_BASE_SHA")?;
        if base.len() != 40
            || !base
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err("invalid fixture base SHA".into());
        }
        simulator
            .seed_queued_run_with_request(
                run_id,
                "isolated-portfolio-qualification",
                portfolio_request()?,
            )
            .await;
        simulator
            .configure_publication_policy_for_test(
                run_id,
                TESTACODA_REPOSITORY_URL,
                "main",
                base,
                &["pr"],
            )
            .await;
    } else {
        simulator
            .seed_queued_run(run_id, "isolated-controller-qualification")
            .await;
    }
    write_audit(&audit_dir, &simulator.snapshot(run_id).await?.audit_json())?;
    println!(
        "fake Soyuz listening at {} for run {}",
        simulator.uri(),
        run_id
    );
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                write_audit(&audit_dir, &simulator.snapshot(run_id).await?.audit_json())?;
                break;
            }
            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                write_audit(&audit_dir, &simulator.snapshot(run_id).await?.audit_json())?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fossil_core::queue::{PublishMode, TaskMode};
    use fossil_workspace::TestacodaPrPolicy;

    #[test]
    fn portfolio_fixture_matches_the_exact_v4_request() {
        let request = portfolio_request().unwrap();
        assert_eq!(request.task_mode, TaskMode::Patch);
        assert_eq!(request.publish_mode, PublishMode::Pr);
        assert!(TestacodaPrPolicy::PortfolioV4.matches(&request));
    }
}
