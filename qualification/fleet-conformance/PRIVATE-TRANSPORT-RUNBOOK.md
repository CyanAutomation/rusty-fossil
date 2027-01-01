# Private fixture transport runbook

This runbook describes one separately approved, **transport-only** Agentlab window. It does not authorize fixture changes, worker network changes, enrollment, worker activation, inference, Queue use, image publication, release changes, or a lifecycle run. Hosted synthetic evidence qualifies the disposable transport implementation; it does not prove a route on the physical Agentlab host.

## Stage boundary and preflight

Keep the stages separate:

1. **Hosted synthetic qualification:** native ARM64 CI exercises the fixture, exact peer relay ACLs, credential-free TLS probe, wrong-CA/hostname/token/unsigned-heartbeat controls, tunnel and relay loss, synthetic network comparators, and cleanup.
2. **Physical transport-only window:** after separate approval, use the already-running fixture and disposable probes for one bounded transport check. The original `8443` fixture, six retained volumes, paused controller, disabled supervisor, expired enrollment state, zero capacity, and zero assignments remain unchanged.
3. **Any worker or lifecycle activity:** outside this runbook and requires separate authorization.

Before the physical window:

- Confirm the loopback sidecar on `127.0.0.1:18443` and original fixture on `127.0.0.1:8443` are the expected processes. Confirm the registry is still `pending_expired`, capacity `0`, and remote assignments `0`.
- Stop if the `18443` scoped CA or leaf does not match the exact identity recorded by the approved read-only preflight, or if either has expired. The `18443` CA and leaf expire at **2027-01-02 18:46:39 UTC**. The original `8443` leaf expires at **2027-01-02 19:11:37 UTC**. Do not renew automatically.
- Verify the public leaf fingerprint and SPKI public key against the approved preflight evidence. Use the public leaf only; never copy the private key into the probe container.
- If the public SPKI file is not already staged, derive it from the public leaf and keep it with the window’s temporary probe files:

  ```sh
  openssl x509 -in <public-leaf-certificate> -pubkey -noout > <public-leaf-spki-file>
  chmod 0444 <public-leaf-spki-file>
  ```

- Recheck effective sshd policy: `GatewayPorts no`, `AllowTcpForwarding yes`, `DisableForwarding no`, and `PermitListen` permits the exact loopback port. Do not change sshd config, firewall, routes, bridge settings, Docker daemon settings, or services.
- Confirm `18443` and `18444` are unused for the transport listeners. Identify the exact controller bridge and gateway. Do not create, attach, or alter a physical worker network. The physical worker-network path and physical LAN path remain unverified.
- Independently verify the Agentlab host key and store the verified line in a dedicated known-hosts file. A matching known host key does not authorize a login identity. An SSH identity rejection is an authentication prerequisite, not a transport capability result.

## SSH authentication paths

The client runs on the Mac and forwards the Mac sidecar’s `127.0.0.1:18443` to Agentlab loopback `127.0.0.1:18444`. Use the repository helper from a local checkout on the Mac. The helper fixes the reverse bind, requires strict host-key verification, exits on forward failure, disables SSH config files, and stops the client after 900 seconds.

Key authentication uses the already approved identity:

```sh
python3 qualification/fleet-conformance/private_transport_ssh.py key \
  --host <agentlab-host> --account <approved-account> \
  --known-hosts <independently-verified-known-hosts> \
  --identity <approved-identity-file>
```

The password-authentication path is also supported. Run it in a usable local terminal; OpenSSH displays its normal, non-echoed SSH password prompt:

```sh
python3 qualification/fleet-conformance/private_transport_ssh.py password \
  --host <agentlab-host> --account <approved-account> \
  --known-hosts <independently-verified-known-hosts>
```

The password path uses `BatchMode=no`, disables public-key authentication, and has no identity-file argument. It does not use `sshpass`. Never put a password in a command, environment variable, file, log, or agent conversation. Do not weaken known-host verification or retry a rejected login with different host-key settings. If unattended automation has no approved key identity and password entry is required, the helper reports **`operator_authentication_needed`** with exit status `78` before starting SSH; arrange an attended operator window. Do not classify this as a Rusty Fossil capability failure or collect a password.

SSH is only a temporary test transport for this fixture. It is not a fleet runtime dependency.

## Digest-pinned TLS probe image

The hosted qualification uses the official [`curl/curl-container`](https://github.com/curl/curl-container) project image. The approved immutable reference is:

- Image index: `quay.io/curl/curl@sha256:7e4453d5b75226300a567e6b7b865d8c0da503d1550bbf5cd57849d69c8d9d4c`
- Linux ARM64/v8 child: `sha256:6ab52666d9ec2bf44b2606df38f6fc07004004211c1bb2fa337665ae84582564`
- Version tag corresponding to that index: `8.24.0` (use the digest reference, never the tag, during the test)
- Provenance: the curl project identifies `quay.io/curl/curl` as an official image and publishes its build infrastructure in `curl/curl-container`. The `8.24.0` tag resolved to the listed index digest during qualification; the workflow independently checks the immutable index's ARM64 child digest. The published Cosign example is for the GHCR `master` image, so no signature for this Quay release digest is claimed here.

Image pre-staging is a separate approval before any physical window. Review the project’s source and any registry signature or attestation available for this exact digest, confirm the ARM64 child digest, and pre-pull the exact index on the Agentlab Docker host. Stop if the exact digest cannot be tied to the official source:

```sh
docker pull --platform linux/arm64 \
  quay.io/curl/curl@sha256:7e4453d5b75226300a567e6b7b865d8c0da503d1550bbf5cd57849d69c8d9d4c
```

Confirm the pulled image reports Linux ARM64 and its `/bin/sh`, `sleep`, `curl`, and unrelated system CA bundle are present. The probe runs as UID/GID `65532:65532`, read-only, with all capabilities dropped and `no-new-privileges`. During the transport window use **`--pull=never`**. If the signature, child digest, architecture, or tools do not match, stop; do not pull a mutable tag or add a new service.

## Start and verify

1. From the Mac loopback, use the fixture’s existing protected control mechanism to request authenticated `/health` over the scoped CA and exact hostname. The authorized response must identify `private-combined`:

   ```sh
   curl --noproxy '*' --resolve soyuz-fixture.test:18443:127.0.0.1 \
     --cacert <scoped-fixture-ca> --header @<protected-local-control-header> \
     https://soyuz-fixture.test:18443/health
   ```

   Keep the control file and token on the Mac only. Do not copy, mount, export, or pass a valid token to either probe.

2. Start the foreground SSH command using one of the authentication paths above. It creates only `127.0.0.1:18444` on Agentlab. Confirm with `ss -ltn` that the listener is exactly `127.0.0.1:18444`; stop if it is wildcard-bound or any other address.

3. Create two short-lived, disposable source probes on the existing controller bridge, one labeled `controller-probe` and one `supervisor-probe`. These are synthetic peers only. They do not represent, enroll, or start either service. Each probe is attached only to that controller network, runs as UID/GID `65532:65532`, has a read-only filesystem, all capabilities dropped, no published ports, no Docker socket, no valid control token, and only read-only mounts for the scoped CA and public leaf SPKI file. Use the pre-staged image digest and `--pull=never`:

   ```sh
   controller_probe_name=<unique-controller-probe-name>
   supervisor_probe_name=<unique-supervisor-probe-name>
   image=quay.io/curl/curl@sha256:7e4453d5b75226300a567e6b7b865d8c0da503d1550bbf5cd57849d69c8d9d4c
   for probe_name in "$controller_probe_name" "$supervisor_probe_name"; do
     docker run --pull=never --detach --name "$probe_name" \
       --label io.rusty-fossil.transport-window=<unique-window-id> \
       --network "$controller_network" --read-only --cap-drop ALL \
       --security-opt no-new-privileges --user 65532:65532 \
       --mount type=bind,src=<scoped-fixture-ca>,dst=/run/fixture-ca.pem,readonly \
       --mount type=bind,src=<public-leaf-spki-file>,dst=/run/fixture-server-pubkey.pem,readonly \
       --entrypoint /bin/sh "$image" -c 'sleep 900'
   done
   ```

   Inspect each container’s source address, label, network attachment, capabilities, user, mounts, and port bindings. Confirm the two IPs differ and neither probe has an environment entry or mount containing a control token. Verify the exact addresses again immediately before starting the relay.

4. Start the bounded relay in a foreground shell on the exact controller bridge gateway. Allow only the two exact probe IPv4 `/32`s and assign the redacted roles `controller-probe` and `supervisor-probe`:

   ```sh
   python3 qualification/fleet-conformance/private_reverse_transport.py \
     --bind-address <controller-bridge-gateway> --bind-port 18443 \
     --target-port 18444 \
     --allow-peer <controller-probe-ip>/32 \
     --allow-peer <supervisor-probe-ip>/32 \
     --peer-role <controller-probe-ip>=controller-probe \
     --peer-role <supervisor-probe-ip>=supervisor-probe \
     --max-seconds 900 --max-connections 4096 --max-active 16 --idle-seconds 30
   ```

   Confirm the relay listener is exactly `<controller-bridge-gateway>:18443`. It forwards only to `127.0.0.1:18444`; do not broaden the peer allowlist.

5. From each probe, call the protected health route **without any token**. TLS must verify against the scoped CA and exact leaf SPKI pin. The expected result is HTTP `403` with TLS verification result `0` and the exact gateway as the connected peer:

   ```sh
   status=$(docker exec <probe-name> curl --noproxy '*' --silent --show-error \
     --max-time 8 \
     --output /dev/null --write-out '%{http_code} %{ssl_verify_result} %{remote_ip}' \
     --resolve soyuz-fixture.test:18443:<controller-bridge-gateway> \
     --cacert /run/fixture-ca.pem \
     --pinnedpubkey /run/fixture-server-pubkey.pem \
     https://soyuz-fixture.test:18443/health)
   test "$status" = '403 0 <controller-bridge-gateway>'
   ```

   HTTP 403 here is the expected authorization response after a verified TLS connection. Correlate it with the separately authenticated Mac-loopback `/health` response and the relay’s positive per-role accepted/established counters with zero upstream failures. The probe is not expected to read the protected health body.

6. From at least one probe, verify each failure at the correct layer, with a positive route control already established:

   - Use the image’s unrelated `/etc/ssl/certs/ca-certificates.crt` bundle for the right hostname and require curl exit code `60` with `remote_ip` equal to the controller gateway. This is a TLS verification denial after routing, not an ACL denial.
   - Use the scoped CA and leaf SPKI pin with `wrong-fixture.test`, resolved to the same gateway; require the same TLS verification failure and peer address.
   - Send an intentionally wrong all-zero token to the protected combined status route and require HTTP `403` with TLS verification result `0`.
   - Send an unsigned heartbeat with no signature headers and require HTTP `401` with TLS verification result `0`.
   - Keep the valid control token out of probe arguments, environment, mounts, output, and logs. Never print the control file.

   The hosted proof separately uses same-bridge sibling, isolated worker, other-bridge, and **synthetic LAN-equivalent** comparators. It records an ACL denial only when the source reached the relay and the denied count increased. It records route isolation only after that source network’s own positive sentinel passed. The worker comparator uses a disposable test-owned network with the approved isolated profile. It is not the physical Agentlab worker network. The physical worker-network and LAN controls remain unverified; do not claim they passed.

## Roll back and confirm cleanup

- Stop and remove both disposable probes. Stop the relay and the foreground SSH helper; the SSH helper also exits at 900 seconds and the relay has its own hard 900-second limit. Do not renew or repeat automatically.
- Confirm `127.0.0.1:18444` and `<controller-bridge-gateway>:18443` have no listeners and the relay has zero active streams. Confirm no probe container or temporary file remains.
- Recheck that both fixture listeners, all six retained volumes, paused/disabled controller state, `pending_expired`, capacity `0`, and assignments `0` are unchanged. No worker network or service was created or changed.
- Remove only probe containers and files created for this window. Do not remove or rewrite fixture state or retained volumes.

If any preflight, positive control, failure control, peer attribution, or cleanup check fails, stop and retain only redacted listener/network/count evidence for review. Do not widen the path or change host policy to make a check pass.
