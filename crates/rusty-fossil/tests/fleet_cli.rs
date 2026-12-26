#[test]
fn installer_enrollment_requires_https_without_starting_controller() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rusty-fossil"))
        .args([
            "enroll",
            "--origin",
            "http://localhost",
            "--worker-id",
            "fixture",
            "--directory",
            "/nonexistent",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("HTTPS required"));
}
