//! Disposable, loopback-only simulator for the operator-owned qualification.
//! The process must stay running across controller restarts. Its audit file is
//! an observation, not a database from which the simulator can recover.

#[allow(dead_code)]
#[path = "../tests/support/soyuz_simulator.rs"]
mod soyuz_simulator;

use fossil_core::ids::RunId;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::NamedTempFile;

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
    let run_id = RunId::parse(&args.next().ok_or("missing run ID")?.to_string_lossy())?;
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
    let simulator = soyuz_simulator::SoyuzSimulator::start(token).await?;
    simulator
        .seed_queued_run(run_id, "isolated-controller-qualification")
        .await;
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
