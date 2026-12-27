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

#[test]
fn invalid_https_origin_is_rejected_before_identity_creation() {
    use std::os::unix::fs::PermissionsExt;

    let directory =
        std::env::temp_dir().join(format!("rusty-fossil-fleet-cli-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let identity = directory.join("fixture-1.pk8");

    for origin in [
        "https://soyuz.example/api",
        "https://user@soyuz.example/",
        "https://soyuz.example/?mode=1",
        "https://soyuz.example/#fleet",
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_rusty-fossil"))
            .args([
                "enroll",
                "--origin",
                origin,
                "--worker-id",
                "fixture",
                "--directory",
                directory.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{origin}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(
                "HTTPS origin must not include credentials, a non-root path, a query, or a fragment"
            ),
            "{origin}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!identity.exists(), "identity was created for {origin}");
    }

    std::fs::remove_dir_all(directory).unwrap();
}
