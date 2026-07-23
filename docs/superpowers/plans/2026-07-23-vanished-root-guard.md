# Vanished-Root Safety Guard Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Stop boxyncd from wiping a Box folder when the local sync root vanishes (deleted/moved/unmounted), make the situation visible on the filesystem and in Box, and provide two Box-safe recovery commands.

**Architecture:** A pure `evaluate_root_guard` decision function plus a cheap `has_content` probe gate both delete paths (`sync_root` full sync and `sync_local_change` targeted sync). A tripped root is persisted as suspended in a new `sync_root_state` table, an `00-BOXYNCD-ALERT.txt` breadcrumb is dropped locally and on Box, and operators recover via `boxyncd resume` (local restored) or `boxyncd resume --from-box` (re-pull from Box via baseline reset).

**Tech Stack:** Rust 2024, tokio, sqlx (SQLite), reqwest, clap, anyhow, tracing, tempfile (dev).

## Global Constraints

- Rust edition 2024, `rust-version = "1.94"`.
- Run `cargo clippy -- -D warnings` and `cargo test` before every commit; zero-warnings policy.
- Limit compiler/test parallelism to 4 cores: use `cargo build -j4` / `cargo test -j4`.
- English for all code, comments, identifiers.
- Alert filename is exactly `00-BOXYNCD-ALERT.txt` (constant `ALERT_FILENAME`).
- Neither recovery mode may ever delete content on Box (structural, not conditional).
- Trip condition: `was_synced && !has_content`. No deletion-count/percentage threshold (explicit non-goal).
- Update `CHANGES.md` under `## Unreleased` for user-visible changes.
- Roots are identified by `sync_root_index` = index into `config.sync`.

---

### Task 1: `sync_root_state` table + suspension state helpers

**Files:**
- Create: `migrations/20260723000000_add_sync_root_state.sql`
- Modify: `src/sync/state.rs` (append helpers + tests)

**Interfaces:**
- Consumes: `sqlx::SqlitePool`.
- Produces:
  - `state::is_suspended(pool, root_index: i64) -> Result<bool>`
  - `state::suspend(pool, root_index: i64, reason: &str) -> Result<()>`
  - `state::mark_alert_written(pool, root_index: i64) -> Result<()>`
  - `state::alert_written(pool, root_index: i64) -> Result<bool>`
  - `state::clear_suspension(pool, root_index: i64) -> Result<()>`
  - `state::list_suspended(pool) -> Result<Vec<SuspendedRoot>>` where
    `pub struct SuspendedRoot { pub sync_root_index: i64, pub reason: Option<String>, pub suspended_at: Option<String> }`

- [ ] **Step 1: Write the migration**

Create `migrations/20260723000000_add_sync_root_state.sql`:

```sql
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
```

- [ ] **Step 2: Write failing tests**

Append to `src/sync/state.rs` inside a `#[cfg(test)] mod tests` block (create the block if absent). These tests need an in-memory DB with migrations applied:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn suspend_and_query() {
        let pool = test_pool().await;
        assert!(!is_suspended(&pool, 0).await.unwrap());
        suspend(&pool, 0, "root vanished").await.unwrap();
        assert!(is_suspended(&pool, 0).await.unwrap());

        let list = list_suspended(&pool).await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].sync_root_index, 0);
        assert_eq!(list[0].reason.as_deref(), Some("root vanished"));
        assert!(list[0].suspended_at.is_some());
    }

    #[tokio::test]
    async fn alert_written_flag() {
        let pool = test_pool().await;
        suspend(&pool, 1, "x").await.unwrap();
        assert!(!alert_written(&pool, 1).await.unwrap());
        mark_alert_written(&pool, 1).await.unwrap();
        assert!(alert_written(&pool, 1).await.unwrap());
    }

    #[tokio::test]
    async fn clear_suspension_removes_state() {
        let pool = test_pool().await;
        suspend(&pool, 2, "x").await.unwrap();
        clear_suspension(&pool, 2).await.unwrap();
        assert!(!is_suspended(&pool, 2).await.unwrap());
        assert!(list_suspended(&pool).await.unwrap().is_empty());
    }
}
```

- [ ] **Step 3: Run tests to verify they fail**

Run: `cargo test -j4 -p boxyncd state::tests 2>&1 | tail -20`
Expected: FAIL — `is_suspended`, `suspend`, etc. not found.

- [ ] **Step 4: Implement the helpers**

Append to `src/sync/state.rs` (before the test module):

```rust
/// A suspended sync root (its local folder vanished).
#[derive(Debug, Clone)]
pub struct SuspendedRoot {
    pub sync_root_index: i64,
    pub reason: Option<String>,
    pub suspended_at: Option<String>,
}

/// Whether a root is currently suspended.
pub async fn is_suspended(pool: &SqlitePool, root_index: i64) -> Result<bool> {
    let row: Option<(i64,)> = sqlx::query_as(
        "SELECT suspended FROM sync_root_state WHERE sync_root_index = ?",
    )
    .bind(root_index)
    .fetch_optional(pool)
    .await
    .context("Failed to query suspension state")?;
    Ok(matches!(row, Some((1,))))
}

/// Mark a root suspended with a human-readable reason.
pub async fn suspend(pool: &SqlitePool, root_index: i64, reason: &str) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        r#"INSERT INTO sync_root_state (sync_root_index, suspended, reason, suspended_at, alert_written)
           VALUES (?, 1, ?, ?, 0)
           ON CONFLICT(sync_root_index) DO UPDATE SET
               suspended = 1,
               reason = excluded.reason,
               suspended_at = excluded.suspended_at"#,
    )
    .bind(root_index)
    .bind(reason)
    .bind(&now)
    .execute(pool)
    .await
    .context("Failed to suspend root")?;
    Ok(())
}

/// Record that the alert breadcrumb files have been written for a root.
pub async fn mark_alert_written(pool: &SqlitePool, root_index: i64) -> Result<()> {
    sqlx::query("UPDATE sync_root_state SET alert_written = 1 WHERE sync_root_index = ?")
        .bind(root_index)
        .execute(pool)
        .await
        .context("Failed to set alert_written")?;
    Ok(())
}

/// Whether the alert breadcrumb has already been written for a root.
pub async fn alert_written(pool: &SqlitePool, root_index: i64) -> Result<bool> {
    let row: Option<(i64,)> = sqlx::query_as(
        "SELECT alert_written FROM sync_root_state WHERE sync_root_index = ?",
    )
    .bind(root_index)
    .fetch_optional(pool)
    .await
    .context("Failed to query alert_written")?;
    Ok(matches!(row, Some((1,))))
}

/// Clear a root's suspension state entirely.
pub async fn clear_suspension(pool: &SqlitePool, root_index: i64) -> Result<()> {
    sqlx::query("DELETE FROM sync_root_state WHERE sync_root_index = ?")
        .bind(root_index)
        .execute(pool)
        .await
        .context("Failed to clear suspension")?;
    Ok(())
}

/// List all currently-suspended roots.
pub async fn list_suspended(pool: &SqlitePool) -> Result<Vec<SuspendedRoot>> {
    let rows = sqlx::query(
        "SELECT sync_root_index, reason, suspended_at FROM sync_root_state WHERE suspended = 1",
    )
    .fetch_all(pool)
    .await
    .context("Failed to list suspended roots")?;
    Ok(rows
        .iter()
        .map(|r| SuspendedRoot {
            sync_root_index: r.get("sync_root_index"),
            reason: r.get("reason"),
            suspended_at: r.get("suspended_at"),
        })
        .collect())
}
```

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test -j4 -p boxyncd state::tests 2>&1 | tail -20`
Expected: PASS (3 tests).

- [ ] **Step 6: Clippy + commit**

```bash
cargo clippy -j4 -- -D warnings
git add migrations/20260723000000_add_sync_root_state.sql src/sync/state.rs
git commit -m "feat(sync): add sync_root_state table and suspension helpers"
```

---

### Task 2: Alert-file constant, `evaluate_root_guard`, reconciler exclusion

**Files:**
- Modify: `src/sync/reconciler.rs` (add constant, pure guard fn, exclusion + tests)

**Interfaces:**
- Consumes: nothing external.
- Produces:
  - `pub const ALERT_FILENAME: &str = "00-BOXYNCD-ALERT.txt";`
  - `pub enum RootGuard { Ok, Suspend(String) }`
  - `pub fn evaluate_root_guard(db_count: u64, already_suspended: bool, has_content: bool) -> RootGuard`
  - `reconcile()` skips any path whose final component is `ALERT_FILENAME`.

- [ ] **Step 1: Write failing tests**

Add to the existing `#[cfg(test)] mod tests` in `src/sync/reconciler.rs`:

```rust
    #[test]
    fn guard_never_synced_is_ok() {
        assert!(matches!(evaluate_root_guard(0, false, false), RootGuard::Ok));
        assert!(matches!(evaluate_root_guard(0, false, true), RootGuard::Ok));
    }

    #[test]
    fn guard_synced_with_content_is_ok() {
        assert!(matches!(evaluate_root_guard(10, false, true), RootGuard::Ok));
    }

    #[test]
    fn guard_synced_without_content_suspends() {
        assert!(matches!(
            evaluate_root_guard(10, false, false),
            RootGuard::Suspend(_)
        ));
    }

    #[test]
    fn guard_already_suspended_stays_suspended() {
        // Even with content present, an already-suspended root does not self-heal.
        assert!(matches!(
            evaluate_root_guard(10, true, true),
            RootGuard::Suspend(_)
        ));
    }

    #[test]
    fn reconcile_ignores_alert_file() {
        // Local has only the alert file; DB/remote empty. No action for it.
        let local = vec![local_file(ALERT_FILENAME, "zzz")];
        let actions = reconcile(&local, &[], &[]);
        assert!(actions.is_empty(), "alert file must be ignored, got: {actions:?}");
    }
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -j4 -p boxyncd reconciler 2>&1 | tail -20`
Expected: FAIL — `evaluate_root_guard`, `RootGuard`, `ALERT_FILENAME` not found.

- [ ] **Step 3: Implement constant, guard, and exclusion**

At the top of `src/sync/reconciler.rs` (after the `use` lines):

```rust
/// Name of the breadcrumb file boxyncd writes when a root is suspended.
/// Treated as an implicit exclude so it never syncs and never counts as content.
pub const ALERT_FILENAME: &str = "00-BOXYNCD-ALERT.txt";

/// Outcome of the vanished-root health check for a single root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootGuard {
    /// Safe to sync this root.
    Ok,
    /// Do not sync; suspend with this reason.
    Suspend(String),
}

/// Decide whether a root is safe to sync.
///
/// - `db_count`: number of tracked sync entries for the root.
/// - `already_suspended`: whether the root is already marked suspended.
/// - `has_content`: whether the local root has ≥1 non-excluded, non-alert child.
///
/// A root that was synced before (`db_count > 0`) but now has no content is
/// presumed vanished/unmounted and is suspended. Never auto-resumes.
pub fn evaluate_root_guard(db_count: u64, already_suspended: bool, has_content: bool) -> RootGuard {
    if already_suspended {
        return RootGuard::Suspend("root is suspended".to_string());
    }
    if db_count == 0 {
        return RootGuard::Ok; // never synced: allow initial create + pull
    }
    if !has_content {
        return RootGuard::Suspend(format!(
            "local sync root is empty or missing while {db_count} entries are tracked on Box"
        ));
    }
    RootGuard::Ok
}

/// True if the final path component is the alert breadcrumb file.
fn is_alert_path(path: &str) -> bool {
    path.rsplit('/').next() == Some(ALERT_FILENAME)
}
```

In `reconcile()`, skip alert paths. Change the per-path loop body:

```rust
    for path in sorted_paths {
        if is_alert_path(path) {
            continue;
        }
        let local = local_map.get(path).copied();
        let remote = remote_map.get(path).copied();
        let db = db_map.get(path).copied();

        let action = reconcile_entry(path, local, remote, db);
        if let Some(a) = action {
            actions.push(a);
        }
    }
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -j4 -p boxyncd reconciler 2>&1 | tail -20`
Expected: PASS (existing + 5 new tests).

- [ ] **Step 5: Clippy + commit**

```bash
cargo clippy -j4 -- -D warnings
git add src/sync/reconciler.rs
git commit -m "feat(sync): add evaluate_root_guard and alert-file exclusion"
```

---

### Task 3: `has_content` probe (shallow, ignores excludes + alert)

**Files:**
- Modify: `src/sync/mod.rs` (add method + tests)

**Interfaces:**
- Consumes: `reconciler::ALERT_FILENAME`, `SyncRoot::local_excludes()` (returns `Vec<String>` of names).
- Produces: `impl SyncEngine { async fn root_has_content(&self, base_path: &Path, excludes: &[String]) -> bool }`
  - Returns `true` if `base_path` exists and has ≥1 direct child whose name is neither in `excludes` nor equal to `ALERT_FILENAME`; `false` otherwise (including when the dir is missing or unreadable).

- [ ] **Step 1: Write failing tests**

Add a test module near the bottom of `src/sync/mod.rs`. `root_has_content` only needs `base_path`/`excludes`, so tests construct paths directly and call a **free function** `root_has_content_at` that the method delegates to (keeps the test free of a full `SyncEngine`):

```rust
#[cfg(test)]
mod guard_tests {
    use super::root_has_content_at;
    use reconciler::ALERT_FILENAME;

    #[tokio::test]
    async fn missing_dir_has_no_content() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope");
        assert!(!root_has_content_at(&missing, &[]).await);
    }

    #[tokio::test]
    async fn empty_dir_has_no_content() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!root_has_content_at(dir.path(), &[]).await);
    }

    #[tokio::test]
    async fn alert_only_dir_has_no_content() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join(ALERT_FILENAME), b"x").await.unwrap();
        assert!(!root_has_content_at(dir.path(), &[]).await);
    }

    #[tokio::test]
    async fn excluded_only_dir_has_no_content() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::create_dir(dir.path().join(".git")).await.unwrap();
        let excludes = vec![".git".to_string()];
        assert!(!root_has_content_at(dir.path(), &excludes).await);
    }

    #[tokio::test]
    async fn real_file_has_content() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("hello.txt"), b"hi").await.unwrap();
        assert!(root_has_content_at(dir.path(), &[]).await);
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -j4 -p boxyncd guard_tests 2>&1 | tail -20`
Expected: FAIL — `root_has_content_at` not found.

- [ ] **Step 3: Implement the probe**

Add near the other free helpers in `src/sync/mod.rs` (top-level, not inside `impl`):

```rust
/// Shallow check: does `base_path` contain at least one direct child that is
/// neither excluded nor the alert breadcrumb? Missing/unreadable dir => false.
/// Deliberately non-recursive so it is cheap to call on every watcher event.
async fn root_has_content_at(base_path: &Path, excludes: &[String]) -> bool {
    let mut rd = match tokio::fs::read_dir(base_path).await {
        Ok(rd) => rd,
        Err(_) => return false, // missing or unreadable
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == reconciler::ALERT_FILENAME {
            continue;
        }
        if excludes.iter().any(|e| e.as_str() == name) {
            continue;
        }
        return true;
    }
    false
}
```

Add the thin method delegating to it, inside `impl SyncEngine`:

```rust
    /// Whether the given root has real local content (see `root_has_content_at`).
    async fn root_has_content(&self, base_path: &Path, excludes: &[String]) -> bool {
        root_has_content_at(base_path, excludes).await
    }
```

Note: `local_excludes()` returns full names/patterns; the shallow probe compares
by exact top-level name, which is sufficient for the vanished-root case (whole
tree gone => zero children). Nested glob patterns are intentionally not expanded
here.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -j4 -p boxyncd guard_tests 2>&1 | tail -20`
Expected: PASS (5 tests).

- [ ] **Step 5: Clippy + commit**

```bash
cargo clippy -j4 --all-targets -- -D warnings
git add src/sync/mod.rs
git commit -m "feat(sync): add shallow root_has_content probe"
```

---

### Task 4: Alert breadcrumb writer (local + Box)

**Files:**
- Modify: `src/sync/mod.rs` (add method)

**Interfaces:**
- Consumes: `self.pool`, `self.client`, `reconciler::ALERT_FILENAME`, `SyncRoot { local_path, box_folder_id }`, `client.upload_file(local_path, parent_id, remote_name, None) -> Result<BoxFile>`.
- Produces: `impl SyncEngine { async fn write_alert_files(&self, root_index: i64, tracked_count: u64, reason: &str) }` — best-effort, logs failures, never returns an error.

- [ ] **Step 1: Implement the writer (no unit test — side-effecting best-effort I/O; covered via Task 5 integration)**

Add inside `impl SyncEngine` in `src/sync/mod.rs`:

```rust
    /// Best-effort: write the `00-BOXYNCD-ALERT.txt` breadcrumb into the local
    /// root (created if needed) and upload a copy to the Box folder root, so a
    /// user sees the alert whether they look at the filesystem or the Box UI.
    /// Written once per trip (guarded by the `alert_written` flag by the caller).
    async fn write_alert_files(&self, root_index: i64, tracked_count: u64, reason: &str) {
        let root = &self.config.sync[root_index as usize];
        let base_path = &root.local_path;
        let now = chrono::Utc::now().to_rfc3339();
        let body = format!(
            "============================================================\n\
             \x20 BOXYNCD SAFETY ALERT — SYNC PAUSED FOR THIS FOLDER\n\
             ============================================================\n\
             boxyncd found the local sync folder\n\n\
             \x20   {path}\n\n\
             missing or empty, though it should hold {count} entries tracked\n\
             on Box.com. To protect your data, syncing for THIS folder is\n\
             PAUSED. Nothing on Box has been deleted.\n\n\
             LIKELY CAUSE\n\
             \x20 * the folder was deleted / moved / renamed, or\n\
             \x20 * a disk or network mount is not mounted.\n\n\
             HOW TO FIX\n\
             \x20 A) Restore the folder so it contains ALL its files, then:\n\
             \x20        boxyncd resume\n\
             \x20    (refused unless every file boxyncd tracks is present.)\n\n\
             \x20 B) If the local copy is gone or incomplete and you want Box\n\
             \x20    to restore what's missing:\n\
             \x20        boxyncd resume --from-box\n\
             \x20    (re-downloads missing files from Box, keeps any extra\n\
             \x20     local files; refused if a present file has local edits.)\n\n\
             Nothing on Box has been or will be deleted either way.\n\
             Reason: {reason}\n\
             Paused at {now}.\n\
             ============================================================\n",
            path = base_path.display(),
            count = tracked_count,
            reason = reason,
            now = now,
        );

        // Local copy (best-effort). Create the root dir if it is missing so the
        // breadcrumb is visible where the user looks.
        if let Err(e) = tokio::fs::create_dir_all(base_path).await {
            tracing::warn!(error = %e, "could not create root dir for alert file");
        }
        let local_alert = base_path.join(reconciler::ALERT_FILENAME);
        if let Err(e) = tokio::fs::write(&local_alert, body.as_bytes()).await {
            tracing::warn!(error = %e, path = %local_alert.display(), "could not write local alert file");
        }

        // Box copy (best-effort). Upload the same file to the Box folder root.
        if local_alert.exists() {
            match self
                .client
                .upload_file(&local_alert, &root.box_folder_id, reconciler::ALERT_FILENAME, None)
                .await
            {
                Ok(_) => tracing::info!("uploaded alert breadcrumb to Box"),
                Err(e) => tracing::warn!(error = %e, "could not upload alert file to Box"),
            }
        }
    }
```

- [ ] **Step 2: Verify it compiles**

Run: `cargo build -j4 2>&1 | tail -5`
Expected: builds (a `dead_code` warning for the unused method is acceptable *only* until Task 5 wires it; if clippy `-D warnings` is run now it will fail — so do NOT run `-D warnings` here, just `cargo build`).

- [ ] **Step 3: Commit**

```bash
git add src/sync/mod.rs
git commit -m "feat(sync): add best-effort alert breadcrumb writer (local + Box)"
```

---

### Task 5: Gate `sync_root` (full sync) — the primary fix

**Files:**
- Modify: `src/sync/mod.rs:121-163` (`sync_root`)

**Interfaces:**
- Consumes: `state::get_all_for_root`, `state::is_suspended`, `state::suspend`, `state::alert_written`, `state::mark_alert_written`, `self.root_has_content`, `self.write_alert_files`, `reconciler::{evaluate_root_guard, RootGuard}`.
- Produces: guarded `sync_root` that returns `SyncOutcome::default()` (no actions) when suspended.

- [ ] **Step 1: Write a failing integration test**

Add to the `guard_tests` module in `src/sync/mod.rs`. This test drives the pure decision through a realistic scenario using a helper that mirrors the gate logic — verifying that a synced-then-emptied root yields `Suspend` while the same root with content yields `Ok`:

```rust
    use super::reconciler::{evaluate_root_guard, RootGuard};

    #[tokio::test]
    async fn synced_then_emptied_root_suspends() {
        let dir = tempfile::tempdir().unwrap();
        // Simulate: DB has 5 entries, root now empty.
        let has_content = root_has_content_at(dir.path(), &[]).await;
        let guard = evaluate_root_guard(5, false, has_content);
        assert!(matches!(guard, RootGuard::Suspend(_)));
    }

    #[tokio::test]
    async fn synced_root_with_file_is_ok() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("a.txt"), b"a").await.unwrap();
        let has_content = root_has_content_at(dir.path(), &[]).await;
        let guard = evaluate_root_guard(5, false, has_content);
        assert!(matches!(guard, RootGuard::Ok));
    }
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -j4 -p boxyncd guard_tests::synced 2>&1 | tail -20`
Expected: FAIL to compile — `evaluate_root_guard`/`RootGuard` not yet imported into this module scope (import added in Step 3), or PASS trivially if imports resolve. If it compiles and passes, that is fine — these guard the pure logic; the real wiring is verified by manual check in Step 4.

- [ ] **Step 3: Rewrite the top of `sync_root`**

Replace lines 121-139 (from `async fn sync_root` through the `db_by_path` construction) so the guard runs BEFORE `create_dir_all`:

```rust
    /// Sync a single root: guard health, walk remote, walk local, reconcile, execute.
    async fn sync_root(&self, root_index: i64) -> Result<SyncOutcome> {
        let root = &self.config.sync[root_index as usize];
        let base_path = &root.local_path;

        // --- Vanished-root safety gate (runs BEFORE any create_dir_all) ---
        let db_entries = state::get_all_for_root(&self.pool, root_index).await?;
        let db_count = db_entries.len() as u64;
        let already_suspended = state::is_suspended(&self.pool, root_index).await?;
        let local_excludes = root.local_excludes();
        let has_content = self.root_has_content(base_path, &local_excludes).await;

        match reconciler::evaluate_root_guard(db_count, already_suspended, has_content) {
            reconciler::RootGuard::Suspend(reason) => {
                if !already_suspended {
                    tracing::error!(
                        root = %base_path.display(),
                        tracked = db_count,
                        reason = %reason,
                        "SUSPENDING sync root: local folder vanished/empty — refusing to \
                         propagate deletions to Box. Run `boxyncd resume` after restoring it."
                    );
                    state::suspend(&self.pool, root_index, &reason).await?;
                }
                // Write the breadcrumb once.
                if !state::alert_written(&self.pool, root_index).await? {
                    self.write_alert_files(root_index, db_count, &reason).await;
                    state::mark_alert_written(&self.pool, root_index).await?;
                }
                return Ok(SyncOutcome::default());
            }
            reconciler::RootGuard::Ok => {}
        }

        // Ensure local root directory exists — ONLY on first-ever sync. Never
        // recreate a vanished root that was synced before (guard handled that).
        if db_count == 0 {
            tokio::fs::create_dir_all(base_path)
                .await
                .with_context(|| format!("Failed to create sync root: {}", base_path.display()))?;
        }

        // 1. Walk the remote tree
        tracing::debug!("walking remote tree");
        let remote_tree = self
            .walk_remote_tree(&root.box_folder_id, "", &root.exclude)
            .await?;
        tracing::debug!(count = remote_tree.len(), "remote entries found");

        // 2. DB baseline already loaded above.
        tracing::debug!(count = db_entries.len(), "DB entries loaded");
        let db_by_path: std::collections::HashMap<&str, &SyncEntry> = db_entries
            .iter()
            .map(|e| (e.relative_path.as_str(), e))
            .collect();
```

Then verify the rest of `sync_root` (the local walk at the old line 146-151 onward) still uses `local_excludes`, `db_by_path`, `db_entries` — it does. Remove the now-duplicate `let local_excludes = root.local_excludes();` further down if present (there was one at old line 147) to avoid shadowing/redefinition.

- [ ] **Step 4: Build, test, manual reasoning check**

Run: `cargo test -j4 -p boxyncd 2>&1 | tail -20`
Expected: PASS. Confirm by reading the diff that `create_dir_all` is now behind `db_count == 0` and the guard precedes it.

- [ ] **Step 5: Clippy + commit**

```bash
cargo clippy -j4 --all-targets -- -D warnings
git add src/sync/mod.rs
git commit -m "feat(sync): gate full sync on root health; stop recreating vanished roots"
```

---

### Task 6: Gate `sync_local_change` (targeted watcher path)

**Files:**
- Modify: `src/sync/mod.rs:924-932` (top of `sync_local_change`)

**Interfaces:**
- Consumes: same guard helpers as Task 5.
- Produces: `sync_local_change` returns `SyncOutcome::default()` when the root is suspended or newly-vanished, so an `rm -rf` burst suspends on the first event and skips the rest.

- [ ] **Step 1: Insert the guard at the top of `sync_local_change`**

Immediately after `let base_path = &root.local_path;` (line 930), before the existing `tracing::info!(path = ...)`:

```rust
        // --- Vanished-root safety gate: never propagate a targeted deletion
        // when the whole root has vanished. First rm -rf event trips + suspends;
        // subsequent events see the suspended flag and skip cheaply. ---
        let already_suspended = state::is_suspended(&self.pool, root_index).await?;
        if already_suspended {
            tracing::debug!(root_index, "root suspended — skipping targeted change");
            return Ok(SyncOutcome::default());
        }
        let db_count =
            state::get_all_for_root(&self.pool, root_index).await?.len() as u64;
        let local_excludes = root.local_excludes();
        let has_content = self.root_has_content(base_path, &local_excludes).await;
        if let reconciler::RootGuard::Suspend(reason) =
            reconciler::evaluate_root_guard(db_count, false, has_content)
        {
            tracing::error!(
                root = %base_path.display(),
                tracked = db_count,
                reason = %reason,
                "SUSPENDING sync root from targeted change: local folder vanished/empty. \
                 Run `boxyncd resume` after restoring it."
            );
            state::suspend(&self.pool, root_index, &reason).await?;
            if !state::alert_written(&self.pool, root_index).await? {
                self.write_alert_files(root_index, db_count, &reason).await;
                state::mark_alert_written(&self.pool, root_index).await?;
            }
            return Ok(SyncOutcome::default());
        }
```

- [ ] **Step 2: Build + test**

Run: `cargo test -j4 -p boxyncd 2>&1 | tail -20`
Expected: PASS.

- [ ] **Step 3: Clippy + commit**

```bash
cargo clippy -j4 --all-targets -- -D warnings
git add src/sync/mod.rs
git commit -m "feat(sync): gate targeted local-change path on root health"
```

---

### Task 7: `boxyncd resume` command (Mode A — local restored)

**Files:**
- Modify: `src/main.rs` (add `Resume` subcommand + handler)
- Modify: `src/sync/mod.rs` (add `resume_root` engine method + tests)

**Interfaces:**
- Consumes: `state::list_suspended`, `state::clear_suspension`, `state::get_all_for_root`, `reconciler::ALERT_FILENAME`, `client.list_folder_items`, `client.delete_file`.
- Produces:
  - `impl SyncEngine { pub async fn resume_root(&self, root_index: i64) -> Result<ResumeOutcome> }`
  - `pub enum ResumeOutcome { Resumed, RefusedMissing(usize) }` (count of missing tracked paths)
  - CLI: `Command::Resume { target: Option<String>, from_box: bool }`

- [ ] **Step 1: Add the CLI variant**

In `src/main.rs`, add to `enum Command` (after `DryRun`):

```rust
    /// Resume a sync root that was suspended after its local folder vanished.
    Resume {
        /// Which root to resume (path or numeric index). Omit for all suspended roots.
        target: Option<String>,
        /// Re-download everything from Box instead of requiring the local copy
        /// to be fully restored (see docs). Refused if a present file has local edits.
        #[arg(long)]
        from_box: bool,
    },
```

- [ ] **Step 2: Write failing test for `resume_root` (Mode A refusal + success)**

Add to `guard_tests` in `src/sync/mod.rs` a test of the *presence* helper the engine uses. Factor the "which tracked paths are missing" check into a free function `missing_tracked_paths(base_path, entries) -> Vec<String>` and test it:

```rust
    use super::missing_tracked_paths;
    use super::state::SyncEntry;

    fn entry(path: &str) -> SyncEntry {
        SyncEntry {
            id: 0, sync_root_index: 0, box_id: Some("b".into()),
            box_parent_id: None, entry_type: "file".into(),
            relative_path: path.into(), local_sha1: Some("x".into()),
            remote_sha1: Some("x".into()), remote_etag: None,
            remote_version_id: None, remote_modified_at: None,
            local_modified_at: None, local_size: Some(1),
            sync_status: "synced".into(), last_sync_at: None,
            last_error: None, retry_count: 0, trashed_at: None, trash_path: None,
        }
    }

    #[tokio::test]
    async fn missing_paths_detected() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("a.txt"), b"a").await.unwrap();
        let entries = vec![entry("a.txt"), entry("b.txt")];
        let missing = missing_tracked_paths(dir.path(), &entries).await;
        assert_eq!(missing, vec!["b.txt".to_string()]);
    }

    #[tokio::test]
    async fn no_missing_when_all_present() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("a.txt"), b"a").await.unwrap();
        let entries = vec![entry("a.txt")];
        assert!(missing_tracked_paths(dir.path(), &entries).await.is_empty());
    }
```

- [ ] **Step 3: Run to verify failure**

Run: `cargo test -j4 -p boxyncd guard_tests::missing 2>&1 | tail -20`
Expected: FAIL — `missing_tracked_paths` not found.

- [ ] **Step 4: Implement `missing_tracked_paths`, `delete_box_alert`, `resume_root`**

Add free helper in `src/sync/mod.rs`:

```rust
/// Tracked relative paths that are absent on local disk (files and folders).
async fn missing_tracked_paths(base_path: &Path, entries: &[SyncEntry]) -> Vec<String> {
    let mut missing = Vec::new();
    for e in entries {
        let p = base_path.join(&e.relative_path);
        if tokio::fs::symlink_metadata(&p).await.is_err() {
            missing.push(e.relative_path.clone());
        }
    }
    missing.sort();
    missing
}
```

Add engine methods in `impl SyncEngine`:

```rust
/// Result of resuming a suspended root.
#[derive(Debug)]
pub enum ResumeOutcome {
    /// Suspension cleared; normal sync may proceed.
    Resumed,
    /// Refused: this many tracked paths are still missing locally.
    RefusedMissing(usize),
}
```

(place the enum at module scope, above `impl SyncEngine`), then:

```rust
    /// Best-effort removal of the alert breadcrumb from the Box folder root.
    async fn delete_box_alert(&self, root_index: i64) {
        let root = &self.config.sync[root_index as usize];
        match self.client.list_folder_items(&root.box_folder_id).await {
            Ok(items) => {
                for it in items {
                    if it.name == reconciler::ALERT_FILENAME {
                        if let Err(e) = self.client.delete_file(&it.id, None).await {
                            tracing::warn!(error = %e, "could not delete Box alert file");
                        }
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "could not list Box folder to remove alert"),
        }
    }

    /// Mode A resume: require the local folder to contain every tracked entry.
    /// On success, delete both alert files and clear suspension.
    pub async fn resume_root(&self, root_index: i64) -> Result<ResumeOutcome> {
        let root = &self.config.sync[root_index as usize];
        let base_path = &root.local_path;
        let entries = state::get_all_for_root(&self.pool, root_index).await?;
        let missing = missing_tracked_paths(base_path, &entries).await;
        if !missing.is_empty() {
            return Ok(ResumeOutcome::RefusedMissing(missing.len()));
        }
        // Clean up breadcrumbs, then clear suspension.
        let local_alert = base_path.join(reconciler::ALERT_FILENAME);
        let _ = tokio::fs::remove_file(&local_alert).await;
        self.delete_box_alert(root_index).await;
        state::clear_suspension(&self.pool, root_index).await?;
        Ok(ResumeOutcome::Resumed)
    }
```

Confirm `BoxItem` (returned by `list_folder_items`) has `name: String` and `id: String` fields — see `src/box_api/types.rs`; adjust field access if names differ.

- [ ] **Step 5: Wire the CLI handler**

In `src/main.rs`, add a `Command::Resume { .. }` arm in the `match cli.command` block (Mode B branch is filled by Task 8; for now handle Mode A and stub `from_box`):

```rust
        Command::Resume { target, from_box } => {
            let pool = db::init_db(db_path).await?;
            let token_mgr = Arc::new(auth::TokenManager::new(&cfg)?);
            let client = Arc::new(box_api::BoxClient::new(token_mgr));
            let engine = sync::SyncEngine::new(pool.clone(), client, cfg.clone());
            let exit = run_resume(&engine, &pool, &cfg, target.as_deref(), from_box).await;
            pool.close().await;
            std::process::exit(exit);
        }
```

Add the handler function (Mode A path; Mode B calls `resume_root_from_box`, added in Task 8):

```rust
/// Resolve a target (path or index) to root indices; None => all suspended.
async fn resolve_resume_targets(
    pool: &sqlx::SqlitePool,
    cfg: &config::Config,
    target: Option<&str>,
) -> Result<Vec<i64>> {
    match target {
        None => Ok(sync::state::list_suspended(pool)
            .await?
            .into_iter()
            .map(|s| s.sync_root_index)
            .collect()),
        Some(t) => {
            if let Ok(idx) = t.parse::<i64>() {
                if (idx as usize) < cfg.sync.len() {
                    return Ok(vec![idx]);
                }
            }
            // Match by local path.
            for (i, r) in cfg.sync.iter().enumerate() {
                if r.local_path.to_string_lossy() == t {
                    return Ok(vec![i as i64]);
                }
            }
            anyhow::bail!("no sync root matches '{t}'");
        }
    }
}

async fn run_resume(
    engine: &sync::SyncEngine,
    pool: &sqlx::SqlitePool,
    cfg: &config::Config,
    target: Option<&str>,
    from_box: bool,
) -> i32 {
    let targets = match resolve_resume_targets(pool, cfg, target).await {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    if targets.is_empty() {
        println!("No suspended sync roots.");
        return 0;
    }
    let mut had_refusal = false;
    for idx in targets {
        let path = cfg.sync[idx as usize].local_path.display().to_string();
        let result = if from_box {
            engine.resume_root_from_box(idx).await
        } else {
            engine.resume_root(idx).await.map(Into::into)
        };
        match result {
            Ok(sync::ResumeReport::Resumed) => {
                println!("resumed: {path}");
                if let Err(e) = engine.sync_one_root(idx).await {
                    eprintln!("  warning: sync after resume failed: {e}");
                }
            }
            Ok(sync::ResumeReport::RefusedMissing(n)) => {
                had_refusal = true;
                eprintln!("refused: {path} — {n} tracked file(s) still missing locally. \
                           Restore the folder fully, or use `boxyncd resume --from-box`.");
            }
            Ok(sync::ResumeReport::RefusedModified(files)) => {
                had_refusal = true;
                eprintln!("refused: {path} — {} locally-modified file(s) present; \
                           resolve them first: {:?}", files.len(), files);
            }
            Err(e) => {
                had_refusal = true;
                eprintln!("error resuming {path}: {e}");
            }
        }
    }
    if had_refusal { 1 } else { 0 }
}
```

Add a unifying `ResumeReport` enum and `From<ResumeOutcome>` + a public `sync_one_root` in `src/sync/mod.rs`:

```rust
/// Unified CLI-facing resume result across Mode A and Mode B.
#[derive(Debug)]
pub enum ResumeReport {
    Resumed,
    RefusedMissing(usize),
    RefusedModified(Vec<String>),
}

impl From<ResumeOutcome> for ResumeReport {
    fn from(o: ResumeOutcome) -> Self {
        match o {
            ResumeOutcome::Resumed => ResumeReport::Resumed,
            ResumeOutcome::RefusedMissing(n) => ResumeReport::RefusedMissing(n),
        }
    }
}

impl SyncEngine {
    /// Public wrapper to sync a single root by index (used after resume).
    pub async fn sync_one_root(&self, root_index: i64) -> Result<SyncOutcome> {
        self.sync_root(root_index).await
    }
}
```

Note: `resume_root_from_box` is added in Task 8; until then the plan's Task 7
build will fail to resolve it. To keep Task 7 independently compilable, TEMPORARILY
stub it in `src/sync/mod.rs`:

```rust
impl SyncEngine {
    pub async fn resume_root_from_box(&self, _root_index: i64) -> Result<ResumeReport> {
        anyhow::bail!("--from-box not yet implemented")
    }
}
```

(Task 8 replaces this stub with the real implementation.)

- [ ] **Step 6: Build + test**

Run: `cargo test -j4 -p boxyncd guard_tests::missing 2>&1 | tail -20 && cargo build -j4 2>&1 | tail -5`
Expected: tests PASS; build succeeds.

- [ ] **Step 7: Clippy + commit**

```bash
cargo clippy -j4 --all-targets -- -D warnings
git add src/main.rs src/sync/mod.rs
git commit -m "feat(cli): add `resume` command (Mode A: local restored)"
```

---

### Task 8: `resume --from-box` (Mode B — re-pull from Box)

**Files:**
- Modify: `src/sync/mod.rs` (replace the `resume_root_from_box` stub; add baseline reset + modification pre-check + tests)

**Interfaces:**
- Consumes: `state::get_all_for_root`, `util::hash::compute_sha1`, `state::clear_suspension`, `self.delete_box_alert`, `self.sync_one_root`, `reconciler::ALERT_FILENAME`.
- Produces: `pub async fn resume_root_from_box(&self, root_index: i64) -> Result<ResumeReport>` — refuses if any present tracked *file* is locally modified; otherwise resets the baseline and re-pulls.

- [ ] **Step 1: Write failing test for the modification pre-check**

Add to `guard_tests` in `src/sync/mod.rs`. Factor the check into a free function `locally_modified_files(base_path, entries) -> Vec<String>` and test it:

```rust
    use super::locally_modified_files;

    #[tokio::test]
    async fn modified_present_file_detected() {
        let dir = tempfile::tempdir().unwrap();
        // File exists locally with content whose sha1 differs from baseline.
        tokio::fs::write(dir.path().join("a.txt"), b"CHANGED").await.unwrap();
        let mut e = entry("a.txt");
        e.local_sha1 = Some("0000000000000000000000000000000000000000".into());
        let modified = locally_modified_files(dir.path(), &[e]).await;
        assert_eq!(modified, vec!["a.txt".to_string()]);
    }

    #[tokio::test]
    async fn missing_file_is_not_modified() {
        let dir = tempfile::tempdir().unwrap();
        let e = entry("gone.txt"); // not on disk
        assert!(locally_modified_files(dir.path(), &[e]).await.is_empty());
    }
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -j4 -p boxyncd guard_tests::modified 2>&1 | tail -20`
Expected: FAIL — `locally_modified_files` not found.

- [ ] **Step 3: Implement the pre-check and Mode B**

Add free helper in `src/sync/mod.rs` (uses the existing `crate::util::hash::compute_sha1`):

```rust
/// Tracked FILES that exist locally but whose content differs from the baseline
/// `local_sha1`. Missing files and folders are ignored.
async fn locally_modified_files(base_path: &Path, entries: &[SyncEntry]) -> Vec<String> {
    let mut modified = Vec::new();
    for e in entries {
        if e.entry_type != "file" {
            continue;
        }
        let Some(baseline) = e.local_sha1.as_deref() else {
            continue;
        };
        let p = base_path.join(&e.relative_path);
        if tokio::fs::symlink_metadata(&p).await.is_err() {
            continue; // missing => not a modification (will be re-pulled)
        }
        if let Ok(sha) = crate::util::hash::compute_sha1(&p).await
            && sha != baseline
        {
            modified.push(e.relative_path.clone());
        }
    }
    modified.sort();
    modified
}
```

Replace the `resume_root_from_box` stub with the real implementation:

```rust
    /// Mode B resume: re-download from Box. Refuses if any present tracked file
    /// has local edits. Otherwise deletes alert files, resets the baseline
    /// (sync_entries + stream_position), clears suspension, and re-syncs — which
    /// (with an empty baseline) can only Download/Upload, never DeleteRemote.
    pub async fn resume_root_from_box(&self, root_index: i64) -> Result<ResumeReport> {
        let root = &self.config.sync[root_index as usize];
        let base_path = &root.local_path;
        let entries = state::get_all_for_root(&self.pool, root_index).await?;

        let modified = locally_modified_files(base_path, &entries).await;
        if !modified.is_empty() {
            return Ok(ResumeReport::RefusedModified(modified));
        }

        // Delete the Box alert first so it is not pulled back down as content.
        self.delete_box_alert(root_index).await;
        let local_alert = base_path.join(reconciler::ALERT_FILENAME);
        let _ = tokio::fs::remove_file(&local_alert).await;

        // Reset the baseline: drop tracked entries + stream position for this root.
        sqlx::query("DELETE FROM sync_entries WHERE sync_root_index = ?")
            .bind(root_index)
            .execute(&self.pool)
            .await
            .context("Failed to reset sync_entries for --from-box")?;
        sqlx::query("DELETE FROM stream_positions WHERE sync_root_index = ?")
            .bind(root_index)
            .execute(&self.pool)
            .await
            .context("Failed to reset stream_position for --from-box")?;

        // Clear suspension; the next sync sees db_count == 0 (initial pull).
        state::clear_suspension(&self.pool, root_index).await?;
        Ok(ResumeReport::Resumed)
    }
```

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -j4 -p boxyncd guard_tests::modified 2>&1 | tail -20`
Expected: PASS (2 tests).

- [ ] **Step 5: Clippy + commit**

```bash
cargo clippy -j4 --all-targets -- -D warnings
git add src/sync/mod.rs
git commit -m "feat(cli): implement `resume --from-box` via safe baseline reset"
```

---

### Task 9: Surface suspended roots in `status` and `dry-run`

**Files:**
- Modify: `src/main.rs` (`print_status` ~line 471, `run_dry_run` ~line 584)

**Interfaces:**
- Consumes: `sync::state::list_suspended`.
- Produces: `status` prints a prominent SUSPENDED banner per suspended root; `dry-run` notes suspended roots instead of implying phantom deletes.

- [ ] **Step 1: Add suspended banner to `print_status`**

Near the top of `print_status` (after the pool is available), add:

```rust
    let suspended = sync::state::list_suspended(pool).await?;
    if !suspended.is_empty() {
        println!("⚠  SUSPENDED SYNC ROOTS (deletions to Box are blocked):");
        for s in &suspended {
            let path = cfg
                .sync
                .get(s.sync_root_index as usize)
                .map(|r| r.local_path.display().to_string())
                .unwrap_or_else(|| format!("root #{}", s.sync_root_index));
            println!(
                "   {path}\n      reason: {}\n      since:  {}\n      fix:    boxyncd resume   (or: boxyncd resume --from-box)",
                s.reason.as_deref().unwrap_or("(unknown)"),
                s.suspended_at.as_deref().unwrap_or("(unknown)"),
            );
        }
        println!();
    }
```

- [ ] **Step 2: Note suspended roots in `run_dry_run`**

`run_dry_run` opens its own pool (confirm by reading lines ~584-620). After the pool is available and before/with printing per-root actions, add:

```rust
    let suspended = sync::state::list_suspended(&pool).await.unwrap_or_default();
    let is_suspended = |idx: usize| suspended.iter().any(|s| s.sync_root_index as usize == idx);
```

and when iterating roots, if `is_suspended(index)`, print
`"root {index}: SUSPENDED (vanished local folder) — run `boxyncd resume`"` and
skip printing reconcile actions for it. (Adapt to the existing loop shape in
`run_dry_run`; if it currently uses `engine.dry_run()` results, filter those
tuples by `is_suspended`.)

- [ ] **Step 3: Build + manual check**

Run: `cargo build -j4 2>&1 | tail -5`
Expected: builds. Read the diff to confirm both call sites compile and use the right pool variable name.

- [ ] **Step 4: Clippy + commit**

```bash
cargo clippy -j4 --all-targets -- -D warnings
git add src/main.rs
git commit -m "feat(cli): surface suspended roots in status and dry-run"
```

---

### Task 10: End-to-end guard test + docs + changelog

**Files:**
- Modify: `src/sync/mod.rs` (one integration-style test exercising suspend→resume via a real DB)
- Modify: `CHANGES.md`
- Modify: `docs/` (add a short "Safety: vanished local folder" section if a user guide exists; otherwise skip)

**Interfaces:** none new.

- [ ] **Step 1: Write an end-to-end suspend/clear test (DB-level, no Box)**

Add to `guard_tests` in `src/sync/mod.rs` — verify the state transitions the gate relies on, using an in-memory DB:

```rust
    use super::state;

    async fn mem_pool() -> sqlx::SqlitePool {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn suspend_then_clear_roundtrip() {
        let pool = mem_pool().await;
        // Simulate a tripped root.
        state::suspend(&pool, 0, "local sync root is empty").await.unwrap();
        assert!(state::is_suspended(&pool, 0).await.unwrap());
        // A subsequent guard call with content present must STILL be suspended
        // (no auto-resume).
        let g = reconciler::evaluate_root_guard(5, true, true);
        assert!(matches!(g, reconciler::RootGuard::Suspend(_)));
        // Explicit clear (what resume does) lifts it.
        state::clear_suspension(&pool, 0).await.unwrap();
        assert!(!state::is_suspended(&pool, 0).await.unwrap());
        let g2 = reconciler::evaluate_root_guard(5, false, true);
        assert!(matches!(g2, reconciler::RootGuard::Ok));
    }
```

- [ ] **Step 2: Run the full test suite**

Run: `cargo test -j4 2>&1 | tail -20`
Expected: all PASS.

- [ ] **Step 3: Update CHANGES.md**

Under `## Unreleased` → `### New`:

```markdown
- Vanished-root safety guard: if a sync root's local folder goes missing or empty
  while boxyncd still tracks its contents (e.g. the folder was deleted or a disk
  is unmounted), the root is **suspended** instead of propagating a mass delete
  to Box. A `00-BOXYNCD-ALERT.txt` breadcrumb is written locally and to Box, and
  syncing for that root pauses until you run `boxyncd resume` (after fully
  restoring the folder) or `boxyncd resume --from-box` (re-download everything
  from Box). Other roots are unaffected. Neither recovery mode ever deletes Box content.
```

- [ ] **Step 4: Final clippy + commit**

```bash
cargo fmt
cargo clippy -j4 --all-targets -- -D warnings
cargo test -j4 2>&1 | tail -5
git add -A
git commit -m "test(sync): end-to-end suspend/resume roundtrip; docs + changelog"
```

---

## Self-Review

**Spec coverage:**
- Trip condition (`was_synced && !has_content`) → Task 2 (`evaluate_root_guard`) + Task 3 (`has_content`). ✓
- Cheap shallow probe → Task 3. ✓
- Persisted suspension (`sync_root_state`, alert_written) → Task 1. ✓
- Gate `sync_root`, stop recreating vanished roots → Task 5. ✓
- Gate `sync_local_change` (targeted path) → Task 6. ✓
- Alert breadcrumb local + Box, excluded from content/reconcile → Task 4 (writer) + Task 2 (exclusion) + Task 3 (probe ignores it). ✓
- Mode A `resume` (all tracked present) → Task 7. ✓
- Mode B `resume --from-box` (no local mods; baseline reset; never DeleteRemote) → Task 8. ✓
- Ambiguous state refused by both → Task 7 (missing) + Task 8 (modified). ✓
- Surfacing in status/dry-run → Task 9. ✓
- Preserved behavior (initial sync via `db_count == 0`) → Task 5. ✓
- CHANGES.md → Task 10. ✓

**Placeholder scan:** No TBD/TODO left. The `resume_root_from_box` stub in Task 7 is explicitly temporary and replaced in Task 8 (called out in both tasks).

**Type consistency:**
- `RootGuard { Ok, Suspend(String) }`, `evaluate_root_guard(u64, bool, bool)` — consistent across Tasks 2/5/6/10.
- `ResumeOutcome { Resumed, RefusedMissing(usize) }` (engine) mapped to CLI `ResumeReport { Resumed, RefusedMissing(usize), RefusedModified(Vec<String>) }` via `From` — Task 7/8.
- `resume_root -> Result<ResumeOutcome>` (Mode A), `resume_root_from_box -> Result<ResumeReport>` (Mode B); `run_resume` maps `resume_root` through `.map(Into::into)`. Consistent.
- `ALERT_FILENAME` used identically in Tasks 2/3/4/7/8.
- Verify against real code during execution: `BoxItem` field names (`name`, `id`) in `src/box_api/types.rs`; `client.list_folder_items`, `client.delete_file`, `client.upload_file` signatures (confirmed in `src/box_api/{folders,files}.rs`); `util::hash::compute_sha1` path (confirmed in `src/util/hash.rs`).

**Open verification for the implementer:** `run_dry_run` pool variable name and loop shape (Task 9 Step 2) must be read from `src/main.rs:584+` before editing.
