use independent_validation_prototype::{
    compare, parse_result, Classification, ComparisonReport, ValidationResult,
};
use std::path::PathBuf;
use std::process::{Command, Output};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join(name)
}

fn run(snapshot: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_validator"))
        .args([
            "run",
            "--snapshot",
            fixture(snapshot).to_str().unwrap(),
            "--repository",
            "fixture/demo",
        ])
        .output()
        .unwrap()
}

fn parsed(output: &Output) -> ValidationResult {
    parse_result(&output.stdout).unwrap()
}

#[test]
fn runner_executes_real_synthetic_checks_and_reports_timeout_without_false_green() {
    let baseline = run("baseline");
    let post = run("post-change");
    assert_eq!(baseline.status.code(), Some(2));
    assert_eq!(post.status.code(), Some(2));
    let baseline_result = parsed(&baseline);
    let post_result = parsed(&post);
    let comparison = compare(&baseline_result, &post_result).unwrap();
    assert!(!comparison.summary.required_gate_clear);
    assert_eq!(
        classification(&comparison, "fixture.unchanged-pass"),
        Classification::UnchangedPass
    );
    assert_eq!(
        classification(&comparison, "fixture.pre-existing-failure"),
        Classification::PreExistingFailure
    );
    assert_eq!(
        classification(&comparison, "fixture.new-regression"),
        Classification::NewlyIntroducedRegression
    );
    assert_eq!(
        classification(&comparison, "fixture.fixed-failure"),
        Classification::FixedFailure
    );
    assert_eq!(
        classification(&comparison, "fixture.not-applicable"),
        Classification::NotApplicable
    );
    assert_eq!(
        classification(&comparison, "fixture.unavailable"),
        Classification::UnavailableEvidence
    );
    assert_eq!(
        classification(&comparison, "fixture.timeout-probe"),
        Classification::PreExistingFailure
    );
    assert_eq!(status(&post_result, "fixture.timeout-probe"), "timed_out");
    assert_eq!(status(&post_result, "fixture.new-regression"), "failed");
    assert_eq!(status(&post_result, "fixture.fixed-failure"), "passed");
}

#[test]
fn repeated_comparison_is_byte_for_byte_stable() {
    let baseline = parsed(&run("baseline"));
    let post = parsed(&run("post-change"));
    let one = serde_json::to_vec(&compare(&baseline, &post).unwrap()).unwrap();
    let two = serde_json::to_vec(&compare(&baseline, &post).unwrap()).unwrap();
    assert_eq!(one, two);
}

fn classification(report: &ComparisonReport, id: &str) -> Classification {
    report
        .items
        .iter()
        .find(|item| item.check_id == id)
        .unwrap()
        .classification
}

fn status(result: &ValidationResult, id: &str) -> &'static str {
    match result
        .checks
        .iter()
        .find(|check| check.check_id == id)
        .unwrap()
        .outcome
        .status
    {
        independent_validation_prototype::CheckStatus::Passed => "passed",
        independent_validation_prototype::CheckStatus::Failed => "failed",
        independent_validation_prototype::CheckStatus::TimedOut => "timed_out",
        independent_validation_prototype::CheckStatus::Skipped => "skipped",
        independent_validation_prototype::CheckStatus::NotApplicable => "not_applicable",
        independent_validation_prototype::CheckStatus::Unavailable => "unavailable",
    }
}
