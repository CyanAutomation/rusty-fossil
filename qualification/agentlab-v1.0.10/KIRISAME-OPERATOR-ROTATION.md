# Kirisame operator credential recovery

The approved caller-side source for `SOYUZ_OPERATOR_API_TOKEN` remains
unknown. The active Soyuz Worker lists the binding as `secret_text`, which
does not establish a recoverable source or identify its owner. The credential
inventory records an earlier observed Kaseki file as unapproved. Do not use
it or substitute a client, worker, Kaseki or Kirisame caller token.

Ask the Soyuz credential owner to check the approved secret manager and its
audit records for the operator item and authorized caller. Record only the
owner, item reference and access status. An unsuccessful search does not
prove loss. No preflight should be attempted with an unverified source.

## Conditional rotation

If the owner confirms loss, obtain separate approval for a coordinated
rotation. Inventory all operator consumers and confirm the active Soyuz
version, dispatch-off state and the approved destination for the new token.
The current Soyuz configuration exposes no operator `PREVIOUS` slot, so plan
a coordinated change with a brief operator-route outage. Keep other token
roles unchanged and do not enable dispatch.

Generate a distinct high-entropy token in the approved secret manager. Update
the Soyuz Worker binding and the authorized caller through approved secret
handling, without logging or copying values into chat, source or evidence.
Verify deployment metadata and the caller's source reference. Request
separate authorization for one read-only operator preflight. Require HTTP
200 and the exact verified Testacoda response. Stop on any other result and
investigate before retrying. Retire the old credential and record the
rotation owner, timestamps and redacted result. No rotation has been run.
