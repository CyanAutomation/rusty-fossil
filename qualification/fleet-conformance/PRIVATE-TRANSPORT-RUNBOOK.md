# Private fixture transport runbook

This runbook is for **one separately approved, transport-only Agentlab window**. It does not authorize worker activation, enrollment, inference, Queue use, image publishing, release changes, or a lifecycle run. The hosted qualification exercises the transport with a disposable fixture; it does not prove the physical Agentlab route.

## Preconditions

- Review the exact branch and hosted native ARM64 evidence first. The baseline lifecycle is run `53171204816`; the frozen v1.0.14 runtime and worker image pins remain unchanged.
- In the approved window, confirm the Mac sidecar is already healthy on `127.0.0.1:18443`, with the expected `soyuz-fixture.test` certificate and scoped CA. Confirm the existing fixture and all six retained volumes before touching transport processes.
- Confirm the original `8443` fixture is still healthy and its registry remains `pending_expired`, capacity `0`, and remote assignments `0`. This transport check must not change those values.
- Recheck the Agentlab sshd effective policy. It must still report `GatewayPorts no`, `AllowTcpForwarding yes`, `DisableForwarding no`, and a `PermitListen` policy that permits the chosen exact loopback port. Do not edit sshd configuration, firewall rules, routes, bridge settings, or services.
- Obtain the internal controller bridge gateway and identify its isolated controller network from the approved fixture. Confirm the worker network remains internal and isolated. Stop if the bridge gateway, network identity, or source-network comparator cannot be established.
- Choose an unused Agentlab loopback port, for example `18444`. Confirm no listener exists there. Use the already approved SSH account, identity file, and verified known-host entry; do not copy key material into logs or evidence.

## Start and verify

1. From the Mac, start one foreground reverse forward to Agentlab. Replace the placeholders with the approved host, account, key, known-host file, and unused port:

   ```sh
   ssh -F /dev/null -n -N -T \
     -oBatchMode=yes -oStrictHostKeyChecking=yes \
     -oGlobalKnownHostsFile=/dev/null -oUserKnownHostsFile=<verified-known-hosts> \
     -oIdentitiesOnly=yes -oIdentityAgent=none -i <approved-identity> \
     -oExitOnForwardFailure=yes -oServerAliveInterval=10 -oServerAliveCountMax=2 \
     -R 127.0.0.1:18444:127.0.0.1:18443 <approved-account>@<agentlab-host>
   ```

   The SSH client runs on the Mac, so the forwarding destination `127.0.0.1:18443` is the Mac sidecar. `GatewayPorts no` keeps the Agentlab reverse listener on Agentlab loopback.

2. On Agentlab, confirm `ss -ltn` shows the reverse listener only at `127.0.0.1:18444`. Stop if it is wildcard-bound or has a different address.

3. Create a disposable TLS probe on the controller network using an already present, approved, digest-pinned image that has `sh`, `sleep`, and `curl`. The probe is not a worker, has no host port, has one network, runs nonroot with all capabilities dropped, and has no Docker socket:

   ```sh
   docker run --detach --name "$probe_name" \
     --label io.rusty-fossil.transport-window=<unique-window-id> \
     --network "$controller_network" --read-only --cap-drop ALL \
     --security-opt no-new-privileges --user 65532:65532 \
     --mount type=bind,src=<scoped-fixture-ca>,dst=/run-fixture-ca.pem,readonly \
     --entrypoint sh <approved-curl-image@sha256:digest> -c 'sleep 900'
   ```

   Inspect the container and record its exact IPv4 address. Verify it is attached only to the controller network and has no published ports, privileged mode, added capabilities, or socket mounts. Use that address as the relay's one `/32` peer for this transport-only window. If a preapproved local TLS probe image is not already available, stop and prepare that dependency for separate review instead of pulling an unpinned image during the window.

4. Start the bounded relay in a foreground shell on Agentlab, substituting the exact controller bridge gateway and disposable probe IP:

   ```sh
   python3 qualification/fleet-conformance/private_reverse_transport.py \
     --bind-address <controller-bridge-gateway> --bind-port 18443 \
     --target-port 18444 --allow-peer <probe-container-ip>/32 \
     --max-seconds 900 --max-connections 4096 --max-active 16 --idle-seconds 30
   ```

   Confirm the listener is exactly `<controller-bridge-gateway>:18443`. The relay only connects to `127.0.0.1:18444`, permits only the disposable probe `/32`, and stops admitting traffic after its time, connection, active-stream, idle, or per-stream byte bounds. This tests one exact source identity without enrolling or starting a controller or worker. Do not broaden the peer rule to make a failed check pass.

5. Run the credential-free positive and negative checks from the probe container, so the source address is the exact `/32` allowed above. Do not curl from the Agentlab host:

   ```sh
   docker exec "$probe_name" curl --noproxy '*' \
     --resolve soyuz-fixture.test:18443:<controller-bridge-gateway> \
     --cacert /run-fixture-ca.pem https://soyuz-fixture.test:18443/health
   ```

   The response must identify the private combined fixture. From that same probe, check wrong-CA and wrong-hostname verification failures and use only intentionally wrong or unsigned credentials for handler denials. Keep any valid control token out of the container, command history, and output.

6. The hosted proof includes separate same-bridge sibling, worker, other-bridge, and **synthetic LAN-equivalent** comparators. It reports ACL rejection only after the source reaches the relay; it reports route isolation separately after that source's own positive control passes. The synthetic LAN-equivalent bridge does not prove the physical LAN path. Do not claim physical LAN exclusion without a separately approved physical source test and its own positive control. Confirm no wildcard or published listeners. Stop if any source path is ambiguous.

The transport window ends after these transport checks. Do not enroll or start a worker as part of this runbook.

## Roll back and confirm cleanup

- Stop and remove the disposable probe first, then interrupt the foreground Mac SSH client and relay. The relay's 900-second deadline is a hard stop, not a renewal interval.
- Confirm the Agentlab `127.0.0.1:18444` reverse listener and `<controller-bridge-gateway>:18443` relay listener are gone. Confirm the Mac sidecar remains on its original loopback listener and the worker network settings did not change.
- Remove only files and comparator networks created for this approved window. Leave the six retained volumes and the original fixture state alone. Do not schedule an automatic renewal or repeat run.

If any check fails or cleanup cannot be verified, stop and preserve the redacted counts and listener/network state for review. Do not change host policy to work around the result.
