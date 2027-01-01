-- CI-only synthetic row for the read-only private fixture registry endpoint.
-- This file is consumed only by test-private-fixture.sh in a disposable HOME.
INSERT INTO fleet_nodes (
  node_id, generation, public_key, state, capabilities, capacity,
  enrollment_expires_at, created_at, updated_at, last_heartbeat_at,
  reported_active, software_version, architecture
) VALUES (
  'rf_fixture_readback_ci', 1,
  '1111111111111111111111111111111111111111111111111111111111111111',
  'pending', '[]', 0, 2, 1, 1, NULL, 0, NULL, NULL
)
ON CONFLICT(node_id) DO UPDATE SET
  generation = excluded.generation,
  public_key = excluded.public_key,
  state = excluded.state,
  capabilities = excluded.capabilities,
  capacity = excluded.capacity,
  enrollment_expires_at = excluded.enrollment_expires_at,
  created_at = excluded.created_at,
  updated_at = excluded.updated_at,
  last_heartbeat_at = excluded.last_heartbeat_at,
  reported_active = excluded.reported_active,
  software_version = excluded.software_version,
  architecture = excluded.architecture;
