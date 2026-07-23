-- Per-root safety state: a root is "suspended" when its local folder vanished
-- (missing/empty while the DB still tracks content), to prevent propagating a
-- catastrophic mass-delete to Box.
CREATE TABLE IF NOT EXISTS sync_root_state (
    sync_root_index INTEGER PRIMARY KEY,
    suspended       INTEGER NOT NULL DEFAULT 0,
    reason          TEXT,
    suspended_at    TEXT,
    alert_written   INTEGER NOT NULL DEFAULT 0
);
