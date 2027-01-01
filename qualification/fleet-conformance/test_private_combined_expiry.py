"""Exercise the private fixture's expired CA and leaf serve guards in CI."""

import os
import pathlib
import shutil
import subprocess
import sys
import tempfile


FIXTURE_STATE_NAME = "rf-fleet-v1014-soyuz-private-combined-18443"
PAST_START = "20200101000000Z"
PAST_END = "20200102000000Z"


def run_openssl(*args: str, cwd: pathlib.Path | None = None) -> None:
    result = subprocess.run(
        ["openssl", *args], cwd=cwd, text=True, capture_output=True, check=False, timeout=30
    )
    if result.returncode != 0:
        raise RuntimeError("OpenSSL expiry fixture setup failed: " + result.stderr.strip())


def write_ca_database(directory: pathlib.Path) -> None:
    (directory / "newcerts").mkdir()
    (directory / "index.txt").write_text("")
    (directory / "serial").write_text("01\n")


def create_expired_leaf(directory: pathlib.Path, source_state: pathlib.Path) -> pathlib.Path:
    directory.mkdir(parents=True)
    write_ca_database(directory)
    shutil.copy2(source_state / "ca.pem", directory / "ca.pem")
    shutil.copy2(source_state / "ca.key", directory / "ca.key")
    shutil.copy2(source_state / "tls.key", directory / "leaf.key")
    run_openssl(
        "req", "-new", "-key", "leaf.key", "-subj", "/CN=soyuz-fixture.test",
        "-out", "leaf.csr", cwd=directory,
    )
    (directory / "leaf.cnf").write_text(
        "[ca]\ndefault_ca=CA_default\n"
        "[CA_default]\ndir=.\ndatabase=$dir/index.txt\nnew_certs_dir=$dir/newcerts\n"
        "certificate=$dir/ca.pem\nprivate_key=$dir/ca.key\nserial=$dir/serial\n"
        "default_md=sha256\npolicy=policy_any\nx509_extensions=leaf_ext\n"
        "[policy_any]\ncommonName=supplied\n"
        "[leaf_ext]\nbasicConstraints=critical,CA:FALSE\n"
        "keyUsage=critical,digitalSignature,keyEncipherment\n"
        "extendedKeyUsage=serverAuth\nsubjectAltName=DNS:soyuz-fixture.test\n"
    )
    run_openssl(
        "ca", "-config", "leaf.cnf", "-batch", "-startdate", PAST_START, "-enddate", PAST_END,
        "-in", "leaf.csr", "-out", "leaf-expired.pem", "-extensions", "leaf_ext", cwd=directory,
    )
    return directory / "leaf-expired.pem"


def create_expired_ca(directory: pathlib.Path) -> tuple[pathlib.Path, pathlib.Path]:
    directory.mkdir(parents=True)
    write_ca_database(directory)
    run_openssl(
        "req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj",
        "/CN=rusty-fossil-expired-test-ca", "-keyout", "ca-expired.key", "-out", "ca.csr",
        cwd=directory,
    )
    (directory / "ca.cnf").write_text(
        "[ca]\ndefault_ca=CA_default\n"
        "[CA_default]\ndir=.\ndatabase=$dir/index.txt\nnew_certs_dir=$dir/newcerts\n"
        "certificate=$dir/ca-expired.pem\nprivate_key=$dir/ca-expired.key\n"
        "serial=$dir/serial\ndefault_md=sha256\npolicy=policy_any\nx509_extensions=v3_ca\n"
        "[policy_any]\ncommonName=supplied\n"
        "[v3_ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n"
    )
    run_openssl(
        "ca", "-selfsign", "-config", "ca.cnf", "-batch", "-startdate", PAST_START,
        "-enddate", PAST_END, "-in", "ca.csr", "-out", "ca-expired.pem",
        "-extensions", "v3_ca", cwd=directory,
    )
    return directory / "ca-expired.pem", directory / "ca-expired.key"


def stage_case(
    case_home: pathlib.Path,
    source_state: pathlib.Path,
    ca: pathlib.Path,
    ca_key: pathlib.Path,
    leaf: pathlib.Path,
) -> pathlib.Path:
    state = case_home / ".local" / "share" / FIXTURE_STATE_NAME
    state.mkdir(parents=True)
    (state / "soyuz").symlink_to(source_state / "soyuz", target_is_directory=True)
    shutil.copy2(source_state / "READY", state / "READY")
    shutil.copy2(ca, state / "ca.pem")
    shutil.copy2(ca_key, state / "ca.key")
    shutil.copy2(leaf, state / "server.pem")
    shutil.copy2(source_state / "tls.key", state / "tls.key")
    return state


def assert_serve_rejects(
    fixture: pathlib.Path, case_home: pathlib.Path, expected: str
) -> None:
    environment = os.environ.copy()
    environment["HOME"] = str(case_home)
    try:
        result = subprocess.run(
            ["bash", str(fixture), "serve"],
            env=environment,
            text=True,
            capture_output=True,
            check=False,
            timeout=10,
        )
    except subprocess.TimeoutExpired as error:
        raise RuntimeError("serve did not reject the expired certificate before starting Wrangler") from error
    output = result.stdout + result.stderr
    if result.returncode == 0 or expected not in output:
        raise RuntimeError(
            f"serve did not fail with the expected expired-certificate diagnostic: {expected}"
        )


def main() -> None:
    if os.environ.get("CI") != "true" or len(sys.argv) != 3:
        raise SystemExit("This expiry regression requires the disposable CI fixture state.")
    fixture = pathlib.Path(sys.argv[1]).resolve()
    source_state = pathlib.Path(sys.argv[2]).resolve()
    if fixture.name != "private-combined-fixture.sh":
        raise SystemExit("Unexpected private combined fixture entry point.")
    temporary = pathlib.Path(tempfile.mkdtemp(prefix="expiry-regression-", dir=source_state))
    try:
        valid_ca_key = source_state / "ca.key"
        valid_ca = source_state / "ca.pem"
        valid_leaf = source_state / "server.pem"
        expired_leaf = create_expired_leaf(temporary / "expired-leaf", source_state)
        expired_ca, expired_ca_key = create_expired_ca(temporary / "expired-ca")
        stage_case(
            temporary / "leaf-home", source_state, valid_ca, valid_ca_key, expired_leaf
        )
        stage_case(
            temporary / "ca-home", source_state, expired_ca, expired_ca_key, valid_leaf
        )
        assert_serve_rejects(
            fixture,
            temporary / "leaf-home",
            "TLS leaf certificate has expired",
        )
        assert_serve_rejects(
            fixture,
            temporary / "ca-home",
            "TLS CA certificate has expired",
        )
    finally:
        shutil.rmtree(temporary)
    print("serve rejected an expired TLS leaf and CA before opening the listener.")


if __name__ == "__main__":
    main()
