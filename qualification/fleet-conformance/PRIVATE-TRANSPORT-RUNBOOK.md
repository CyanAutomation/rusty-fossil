# Private fixture transport runbook

This runbook describes one separately approved, **transport-only** Agentlab window. It does not authorize fixture changes, enrollment, worker activation, inference, Queue use, image publication, release changes, or a lifecycle run. Hosted synthetic evidence qualifies the disposable transport implementation; it does not prove the physical Agentlab route. No physical steps below have been run.

## Stage boundary and preflight

Keep the stages separate:

1. **Hosted synthetic qualification:** native ARM64 CI exercises the signed fixture lifecycle, exact controller and supervisor peer ACLs, credential-free TLS outcomes, synthetic same-bridge, isolated-worker, other-bridge and LAN-equivalent comparators, transport loss/recovery, and scoped cleanup.
2. **Physical transport-only window:** after separate approval, test only the already-running fixture and disposable probes. Do not start or activate the controller, supervisor, or any worker. The original `8443` fixture, six retained volumes, paused controller state, disabled supervisor state, expired enrollment, zero capacity, and zero assignments remain unchanged.
3. **Any worker or lifecycle activity:** outside this runbook and requires separate authorization.

Before the physical window:

- Confirm `127.0.0.1:18443` and `127.0.0.1:8443` are the expected fixture processes. Confirm `lab_arm_1` is still `pending_expired`, capacity is `0`, assignments are `0`, and the controller/supervisor remain in their observed nonactive state.
- Stop if the `18443` scoped CA or leaf does not match the exact identity recorded by approved read-only preflight, or if either has expired. The `18443` CA and leaf expire **2027-01-02 18:46:39 UTC**. The original `8443` leaf expires **2027-01-02 19:11:37 UTC**. Do not renew automatically.
- Verify the public leaf SHA-256 fingerprint and SPKI public key against the approved preflight evidence. Use the public leaf only; never copy a private key into a probe.
- Recheck effective sshd policy: `GatewayPorts no`, `AllowTcpForwarding yes`, `DisableForwarding no`, and `PermitListen` permits only the selected exact loopback port. Do not change sshd config, firewall, routes, bridge settings, Docker daemon settings, or services.
- Verify `18443` and `18444` are unused for these transport listeners. Identify the exact controller bridge, gateway, subnet, and the distinct reserved IPv4 addresses for the already-existing controller and supervisor. Their container network namespaces must already be available in the observed nonactive state. If either namespace is stopped or absent, stop; do not start a service to create a source.
- Independently verify the Agentlab host key and place the verified host-key line in a dedicated known-hosts file. A matching host key does not authorize a login identity. An operator password prompt is supported; never collect or pass the password through automation.
- Confirm the qualified digest-pinned probe image is already present. If it is absent, image pre-staging needs separate approval before this window. Do not pull during the test. The preflight/helper needs the already available Docker CLI and Python; comparator sentinels use the reviewed `private_transport_probe.rs` source with an existing `rustc`, or the window stops if those tools are unavailable.
- Inspect the runtime worker network read-only; record `ABSENT` when it is not present, otherwise record its exact ID/profile. The approved baseline found it absent. Absence is not a failed prerequisite and must not trigger starting any runtime service. Do not use a present runtime worker network as a comparator or attach a probe to it. The isolated worker-shaped comparator is a new, separately approved, test-owned network with an independent sentinel and the exact profile below. If that test-owned profile cannot be created and inspected without changing global settings, stop.
- A real physical LAN comparator requires a separately approved independent LAN host and an exact-address temporary positive sentinel. A hosted “synthetic LAN-equivalent” result is not a physical LAN result. If the LAN host or same-destination positive path is unavailable, classify the window as partial smoke and do not claim full physical transport qualification.

## SSH authentication paths

The client runs on the Mac and forwards Mac sidecar `127.0.0.1:18443` to Agentlab loopback `127.0.0.1:18444`. Use the repository helper from a local checkout on the Mac. The helper fixes the reverse bind, requires strict host-key verification, ignores SSH config files, exits on forward failure, and stops the client after 900 seconds.

Key authentication uses an already approved identity:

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

The password path uses `BatchMode=no`, disables public-key authentication, and has no identity-file argument. It does not use `sshpass`. Never put a password in a command, environment variable, file, log, or agent conversation. Do not weaken host-key verification or retry a rejected login with different host-key settings. If unattended automation has no approved key identity and password entry is required, the helper reports `operator_authentication_needed` with exit status `78` before starting SSH. This is an operator-authentication prerequisite, not a Rusty Fossil capability failure.

SSH is a temporary local test transport for this fixture. It is not a fleet runtime dependency.

## Digest-pinned TLS probe image

The hosted qualification uses the official [`curl/curl-container`](https://github.com/curl/curl-container) project image:

- Immutable index: `quay.io/curl/curl@sha256:7e4453d5b75226300a567e6b7b865d8c0da503d1550bbf5cd57849d69c8d9d4c`
- Linux ARM64/v8 child: `sha256:6ab52666d9ec2bf44b2606df38f6fc07004004211c1bb2fa337665ae84582564`
- Version reported by the pinned image: `8.24.0`. The code checks this exact version; curl `%{exitcode}` write-out requires curl 7.75.0 or later.
- Provenance: the curl project identifies `quay.io/curl/curl` as its official image and publishes build infrastructure in `curl/curl-container`. The workflow checks the immutable index and ARM64 child. The project’s published Cosign example is for its GHCR `master` image; no signature for this Quay digest is claimed here.

Pre-staging the image is a separate approval. Verify the exact index and ARM64 child against the project source and any available registry attestation, then pull the exact digest before the window. During the window use `--pull=never`. The probe runs as UID/GID `65532:65532`, read-only, with all capabilities dropped and `no-new-privileges`. Stop if the version, architecture, child digest, tools, or independent CA bundle differs.

The TCP-only network comparators use the existing Rusty Fossil runtime image with the reviewed probe binary mounted read-only:

- Signed runtime index: `docker.io/cyanautomation/rusty-fossil@sha256:e6d66207473a2e05b5edeb4baa23934100cbd3f7bea08551576f332b14c39929`
- Linux ARM64/v8 child: `sha256:e7d69210df2b5dd9fff76fea2c08d0fc9a526e274f5bd4864b4c033e1b0b197d`
- The workflow verifies its attestation from source commit `834e582517fdc7909e32077471791d3f6ce22dcf` and checks the child digest. If the image is not already present, image pre-staging needs separate approval. Comparator containers use `--pull=never`, UID/GID `65532:65532`, read-only filesystems, dropped capabilities, no published ports, and no Docker socket.

## Start and qualify the trusted route

1. From the Mac loopback, use the already protected local control mechanism for authenticated `/health` over the scoped CA and exact hostname. It must return the fixture identity `private-combined`:

   ```sh
   curl --noproxy '*' --resolve soyuz-fixture.test:18443:127.0.0.1 \
     --cacert <scoped-fixture-ca> --header @<protected-local-control-header> \
     https://soyuz-fixture.test:18443/health
   ```

   Keep the control file and token on the Mac. Never copy, mount, export, or pass a valid token to a probe.

2. Start the foreground SSH helper using one of the authentication paths above. On Agentlab, verify the reverse listener is exactly `127.0.0.1:18444` with `ss -ltn`; stop if it is wildcard-bound or has a different address.

3. Record the exact controller and supervisor IPv4 addresses from Docker inspect, plus their container IDs. Confirm each is reserved in IPAM, attached only to the exact internal controller bridge, and matches the approved preflight record. Do not allow the whole bridge subnet. Start the relay on the exact gateway with only those two `/32`s:

   ```sh
   python3 <window-temp>/private_reverse_transport.py \
     --bind-address <controller-bridge-gateway> --bind-port 18443 \
     --target-port 18444 \
     --allow-peer <controller-ip>/32 --allow-peer <supervisor-ip>/32 \
     --peer-role <controller-ip>=controller --peer-role <supervisor-ip>=supervisor \
     --max-seconds 900 --max-connections 4096 --max-active 16 --idle-seconds 30
   ```

   Verify the relay listener is exactly `<controller-bridge-gateway>:18443`; there is no published port. The relay forwards only to `127.0.0.1:18444`. Keep its final redacted summary for the window record; do not log peer payloads, host secrets, or tokens.

4. Run tokenless probes one at a time in the existing controller and supervisor network namespaces (`--network container:<verified-container-id>`). Each probe uses `--pull=never`, the pinned image, the scoped CA, and public leaf SPKI only. No token is in its environment, mounts, command line, output, or logs. The positive `/health` response must be HTTP 403, TLS result `0`, and the exact gateway address. The Mac authenticated health check from step 1 must still identify `private-combined`. The relay’s final summary must show positive accepted/established counts for both roles and zero upstream failures.

   The positive probe command shape (run from Agentlab using the verified controller or supervisor container ID) is:

   ```sh
   docker run --pull=never --rm --network container:<verified-container-id> \
     --read-only --cap-drop ALL --security-opt no-new-privileges --user 65532:65532 \
     --mount type=bind,src=<scoped-fixture-ca>,dst=/run/fixture-ca.pem,readonly \
     --mount type=bind,src=<public-leaf-spki-file>,dst=/run/fixture-server-pubkey.pem,readonly \
     --entrypoint /bin/sh \
     quay.io/curl/curl@sha256:7e4453d5b75226300a567e6b7b865d8c0da503d1550bbf5cd57849d69c8d9d4c \
     -c 'curl --noproxy "*" --silent --show-error --max-time 8 --output /dev/null \
       --write-out "%{http_code} %{ssl_verify_result} %{remote_ip}" \
       --resolve soyuz-fixture.test:18443:<controller-bridge-gateway> \
       --cacert /run/fixture-ca.pem --pinnedpubkey /run/fixture-server-pubkey.pem \
       https://soyuz-fixture.test:18443/health'
   ```

5. From each trusted-role probe, verify the denial controls at the intended layer. Keep the source address exact in curl’s output and fail if any expectation differs:

   - Scoped CA, correct hostname, correct public SPKI: `/health` returns `403 0 <gateway>` without a token.
   - Unrelated system CA, correct hostname: curl exit code `60` and `remote_ip=<gateway>`.
   - Scoped CA and correct SPKI, `wrong-fixture.test`: curl exit code `60` and `remote_ip=<gateway>`.
   - Scoped CA and correct hostname, unrelated public SPKI: curl exit code `90` and `remote_ip=<gateway>`.
   - Deliberately wrong all-zero token on the protected status route: `403 0 <gateway>`.
   - Unsigned heartbeat without signature headers: `401 0 <gateway>`.

   A TLS exit code is only a denial proof when the request reached the exact gateway; missing `remote_ip`, a different peer, route failure, timeout, or any other curl exit code is a failed control. Do not use `--insecure`.

## Disposable network comparators

Run every comparator as a separate test-owned, credential-free source. Give each resource a unique window label, inspect its actual network attachment and IP before testing, and remove only resources with that exact label. No comparator receives a valid token, Docker socket, host networking, published ports, or elevated privileges.

Build the existing TCP probe helper in a temporary directory from the reviewed source, without installing packages or changing system configuration:

```sh
rustc --edition=2021 --deny warnings -O \
  <reviewed-checkout>/qualification/fleet-conformance/private_transport_probe.rs \
  -o <window-temp>/private-transport-probe
chmod 0555 <window-temp>/private-transport-probe
```

Run the existing probe helper in `serve` mode on the exact controller bridge gateway at a separate, unused high port. It binds the supplied address only, returns a disposable TCP/HTTP `200` marker, and exits after 300 seconds or 128 requests. It is not the fixture’s health route or an unauthenticated sidecar endpoint. Verify the observed listener is exactly `<controller-bridge-gateway>:<sentinel-port>`:

```sh
<window-temp>/private-transport-probe <controller-bridge-gateway> <sentinel-port> serve \
  > <window-temp>/controller-sentinel.log 2>&1 &
sentinel_pid=$!
```

Wait for the exact `sentinel-ready <controller-bridge-gateway>:<sentinel-port>` line and inspect `ss -ltn`. Do not continue if the process exits or binds another address. Use a separate unique port for the other-bridge sentinel. The probe helper’s 300-second deadline bounds each sentinel even if the operator loses the terminal.

For each comparator, first prove its own network path with the helper’s `http-ok` mode. Then attempt the relay port `18443` with the helper’s `closed` mode. For a conclusive relay ACL denial, isolate that one untrusted attempt in a fresh relay instance, retain the relay’s final summary after SIGINT, and require the denied count to increase by exactly one while `active` is zero. Before each attempt, verify both trusted controller and supervisor source probes still get their expected TLS `403` and increment their own accepted/established role counts. Restart the relay with the same two `/32` allowlist and continue.

1. **Same-bridge sibling:** start one disposable probe on the existing controller bridge (not in either trusted service namespace), with the pinned runtime probe image and `--pull=never`, read-only binary mount, UID 65532, dropped capabilities, no published ports, and a unique label. Its positive `http-ok` request to the controller-gateway sentinel must pass. Its `closed` request to `<gateway>:18443` must reach the relay and be closed; the fresh relay summary must show `denied=1`. If the sentinel passes but the relay count does not increase, stop: the ACL denial was not proved.

2. **Isolated worker-shaped comparator:** inspect the existing runtime worker network read-only first. Record `ABSENT` if it is not present; do not start runtime services to create it. If present, record its `internal=true`, `EnableIPv6=false`, and both bridge gateway modes `isolated`. Do not attach a probe to or alter that network. Its absence is not a failed prerequisite for the separately approved test-owned comparator, but the comparator result does not establish actual runtime worker-network qualification. Choose an unused non-overlapping private subnet after checking host routes and all Docker network IPAM. Create a uniquely named, test-owned bridge with `internal=true`, IPv6 disabled, and these exact options:

   ```sh
   --opt com.docker.network.bridge.gateway_mode_ipv4=isolated \
   --opt com.docker.network.bridge.gateway_mode_ipv6=isolated
   ```

   ```sh
   docker network create --driver bridge --internal \
     --subnet <unused-worker-comparator-subnet> --gateway <worker-comparator-gateway> \
     --label io.rusty-fossil.transport-window=<unique-window-id> \
     --opt com.docker.network.bridge.gateway_mode_ipv4=isolated \
     --opt com.docker.network.bridge.gateway_mode_ipv6=isolated \
     <unique-worker-comparator-network>
   ```

   Inspect the newly created network and require `Driver=bridge`, `Internal=true`, `EnableIPv6=false`, the exact subnet/gateway, both isolated gateway modes, the unique label, and no unexpected attachments before starting either probe. Start the sentinel as an unprivileged, no-published-port container attached only to this network, with `--pull=never`, the pinned runtime image, a read-only binary mount, and run `<binary> <sentinel-alias> 18765 serve`; the helper exits within 300 seconds. Start a second disposable container with the same restrictions and run `<binary> <sentinel-alias> 18765 http-ok`; that positive must pass. Then run `<binary> <controller-bridge-gateway> 18443 closed`. If the relay’s denied counter increases by one, record `reachable_then_peer_acl_denied`. If it cannot reach the relay, record `cross_network_unroutable_after_worker_positive_control`; do not call that an ACL denial. Any profile mismatch, missing source positive, or unclear result stops full qualification. Remove only this labeled comparator network and its containers after the test.

3. **Other bridge:** create one temporary test-owned internal bridge on a non-overlapping subnet, IPv6 disabled, with no gateway-mode change. Inspect its label, subnet, gateway, and attachments. Bind a second host sentinel only to that bridge’s gateway at a distinct unused port. Start one unprivileged source probe attached only to this bridge and require its `http-ok` request to its own gateway sentinel to pass. Then run its `closed` request to the controller gateway relay. Require and record either `denied=1` from a reachable relay attempt or `unroutable` after the independent positive control. Do not call a silent route failure an ACL denial. Remove only this labeled network and its containers.

4. **Physical LAN:** this is not represented by the hosted synthetic LAN-equivalent test. From the separately approved independent LAN host, first call the short-lived sentinel bound specifically to the controller bridge gateway address. If that exact source cannot receive the sentinel’s `200`, stop the LAN check and mark physical transport qualification incomplete. If it can, send a credential-free TCP probe to that same gateway on relay port `18443` while one fresh relay instance is running. Require the relay to close it and its final summary to show `denied=1`; a failed connection without a denial count does not prove an ACL. Do not add routes, open firewall rules, bind the relay to a LAN address, or use another host as a substitute.

If a required test-owned comparator prerequisite is absent, retain only redacted evidence and report a partial smoke. The runtime worker network may be recorded as `ABSENT` without blocking the separate test-owned worker-shaped comparator; when absent, even a successful comparator result does not establish actual runtime worker-network qualification. Do not claim full physical qualification. The hosted synthetic LAN-equivalent evidence remains labeled synthetic.

## Tunnel and relay loss controls

Use only the existing trusted controller/supervisor namespace probes. Keep a fresh relay summary for each loss trial:

1. Prove both trusted TLS positive controls. Stop the SSH helper while leaving the relay alive. Verify Agentlab `127.0.0.1:18444` has no listener, the Mac sidecar still answers its protected local health check, and the trusted relay request fails closed with an upstream-failure count. Stop the relay normally and confirm its `active` count is zero. Reconnect once with the same strict host-key and approved authentication path; verify the listener is again exactly `127.0.0.1:18444`, restart the relay with the exact two-peer allowlist, and require both trusted TLS positives again.
2. Prove the trusted TLS controls again. Stop the relay while leaving SSH running. Verify the relay gateway listener is gone, the trusted source request fails closed, and Agentlab loopback `127.0.0.1:18444` plus Mac-local `127.0.0.1:18443` remain available. Restart the relay on the same exact gateway, port, upstream, and two `/32` peers; require both trusted TLS positives again.
3. Do not repeat either fault injection. If listener loss, positive recovery, failure classification, or zero-active-stream evidence is unclear, stop and report incomplete qualification.

## Roll back and confirm cleanup

- Stop the relay and SSH helper. The helper and relay each have a 900-second hard limit; neither renews or repeats automatically.
- Stop and remove all disposable comparator probes and sentinels. Remove each test-owned comparator network only after inspect confirms its exact unique label and no attached containers. Do not remove, attach to, or modify the existing runtime worker network.
- Verify `127.0.0.1:18444` and `<controller-bridge-gateway>:18443` have no transport listener, the relay reports `active=0`, every comparator container/network is gone, and temporary public-key/sentinel files are removed. Keep only redacted listener, outcome, and count evidence.
- Recheck that both fixture listeners, all six retained volumes, controller/supervisor nonactive state, `pending_expired`, capacity `0`, and assignments `0` are unchanged.

If any preflight, positive control, failure control, peer attribution, listener check, or cleanup check fails, stop. Do not widen the path, change host policy, or continue into enrollment or service activation to make a check pass.
