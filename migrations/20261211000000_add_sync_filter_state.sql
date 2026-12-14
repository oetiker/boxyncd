-- Per-root state of the sync filter file: which file is bound to the root, the
-- rules the user last confirmed, and what was last reported back to the user.
CREATE TABLE IF NOT EXISTS sync_filter_state (
    sync_root_index     INTEGER PRIMARY KEY,
    local_path          TEXT NOT NULL,
    filter_file         TEXT NOT NULL,
    confirmed_rules     TEXT,
    confirmed_key       TEXT,
    confirmed_at        TEXT,
    reported_key        TEXT,
    reported_at         TEXT,
    reported_source_cnf TEXT,
    source_sha256       TEXT
);
