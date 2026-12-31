-- Local fixture state only, never apply to a deployed database.
CREATE TABLE rf_combined_control (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  hold_claim INTEGER NOT NULL CHECK (hold_claim IN (0, 1)),
  completion_lost INTEGER NOT NULL CHECK (completion_lost IN (0, 1))
);
INSERT INTO rf_combined_control VALUES (1, 1, 0);
CREATE TABLE rf_combined_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  kind TEXT NOT NULL CHECK (kind IN ('claim', 'completed')),
  request_id TEXT NOT NULL,
  run_id TEXT NOT NULL
);
