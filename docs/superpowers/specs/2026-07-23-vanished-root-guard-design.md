# Vanished-root safety guard — design

Status: approved design, pending implementation plan
Date: 2026-07-23

## Problem

If the local folder a sync root points at disappears — deleted, moved,
renamed, or an external disk / network mount is not mounted — boxyncd does not
crash. Instead it treats the empty location as "the user deleted everything"
and propagates those deletions to Box, wiping the remote copy.

Two mechanisms make this catastrophic today:

1. **`sync_root` recreates the root.** `src/sync/mod.rs` begins every full-sync
   cycle with `tokio::fs::create_dir_all(base_path)`. A removed root is
   silently re-created empty, the local walk returns zero entries, and the
   reconciler hits `(local=None, remote=Some, db=Some)` →
   `SyncAction::DeleteRemote` for **every** tracked entry
   (`src/sync/reconciler.rs:193`).

2. **The watcher propagates deletions one file at a time.** An `rm -rf` of the
   root emits many delete events. Each becomes a targeted
   `Engine::sync_local_change(root, path)` (`src/main.rs:394`) which reconciles
   that single path to `DeleteRemote`. This path bypasses the full-sync cycle
   entirely.

There is currently no threshold, no distinction between "user deleted files"
and "root vanished", and no visible warning for a user who is looking at the
filesystem or the Box web UI rather than the log.

## Goals

- Never propagate mass deletions to Box caused by a vanished/empty local root.
- Cover **both** delete paths (`sync_root` full sync and `sync_local_change`
  targeted sync).
- Make the situation visible to a user who never reads the log — on the local
  filesystem **and** in the Box web UI.
- Provide two Box-safe recovery paths: local restored, or re-pull from Box.
- Keep normal operation (initial sync, ordinary edits, small deletions)
  unchanged.

## Non-goals

- **No mass-deletion circuit breaker.** We deliberately do *not* add a
  percentage/count threshold on deletions. The guard is precise to the
  vanished-root condition only. A partial bulk delete where the root is still
  present and still holds tracked files (i.e. `has_content` is true) is out of
  scope and syncs normally.
- **No supported path to wipe Box in response to a vanished root.** Neither
  recovery mode deletes Box content. Intentionally emptying Box remains a
  Box-UI / reconfigure action.
- **No desktop/notification integration** in this iteration. Visibility is via
  the alert file, the `error` log, and `status` output.

## Trip condition

For a given root, define:

- **`was_synced`** — the DB holds ≥1 `sync_entry` for that `sync_root_index`.
- **`has_content`** — the local root directory exists **and** contains ≥1
  child that is neither excluded nor the alert file (see below). This is a
  cheap, shallow `read_dir` check (first qualifying entry wins) — safe to call
  on every watcher event; it does **not** do a recursive walk.

The guard trips when **`was_synced && !has_content`**.

Rationale: a root with tracked content on record but nothing on disk is
presumed unmounted/removed, not legitimately emptied.

### Pure decision function

The decision is factored into a pure function for table-driven testing,
mirroring how `reconcile` is already pure:

```rust
enum RootGuard {
    Ok,
    Suspend(String), // reason
}

fn evaluate_root_guard(db_count: u64, already_suspended: bool, has_content: bool) -> RootGuard {
    if already_suspended {
        return RootGuard::Suspend("already suspended".into());
    }
    if db_count == 0 {
        return RootGuard::Ok; // never synced: allow initial create + pull
    }
    if !has_content {
        return RootGuard::Suspend(/* "root <path> empty/missing while N entries tracked" */);
    }
    RootGuard::Ok
}
```

Note: once a root is suspended, the guard returns `Suspend` without
re-checking `has_content`. There is **no** auto-resume even after the folder
returns; only an explicit `resume` command clears suspension.

## Persisted suspension state

New table (new migration under `migrations/`):

```sql
CREATE TABLE IF NOT EXISTS sync_root_state (
    sync_root_index INTEGER PRIMARY KEY,
    suspended       INTEGER NOT NULL DEFAULT 0,
    reason          TEXT,
    suspended_at    TEXT,          -- ISO-8601
    alert_written   INTEGER NOT NULL DEFAULT 0
);
```

`alert_written` records that the breadcrumb files were placed, so we write /
upload them exactly once per trip rather than every cycle.

New helpers in `src/sync/state.rs`:

- `is_suspended(pool, root_index) -> bool`
- `suspend(pool, root_index, reason)` (sets `suspended=1`, `reason`,
  `suspended_at`)
- `mark_alert_written(pool, root_index)`
- `clear_suspension(pool, root_index)` (deletes / zeroes the row)
- `list_suspended(pool) -> Vec<(root_index, reason, suspended_at)>`

Roots are identified by `sync_root_index` (index into `config.sync`),
consistent with `sync_entries` and `stream_positions`.

## Integration points

### 1. `sync_root` (periodic full sync)

Gate at the very top, **before** `create_dir_all`:

- Load `db_count` for the root and the suspended flag.
- `evaluate_root_guard(db_count, already_suspended, has_content)`:
  - `Suspend` — if newly detected: `suspend(...)`, place alert files (once),
    `tracing::error!` with remediation hint. Do **not** `create_dir_all`, do
    **not** reconcile or execute. Return a `SyncOutcome` marked suspended.
  - `Ok` — proceed.
- Change the existing `create_dir_all(base_path)` so it runs **only when
  `db_count == 0`** (initial setup). When `Ok` and `was_synced`, the directory
  already exists with content, so the call is unnecessary and must never be
  able to recreate a vanished root.

### 2. `sync_local_change` (watcher-driven, targeted)

Gate at the top with the same function. The first delete event in an `rm -rf`
burst trips and suspends the root; every subsequent event sees the suspended
flag and is cheaply skipped. This is what stops the one-file-at-a-time wipe.

### 3. `run_full_sync`

Already loops per root; a suspended/failed root returns early and does not stop
the others. No structural change beyond honoring the suspended outcome.

## Alert breadcrumb — `00-BOXYNCD-ALERT.txt`

On transition into suspended (guarded by `alert_written`), write a plain-text
alert in two places, both best-effort (a failed write logs but does not block
suspension):

- **Local** — in the sync root (created if missing). The `00-` prefix sorts it
  to the top of directory listings.
- **Box** — uploaded to the sync folder root, so it is visible in the Box web
  UI.

Content (values interpolated at write time):

```
============================================================
  BOXYNCD SAFETY ALERT — SYNC PAUSED FOR THIS FOLDER
============================================================
boxyncd found the local sync folder

    /home/user/BoxSync

missing or empty, though it should hold 1,234 files tracked
on Box.com. To protect your data, syncing for THIS folder is
PAUSED. Nothing on Box has been deleted.

LIKELY CAUSE
  * the folder was deleted / moved / renamed, or
  * a disk or network mount is not mounted.

HOW TO FIX
  A) Restore the folder so it contains ALL its files, then:
         boxyncd resume
     (refused unless every file boxyncd tracks is present.)

  B) If the local copy is gone or incomplete and you want Box
     to restore what's missing:
         boxyncd resume --from-box
     (re-downloads missing files from Box, keeps any extra
      local files; refused if a present file has local edits.)

Nothing on Box has been or will be deleted either way.
Other sync folders are unaffected. Paused at 2026-07-23T09:00Z.
============================================================
```

### Critical interaction: the alert file must not "heal" the root

The moment a local alert file lands in an empty root, a naive content check
would see the root as non-empty and the guard would consider it healthy —
self-healing straight into the wipe. Therefore the alert filename
(`00-BOXYNCD-ALERT.txt`) is treated as an **implicit exclude**:

- `has_content` ignores it (an alert-only folder counts as empty).
- The local walk and the reconciler ignore it, so it never becomes an
  `Upload`, `Download`, or `DeleteRemote` action.

## Recovery

New CLI subcommand, handled before `config::load_config()`'s Box-credential
requirements (needs config for paths + DB, not Box auth — though `--from-box`
does use the Box API to re-pull):

```
boxyncd resume [PATH|INDEX]
boxyncd resume --from-box [PATH|INDEX]
```

With no positional argument, the command targets **all** currently-suspended
roots, applying the relevant precondition to each independently and reporting
per-root results. A named root that is not suspended is reported as such.

Both modes are **Box-safe**: neither can delete content on Box.

### Mode A — `resume` (local restored)

Precondition: the local folder contains **every entry the DB tracks** for the
root. The wipe originates from `(local=None, remote=Some, db=Some)`, so resume
is safe exactly when **no tracked path is locally missing**.

- For each tracked entry, check the local path exists. If any are missing →
  **refuse**, report the count (and a sample) of missing paths, leave
  suspended, non-zero exit.
- If complete → delete both alert files, `clear_suspension`. Normal
  bidirectional sync resumes on the next cycle; local edits upload as usual.

### Mode B — `resume --from-box` (Box fills the gaps)

Precondition: **no locally-present tracked file has local modifications** vs
the DB baseline. Missing tracked files are fine (they get re-downloaded); extra
untracked local files are fine (kept, uploaded as new).

Per tracked entry:

- present & matches baseline → in sync, kept
- missing locally → re-downloaded from Box (never `DeleteRemote`)
- present but modified → **refuse the operation**, list offending files
- extra untracked local file → kept, uploaded as new

Mechanism (makes "no local deletions" structural, not conditional):

1. **Pre-check:** hash every locally-present tracked file; if any differ from
   the baseline → refuse and list them (leave suspended, non-zero exit).
2. If clean:
   1. delete the **Box** alert file first (so it is not pulled down as
      content), then the local alert file (best-effort);
   2. **reset the baseline:** delete `sync_entries` for the root and reset its
      `stream_position`;
   3. `clear_suspension`;
   4. run a full sync.
3. With the baseline empty, reconcile has no `(…, …, Some db)` case, so
   `DeleteRemote` is **structurally impossible**. Missing files →
   `Download`; present-matching → `RecordSynced` (no transfer); extras →
   `Upload`.

### Coverage of local states

- complete local tree → `resume`
- some files missing (present ones unmodified) → `resume --from-box`
- present files edited during a shaky state → refused by `--from-box`
  (use `resume` once complete, or move the edits aside)
- missing some **and** edited others → refused by both, with guidance

No command ever acts on an ambiguous local tree, and neither ever deletes on
Box.

## Surfacing

- **`boxyncd status`** — list suspended roots prominently, e.g.
  `SUSPENDED: /home/user/BoxSync — vanished at 2026-07-23T09:00Z (run: boxyncd resume)`.
- **`boxyncd dry-run`** — report suspended roots / would-trip state instead of
  listing phantom delete actions.
- **Log** — `tracing::error!` on trip with the path, tracked-entry count, and
  the remediation hint.

## Testing

- **`evaluate_root_guard`** — table-driven unit tests over all combinations of
  `db_count` (0 / >0), `already_suspended` (t/f), `has_content` (t/f).
- **`has_content`** — empty dir, missing dir, alert-file-only dir (→ empty),
  dir with one real file (→ non-empty), dir with only excluded children
  (→ empty).
- **`sync_root` when suspended** — executes **no** actions; returns suspended
  outcome; does not `create_dir_all`.
- **`sync_local_change` when tripped** — first delete event suspends;
  subsequent events skip; no `DeleteRemote` executed.
- **Mode A resume** — refuses when a tracked file is missing; succeeds and
  clears alerts when complete.
- **Mode B `--from-box`** — refuses when a present tracked file is modified;
  on clean input resets baseline and re-pulls; verify no `DeleteRemote` is ever
  produced (baseline empty).
- **Existing reconciler tests** remain unchanged — the guard sits above
  reconcile and does not alter its logic.

## Preserved behavior

- Initial sync (empty DB, root may not exist) still creates the root and pulls
  from Box — the `db_count == 0` branch.
- Ordinary edits and small deletions still propagate — root is present and
  `has_content` is true.
- Only the catastrophic empty/missing-root case is blocked.

## Affected files (anticipated)

- `migrations/<ts>_add_sync_root_state.sql` — new table
- `src/sync/state.rs` — suspension helpers
- `src/sync/reconciler.rs` — treat alert filename as implicit exclude
- `src/sync/mod.rs` — `evaluate_root_guard`, `has_content`, gate in
  `sync_root` and `sync_local_change`, alert writing, `--from-box` baseline
  reset
- `src/box_api/` — upload/delete the Box alert file (reuse existing file ops)
- `src/main.rs` — `resume` subcommand + `--from-box` flag; `status` / dry-run
  surfacing
- `CHANGES.md` — user-visible entry
