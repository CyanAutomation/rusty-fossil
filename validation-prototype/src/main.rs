use independent_validation_prototype::{
    compare, create_request, fixture_profile, parse_result, run_request, snapshot_identity,
    ComparisonReport, ValidationError, MAX_REPORT_BYTES, PROFILE_ID,
};
use std::env;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

fn main() -> ExitCode {
    match run_cli(env::args_os().skip(1).collect()) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("validator: {error}");
            ExitCode::from(64)
        }
    }
}

fn run_cli(args: Vec<std::ffi::OsString>) -> Result<u8, ValidationError> {
    if args
        .first()
        .is_some_and(|arg| arg == "__internal-delay-probe")
    {
        return internal_delay_probe(&args[1..]);
    }
    let Some(command) = args.first().and_then(|arg| arg.to_str()) else {
        return Err(ValidationError::InvalidField("command"));
    };
    match command {
        "run" => run_validation(&args[1..]),
        "compare" => compare_reports(&args[1..]),
        "help" | "--help" | "-h" => {
            println!("Usage:\n  validator run --snapshot DIR --repository OWNER/REPO [--profile {PROFILE_ID}]\n  validator compare --baseline RESULT.json --post RESULT.json");
            Ok(0)
        }
        _ => Err(ValidationError::InvalidField("command")),
    }
}

fn run_validation(args: &[std::ffi::OsString]) -> Result<u8, ValidationError> {
    let mut snapshot: Option<PathBuf> = None;
    let mut repository: Option<String> = None;
    let mut profile: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let flag = args[index]
            .to_str()
            .ok_or(ValidationError::InvalidField("argument"))?;
        let value = args
            .get(index + 1)
            .ok_or(ValidationError::InvalidField("argument value"))?;
        match flag {
            "--snapshot" if snapshot.is_none() => snapshot = Some(PathBuf::from(value)),
            "--repository" if repository.is_none() => {
                repository = Some(
                    value
                        .to_str()
                        .ok_or(ValidationError::InvalidField("repository ID"))?
                        .to_owned(),
                )
            }
            "--profile" if profile.is_none() => {
                profile = Some(
                    value
                        .to_str()
                        .ok_or(ValidationError::InvalidField("profile ID"))?
                        .to_owned(),
                )
            }
            _ => return Err(ValidationError::InvalidField("argument")),
        }
        index += 2;
    }
    if profile.as_deref().is_some_and(|given| given != PROFILE_ID) {
        return Err(ValidationError::UnknownProfile);
    }
    let snapshot = snapshot.ok_or(ValidationError::InvalidField("snapshot path"))?;
    let repository = repository.ok_or(ValidationError::InvalidField("repository ID"))?;
    let source = snapshot_identity(&repository, &snapshot)?;
    let request = create_request(source, fixture_profile())?;
    let executable = env::current_exe().map_err(|e| ValidationError::Io(e.to_string()))?;
    let result = run_request(&request, &snapshot, &executable)?;
    let json = serde_json::to_string_pretty(&result)
        .map_err(|e| ValidationError::InvalidReport(e.to_string()))?;
    println!("{json}");
    let has_required_nonpass = result.checks.iter().any(|check| {
        check.required
            && !matches!(
                check.outcome.status,
                independent_validation_prototype::CheckStatus::Passed
            )
    });
    Ok(if has_required_nonpass { 2 } else { 0 })
}

fn compare_reports(args: &[std::ffi::OsString]) -> Result<u8, ValidationError> {
    let mut baseline: Option<PathBuf> = None;
    let mut post: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        let flag = args[index]
            .to_str()
            .ok_or(ValidationError::InvalidField("argument"))?;
        let value = args
            .get(index + 1)
            .ok_or(ValidationError::InvalidField("argument value"))?;
        match flag {
            "--baseline" if baseline.is_none() => baseline = Some(PathBuf::from(value)),
            "--post" if post.is_none() => post = Some(PathBuf::from(value)),
            _ => return Err(ValidationError::InvalidField("argument")),
        }
        index += 2;
    }
    let baseline =
        read_bounded(baseline.ok_or(ValidationError::InvalidField("baseline report path"))?)?;
    let post = read_bounded(post.ok_or(ValidationError::InvalidField("post report path"))?)?;
    let baseline = parse_result(&baseline)?;
    let post = parse_result(&post)?;
    let report: ComparisonReport = compare(&baseline, &post)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&report)
            .map_err(|e| ValidationError::InvalidReport(e.to_string()))?
    );
    Ok(if report.summary.required_gate_clear {
        0
    } else {
        2
    })
}

fn read_bounded(path: PathBuf) -> Result<Vec<u8>, ValidationError> {
    let metadata = fs::symlink_metadata(&path).map_err(|e| ValidationError::Io(e.to_string()))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > MAX_REPORT_BYTES
    {
        return Err(ValidationError::InvalidReport(
            "report path must be a regular file no larger than 256 KiB".into(),
        ));
    }
    let file = fs::File::open(path).map_err(|e| ValidationError::Io(e.to_string()))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_REPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ValidationError::Io(e.to_string()))?;
    if bytes.len() as u64 > MAX_REPORT_BYTES {
        return Err(ValidationError::InvalidReport(
            "report exceeds 256 KiB".into(),
        ));
    }
    Ok(bytes)
}

fn internal_delay_probe(args: &[std::ffi::OsString]) -> Result<u8, ValidationError> {
    if args.len() != 1 {
        return Err(ValidationError::InvalidField("internal probe argument"));
    }
    let millis: u64 = args[0]
        .to_str()
        .ok_or(ValidationError::InvalidField("internal probe duration"))?
        .parse()
        .map_err(|_| ValidationError::InvalidField("internal probe duration"))?;
    if millis != 2_000 {
        return Err(ValidationError::InvalidField("internal probe duration"));
    }
    thread::sleep(Duration::from_millis(millis));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_profile_and_shell_injection_arguments_without_running_them() {
        let args = vec![
            "--snapshot".into(),
            ".".into(),
            "--repository".into(),
            "fixture/demo".into(),
            "--profile".into(),
            "fixture-validation; touch PWNED".into(),
        ];
        assert!(matches!(
            run_validation(&args),
            Err(ValidationError::UnknownProfile)
        ));
    }

    #[test]
    fn internal_probe_accepts_only_the_fixed_duration() {
        assert!(matches!(
            internal_delay_probe(&["1".into()]),
            Err(ValidationError::InvalidField(_))
        ));
    }
}
