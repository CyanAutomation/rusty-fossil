#!/usr/bin/env python3
"""Exercise attended password SSH against disposable local OpenSSH on hosted ARM64."""
import fcntl
import os
from pathlib import Path
import pty
import re
import secrets
import select
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import termios
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from private_transport_ssh import build_ssh_command


def safe_run(args, *, data=None, timeout=10):
    result = subprocess.run(args, input=data, text=True, stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL, timeout=timeout, check=False)
    if result.returncode:
        raise RuntimeError("disposable password SSH fixture setup failed")
    return result


def reserve_port(excluded=()):
    excluded = set(excluded)
    for _ in range(32):
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
        if port not in excluded:
            return sock, port
        sock.close()
    raise RuntimeError("could not reserve a unique loopback SSH port")


def bound_target(excluded):
    for _ in range(32):
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
        if port not in excluded:
            sock.listen(1)
            sock.settimeout(10)
            return sock, port
        sock.close()
    raise RuntimeError("could not reserve a unique synthetic SSH target port")


def listener_addresses(port):
    result = subprocess.run(["ss", "-ltnH"], text=True, stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, timeout=5, check=False)
    if result.returncode:
        raise RuntimeError("listener inspection failed")
    suffix = ":" + str(port)
    return [line.split()[3] for line in result.stdout.splitlines()
            if len(line.split()) >= 4 and line.split()[3].endswith(suffix)]


def wait_for_password_prompt(master, process, password, timeout=10):
    deadline = time.monotonic() + timeout
    output = bytearray()
    sent = False
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError("disposable password SSH client exited before forwarding")
        ready, _, _ = select.select([master], [], [], 0.2)
        if ready:
            try:
                output.extend(os.read(master, 4096))
            except OSError:
                break
            if len(output) > 16384:
                del output[:-1024]
            if not sent and re.search(rb"password:\s*$", output, re.IGNORECASE):
                if termios.tcgetattr(master)[3] & termios.ECHO:
                    raise RuntimeError("OpenSSH password prompt unexpectedly echoed terminal input")
                os.write(master, password.encode("ascii") + b"\n")
                sent = True
        if sent:
            return
    raise RuntimeError("disposable SSH password prompt was not observed")


def stop_process(process):
    if process is None or process.poll() is not None:
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        process.wait(timeout=5)


def run():
    if (os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or os.environ.get("RUNNER_ARCH") != "ARM64"
            or os.uname().machine != "aarch64"):
        raise RuntimeError("password SSH qualification requires the hosted native ARM64 runner")
    sshd_binary = shutil.which("sshd")
    if (shutil.which("sudo") is None or sshd_binary is None
            or shutil.which("ss") is None):
        raise RuntimeError("password SSH qualification prerequisites are unavailable")
    if os.geteuid() == 0:
        raise RuntimeError("password SSH qualification must run as the hosted runner user")
    safe_run(["sudo", "-n", "true"])

    state = Path(tempfile.mkdtemp(prefix="rf-password-ssh-",
                                  dir=os.environ.get("RUNNER_TEMP"))).resolve()
    state.chmod(0o700)
    user = "rfpw" + secrets.token_hex(5)
    sshd = None
    target = None
    target_thread = None
    user_created = False
    privsep_created = False
    clients = []
    pty_descriptors = []
    ports = set()
    reservations = []
    try:
        privsep_dir = Path("/run/sshd")
        if not privsep_dir.exists():
            result = subprocess.run(["sudo", "-n", "/usr/bin/mkdir", "-m", "0755",
                                     "--", str(privsep_dir)], stdout=subprocess.DEVNULL,
                                    stderr=subprocess.DEVNULL, timeout=5, check=False)
            privsep_created = result.returncode == 0
            if not privsep_created and not privsep_dir.is_dir():
                raise RuntimeError("temporary OpenSSH privilege-separation directory is unavailable")
        if privsep_dir.is_symlink() or not privsep_dir.is_dir():
            raise RuntimeError("OpenSSH privilege-separation path is not a real directory")

        ssh_reservation, ssh_port = reserve_port()
        reverse_reservation, reverse_port = reserve_port({ssh_port})
        reservations.extend((ssh_reservation, reverse_reservation))
        ports.update((ssh_port, reverse_port))
        target, target_port = bound_target({ssh_port, reverse_port})
        ports.add(target_port)

        def serve_target():
            try:
                connection, _ = target.accept()
                with connection:
                    connection.sendall(b"password-forward-ok")
            except OSError:
                return

        target_thread = threading.Thread(target=serve_target, daemon=True)
        target_thread.start()

        safe_run(["sudo", "-n", "/usr/sbin/useradd", "--system", "--no-create-home",
                  "--shell", "/usr/sbin/nologin", "--user-group", user])
        user_created = True
        password = secrets.token_urlsafe(32)
        safe_run(["sudo", "-n", "/usr/sbin/chpasswd"], data=f"{user}:{password}\n")

        host_key = state / "host_key"
        known_hosts = state / "known_hosts"
        config = state / "sshd_config"
        safe_run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(host_key)])
        safe_run(["sudo", "-n", "/usr/bin/chown", "root:root", str(host_key)])
        safe_run(["sudo", "-n", "/usr/bin/chmod", "0600", str(host_key)])
        host_fields = Path(str(host_key) + ".pub").read_text().split()
        if len(host_fields) < 2 or host_fields[0] != "ssh-ed25519":
            raise RuntimeError("disposable SSH host key format differs")
        known_hosts.write_text(f"[127.0.0.1]:{ssh_port} {host_fields[0]} {host_fields[1]}\n")
        known_hosts.chmod(0o600)

        config.write_text("\n".join((
            f"Port {ssh_port}", "ListenAddress 127.0.0.1", f"HostKey {host_key}",
            f"PidFile {state / 'sshd.pid'}", f"AllowUsers {user}",
            "PasswordAuthentication yes", "KbdInteractiveAuthentication no",
            "PubkeyAuthentication no", "AuthenticationMethods password",
            "PermitRootLogin no", "AllowTcpForwarding remote", "GatewayPorts no",
            f"PermitListen 127.0.0.1:{reverse_port}", "AllowAgentForwarding no",
            "X11Forwarding no", "PermitTTY no", "MaxSessions 0", "UsePAM no",
            "StrictModes yes", "LogLevel ERROR", "",
        )))
        config.chmod(0o600)
        safe_run(["sudo", "-n", sshd_binary, "-t", "-f", str(config)])
        ssh_reservation.close()
        reservations.remove(ssh_reservation)
        sshd = subprocess.Popen(["sudo", "-n", sshd_binary, "-D", "-e", "-f", str(config)],
                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                stderr=subprocess.DEVNULL, start_new_session=True)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if sshd.poll() is not None:
                raise RuntimeError("disposable OpenSSH server exited")
            try:
                with socket.create_connection(("127.0.0.1", ssh_port), timeout=0.2):
                    break
            except OSError:
                time.sleep(0.05)
        else:
            raise RuntimeError("disposable password SSH server did not start")

        wrong_host_key = state / "wrong_host_key"
        wrong_known_hosts = state / "wrong_known_hosts"
        safe_run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(wrong_host_key)])
        wrong_fields = Path(str(wrong_host_key) + ".pub").read_text().split()
        if len(wrong_fields) < 2 or wrong_fields[0] != "ssh-ed25519":
            raise RuntimeError("synthetic wrong host key format differs")
        wrong_known_hosts.write_text(
            f"[127.0.0.1]:{ssh_port} {wrong_fields[0]} {wrong_fields[1]}\n")
        wrong_known_hosts.chmod(0o600)
        reverse_reservation.close()
        reservations.remove(reverse_reservation)
        rejected_host = subprocess.run(
            build_ssh_command("password", "127.0.0.1", user, wrong_known_hosts,
                              ssh_port=ssh_port, remote_forward_port=reverse_port,
                              local_target_port=target_port),
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            timeout=5, check=False,
            env={"PATH": os.environ["PATH"], "HOME": str(state), "TERM": "xterm"})
        host_output = rejected_host.stdout + rejected_host.stderr
        if rejected_host.returncode == 0 or b"Host key verification failed" not in host_output:
            raise RuntimeError("strict SSH host-key rejection control failed")
        if listener_addresses(reverse_port):
            raise RuntimeError("wrong host key created a reverse listener")

        args = build_ssh_command("password", "127.0.0.1", user, known_hosts,
                                 ssh_port=ssh_port, remote_forward_port=reverse_port,
                                 local_target_port=target_port)
        master, slave = pty.openpty()
        pty_descriptors.extend((master, slave))
        client = subprocess.Popen(args, stdin=slave, stdout=slave, stderr=slave,
                                  start_new_session=True,
                                  preexec_fn=lambda: fcntl.ioctl(slave, termios.TIOCSCTTY, 0),
                                  env={"PATH": os.environ["PATH"], "HOME": str(state),
                                       "TERM": "xterm"})
        clients.append(client)
        os.close(slave)
        wait_for_password_prompt(master, client, password)

        deadline = time.monotonic() + 10
        payload = None
        while time.monotonic() < deadline:
            if client.poll() is not None:
                raise RuntimeError("disposable password SSH client exited before forwarding")
            if listener_addresses(reverse_port) == [f"127.0.0.1:{reverse_port}"]:
                try:
                    with socket.create_connection(("127.0.0.1", reverse_port), timeout=0.5) as sock:
                        sock.settimeout(2)
                        payload = sock.recv(64)
                    break
                except OSError:
                    time.sleep(0.05)
            time.sleep(0.05)
        if payload != b"password-forward-ok":
            raise RuntimeError("password SSH reverse-forward positive control failed")
        if listener_addresses(reverse_port) != [f"127.0.0.1:{reverse_port}"]:
            raise RuntimeError("password SSH reverse listener was not loopback-only")

        denied_reservation, denied_port = reserve_port(ports)
        reservations.append(denied_reservation)
        ports.add(denied_port)
        denied_args = build_ssh_command(
            "password", "127.0.0.1", user, known_hosts, ssh_port=ssh_port,
            remote_forward_port=denied_port, local_target_port=target_port)
        denied_master, denied_slave = pty.openpty()
        pty_descriptors.extend((denied_master, denied_slave))
        denied_reservation.close()
        reservations.remove(denied_reservation)
        denied_client = subprocess.Popen(
            denied_args, stdin=denied_slave, stdout=denied_slave, stderr=denied_slave,
            start_new_session=True,
            preexec_fn=lambda: fcntl.ioctl(denied_slave, termios.TIOCSCTTY, 0),
            env={"PATH": os.environ["PATH"], "HOME": str(state), "TERM": "xterm"})
        clients.append(denied_client)
        os.close(denied_slave)
        wait_for_password_prompt(denied_master, denied_client, password)
        try:
            denied_client.wait(timeout=5)
        except subprocess.TimeoutExpired as error:
            raise RuntimeError("ExitOnForwardFailure did not stop a disallowed reverse bind") from error
        if denied_client.returncode == 0 or listener_addresses(denied_port):
            raise RuntimeError("PermitListen did not reject the nonqualified reverse port")

        del password
        print("synthetic_password_ssh_authenticated=1")
        print("synthetic_password_ssh_loopback_forward=1")
        print("synthetic_password_ssh_wrong_host_key_denied=1")
        print("synthetic_password_ssh_exact_permit_listen=1")
    finally:
        for reservation in reservations:
            reservation.close()
        for client in clients:
            stop_process(client)
        for descriptor in pty_descriptors:
            try:
                os.close(descriptor)
            except OSError:
                pass
        if sshd is not None:
            stop_process(sshd)
        if target is not None:
            try:
                target.close()
            except OSError:
                pass
        cleanup_error = None
        if target_thread is not None:
            target_thread.join(timeout=12)
            if target_thread.is_alive():
                cleanup_error = RuntimeError("synthetic target listener thread did not stop")
        try:
            if user_created:
                safe_run(["sudo", "-n", "/usr/sbin/userdel", "--remove", user])
                group_exists = subprocess.run(["/usr/bin/getent", "group", user],
                                              stdout=subprocess.DEVNULL,
                                              stderr=subprocess.DEVNULL,
                                              check=False).returncode == 0
                if group_exists:
                    safe_run(["sudo", "-n", "/usr/sbin/groupdel", user])
                exists = subprocess.run(["/usr/bin/getent", "passwd", user],
                                        stdout=subprocess.DEVNULL,
                                        stderr=subprocess.DEVNULL, check=False).returncode == 0
                group_exists = subprocess.run(["/usr/bin/getent", "group", user],
                                              stdout=subprocess.DEVNULL,
                                              stderr=subprocess.DEVNULL,
                                              check=False).returncode == 0
                if exists or group_exists:
                    raise RuntimeError("temporary password SSH account cleanup failed")
        except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
            if cleanup_error is None:
                cleanup_error = error
        finally:
            if privsep_created:
                try:
                    safe_run(["sudo", "-n", "/usr/bin/rmdir", "/run/sshd"])
                except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
                    if cleanup_error is None:
                        cleanup_error = error
            try:
                shutil.rmtree(state)
            except OSError as error:
                if cleanup_error is None:
                    cleanup_error = error
        if cleanup_error is not None:
            raise RuntimeError("temporary password SSH fixture cleanup failed") from cleanup_error

    if state.exists():
        raise RuntimeError("temporary password SSH files remained after cleanup")
    if any(listener_addresses(port) for port in ports):
        raise RuntimeError("password SSH test left a temporary listener")
    print("synthetic_password_ssh_cleanup=1")


if __name__ == "__main__":
    try:
        run()
    except (OSError, RuntimeError, subprocess.TimeoutExpired, ValueError) as error:
        print(str(error) or type(error).__name__, file=sys.stderr)
        raise SystemExit(1)
