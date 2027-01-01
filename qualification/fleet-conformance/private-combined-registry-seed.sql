-- CI-only synthetic registry row. Never apply this file to a physical or deployed database.
INSERT INTO fleet_nodes (
  node_id, generation, public_key, state, capabilities, capacity,
  enrollment_expires_at, created_at, updated_at, last_heartbeat_at,
  reported_active, software_version, architecture
) VALUES (
  'rf_fixture_combined_ci', 7,
  'a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4',
  'pending', '[]', 0, 2, 1, 1, NULL, 0, NULL, NULL
);
