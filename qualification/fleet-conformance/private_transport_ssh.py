#!/usr/bin/env python3
"""Foreground, bounded SSH client for one private fixture transport window."""
import argparse
import os
from pathlib import Path
import re
import subprocess
import sys

SSH_WINDOW_SECONDS = 900


def operator_password_ssh_options():
    """Return interactive password-only options without accepting a password value."""
    return (
        "-oBatchMode=no",
        "-oPubkeyAuthentication=no",
        "-oPreferredAuthentications=password,keyboard-interactive",
        "-oNumberOfPasswordPrompts=1",
    )


def _port(value, label):
    if type(value) is not int or not 1 <= value <= 65535:
        raise ValueError(label + " must be a valid TCP port")
    return value


def build_ssh_command(auth, host, account, known_hosts, *, identity=None, ssh_port=22,
                      remote_forward_port=18444, local_target_port=18443):
    """Build a fixed-scope SSH command. Passwords are deliberately not an input."""
    if auth not in ("key", "password"):
        raise ValueError("authentication mode must be key or password")
    if not isinstance(host, str) or not re.fullmatch(r"[A-Za-z0-9.-]+", host):
        raise ValueError("SSH host must be a DNS name or IPv4 literal")
    if not isinstance(account, str) or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_-]{0,31}", account):
        raise ValueError("SSH account name is invalid")
    ssh_port = _port(ssh_port, "SSH port")
    remote_forward_port = _port(remote_forward_port, "reverse-forward port")
    local_target_port = _port(local_target_port, "sidecar port")
    known_hosts = Path(known_hosts)
    if known_hosts.is_symlink() or not known_hosts.is_file():
        raise ValueError("verified known-hosts file must be a regular non-symlink file")
    if "\n" in str(known_hosts) or "\r" in str(known_hosts):
        raise ValueError("known-hosts file path is invalid")

    args = [
        "ssh", "-F", "/dev/null", "-N", "-T", "-p", str(ssh_port),
        "-oStrictHostKeyChecking=yes",
        "-oGlobalKnownHostsFile=/dev/null",
        "-oUserKnownHostsFile=" + str(known_hosts),
        "-oExitOnForwardFailure=yes",
        "-oServerAliveInterval=10",
        "-oServerAliveCountMax=2",
        "-oConnectTimeout=5",
    ]
    if auth == "password":
        if identity is not None:
            raise ValueError("password authentication does not accept an identity file")
        args.extend(operator_password_ssh_options())
    else:
        if identity is None:
            raise ValueError("key authentication requires an explicit approved identity")
        key_path = Path(identity)
        if key_path.is_symlink() or not key_path.is_file():
            raise ValueError("approved identity must be a regular non-symlink file")
        args.extend(("-oBatchMode=yes", "-oIdentitiesOnly=yes", "-oIdentityAgent=none",
                     "-i", str(key_path)))
    args.extend(("-R", f"127.0.0.1:{remote_forward_port}:127.0.0.1:{local_target_port}",
                 f"{account}@{host}"))
    return args


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("auth", choices=("key", "password"))
    parser.add_argument("--host", required=True)
    parser.add_argument("--account", required=True)
    parser.add_argument("--known-hosts", type=Path, required=True,
                        help="independently verified host key file")
    parser.add_argument("--identity", type=Path,
                        help="approved private identity; required for key auth only")
    parser.add_argument("--ssh-port", type=int, default=22)
    args = parser.parse_args()
    if args.auth == "password" and not all(stream.isatty()
                                            for stream in (sys.stdin, sys.stdout, sys.stderr)):
        print("operator_authentication_needed: password authentication requires an interactive local terminal",
              file=sys.stderr)
        return 78
    try:
        command = build_ssh_command(
            args.auth, args.host, args.account, args.known_hosts,
            identity=args.identity, ssh_port=args.ssh_port)
    except ValueError as error:
        parser.error(str(error))
    try:
        result = subprocess.run(command, timeout=SSH_WINDOW_SECONDS, check=False)
    except subprocess.TimeoutExpired:
        print("private fixture SSH window reached its 900-second limit", file=sys.stderr)
        return 124
    except OSError:
        print("OpenSSH client could not be started", file=sys.stderr)
        return 127
    return result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
