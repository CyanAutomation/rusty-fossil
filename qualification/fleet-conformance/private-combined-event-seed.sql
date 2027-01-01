-- CI-only synthetic replay evidence. Never apply this file to a deployed database.
INSERT INTO rf_combined_events (kind, request_id, run_id) VALUES
  ('claim', 'synthetic-claim-request', 'synthetic-claim-run'),
  ('claim', 'synthetic-claim-request', 'synthetic-claim-run'),
  ('completed', 'synthetic-completion-callback', 'synthetic-claim-run'),
  ('completed', 'synthetic-completion-callback', 'synthetic-claim-run');
