# Sync Filter File Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let a person with Samba access only choose what a sync root sends to Box, through a filter file they edit and a report boxyncd writes next to it, confirmed with a key; plus `include` patterns in `config.toml`, a new anchored glob matcher, and no recursive folder deletes.

**Architecture:** A new segment-aware matcher (`src/util/glob.rs`) feeds one `PathFilter` (`src/sync/filter.rs`) that every sync path asks: full walks, single-file paths, the vanished-root probe. Filter-file parsing, key, template, activation rules and the report are pure functions (`filter.rs`, `filter_report.rs`); the engine glue (`filter_flow.rs`) reads the file, keeps the confirmed rules in a new table, and writes the report. The main loop schedules report building off the loop and runs a root sync when a confirmation lands.

**Tech Stack:** Rust 2024, tokio, sqlx/SQLite, `sha2 = "0.11"` (new), tempfile in tests.

**Spec:** `docs/superpowers/specs/2026-12-11-sync-filter-file-design.md` (read sections "Decisions after the pushback review" and "Rules for confirmation" first; they override earlier text).

## Global Constraints

- Build and test with `CARGO_BUILD_JOBS=4 RUST_TEST_THREADS=4` (shared 4-core quota). Gates per task: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
- No test touches the network. Engine tests use `guard_tests::offline_engine_with` (`src/sync/mod.rs`): Box calls fail fast with "Not authenticated".
- No recursive delete of a folder, on Box or locally, anywhere in the sync engine (decision 1).
- A filter change never deletes anything on Box or locally (Non-goals).
- Filter file keywords: `INC`, `EXC`, `CNF`; `#` comments. Key: first 8 lowercase hex digits of SHA-256. Report staleness: 7 days. Quiet time before a report: 10 seconds. Report path list cap: 2000 lines.
- Control files never sync, on either side: `00-BOXYNCD-ALERT.txt` (any depth, as today), the filter file, the report.
- Comments, names, docs: English. CHANGES.md entries: reader is the admin, lead with what they see, max 3 sentences, under `## Unreleased`.
- Commit after each task with a conventional message ending in `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Do not push.

## Review Focus

1. **Notepad saves the filter file as UTF-16 LE with BOM** (`FF FE`). Expect one error "file is UTF-16; save it as UTF-8" in the report, previous rules stay. Test in Task 5.
2. **A Windows user writes `INC Projects\Alpha`.** Expect `\` to mean `/` in filter-file patterns (Windows names cannot hold `\`). Test in Task 5.
3. **Box is not reachable when the report is built** (network down, token expired). Expect a report with the local side only and the sentence "Box could not be reached", never a crash or a missing report. Test in Task 9.
4. **The filter file path is a folder, or unreadable.** Expect an error in the log, no state change, no report write loop. Test in Task 9.
5. **The person saves again while a report is being built.** Expect a second report for the newer content after the first finishes, never two at once for a root. Test in Task 10 (scheduler).

---

### Task 1: Anchored, segment-aware glob matcher

**Files:**
- Create: `src/util/glob.rs`
- Modify: `src/util/mod.rs` (add `pub mod glob;`), `src/util/path.rs` (delete `matches_exclude`, `glob_match`, `simple_glob` and their tests), `src/sync/mod.rs` (call sites at `walk_local_dir` and `list_remote_folder` switch to `PatternSet`), `src/config.rs` (`local_excludes`)
- Test: `src/util/glob.rs` (unit tests)

**Interfaces:**
- Produces:
  - `pub struct Pattern` with `pub fn new(pattern: &str) -> Pattern`, `pub fn matches(&self, path: &str) -> bool`, `pub fn could_match_below(&self, dir: &str) -> bool`, `pub fn probe_dir(&self) -> String`.
  - `pub struct PatternSet` with `pub fn new(patterns: &[String]) -> PatternSet`, `pub fn is_empty(&self) -> bool`, `pub fn any_match(&self, path: &str) -> bool`, `pub fn any_could_match_below(&self, dir: &str) -> bool`, `pub fn probe_dirs(&self) -> Vec<String>`.

Semantics (decision 2): trim; a leading `/` anchors and is removed; trailing `/` is removed; a pattern containing `/` is anchored; a pattern without `/` behaves as `**/<pattern>`; `*` and `?` never cross `/`; `**` is a whole segment matching zero or more segments; an empty pattern matches nothing. `matches` is true when the pattern fully matches the path or any of its parent folders (any prefix of its segments). `could_match_below(dir)`: true if some path strictly below `dir` could match. `probe_dir`: the leading literal (wildcard-free) segments minus the last one, joined with `/`; `""` if fewer than two.

- [ ] **Step 1: Write the failing tests** (table test, each row asserted with a message naming pattern and path)

```rust
#[test]
fn matches_table() {
    let yes = [
        ("Projects/Alpha", "Projects/Alpha"),
        ("Projects/Alpha", "Projects/Alpha/x/y.pdf"),
        ("Projects/Alpha/", "Projects/Alpha/x"),
        ("Projects/Beta/Drawings/**", "Projects/Beta/Drawings"),
        ("Projects/Beta/Drawings/**", "Projects/Beta/Drawings/a/b.dwg"),
        ("*/old/**", "A/old"),
        ("*/old/**", "A/old/x.txt"),
        ("node_modules/**", "node_modules/a.js"),
        ("**/node_modules/**", "src/node_modules/a.js"),
        ("**/node_modules/**", "node_modules/a.js"),
        ("node_modules", "src/deep/node_modules/a.js"),
        ("*.tmp", "c.tmp"),
        ("*.tmp", "a/b/c.tmp"),
        ("*", "a"),
        ("*", "a/b/c"),
        ("a/*", "a/b"),
        ("a/*", "a/b/c"),
        ("file?.txt", "file1.txt"),
        ("/.trash", ".trash/2026-12-01/x"),
        (".trash/sub", ".trash/sub/f"),
        ("*.jpg", "Solidarita\u{308}tsanlass_24.2.2026.jpg"),
    ];
    let no = [
        ("Projects/Alpha", "Projects/Alphabet"),
        ("Projects/Alpha", "X/Projects/Alpha"),
        ("Projects/Beta/Drawings/**", "Projects/Beta/Other.txt"),
        ("*/old/**", "A/B/old/x"),
        ("*/old/**", "old/x"),
        ("node_modules/**", "src/node_modules/a.js"),
        ("*.tmp", "a.tmp.bak"),
        ("a/*", "a"),
        ("file?.txt", "file10.txt"),
        ("/.trash", "sub/.trash/x"),
        ("", "a"),
    ];
    for (p, path) in yes { assert!(Pattern::new(p).matches(path), "{p} should match {path}"); }
    for (p, path) in no { assert!(!Pattern::new(p).matches(path), "{p} should not match {path}"); }
}

#[test]
fn could_match_below_table() {
    let yes = [("Projects/Beta/Drawings/**", "Projects"), ("Projects/Beta/Drawings/**", "Projects/Beta"),
               ("*.pdf", "any/dir"), ("Projects/Alpha", "Projects/Alpha/sub"), ("*/old/**", "A")];
    let no = [("Projects/Beta/Drawings/**", "Other"), ("Projects/Beta/Drawings/**", "Projects/Gamma"),
              ("*/old/**", "A/B"), ("Projects/Alpha", "Projects/Alpha.txt")];
    for (p, d) in yes { assert!(Pattern::new(p).could_match_below(d), "{p} below {d}"); }
    for (p, d) in no { assert!(!Pattern::new(p).could_match_below(d), "{p} not below {d}"); }
}

#[test]
fn probe_dir_table() {
    assert_eq!(Pattern::new("Projects/Beta/Drawings/**").probe_dir(), "Projects/Beta");
    assert_eq!(Pattern::new("Projects/Alpha").probe_dir(), "Projects");
    assert_eq!(Pattern::new("*.pdf").probe_dir(), "");
    assert_eq!(Pattern::new("*/old/**").probe_dir(), "");
}
```

- [ ] **Step 2: Run** `cargo test glob::` — Expected: compile error (module missing).
- [ ] **Step 3: Implement `src/util/glob.rs`.** Store `Vec<Seg>` where `Seg` is `DoubleStar` or `Glob(String)`; match segments recursively (`DoubleStar` tries consuming 0..=n segments); a segment glob handles `*`/`?` over `char`s. `matches` tries every prefix length `1..=n` of the path's segments. `could_match_below` walks the dir's segments against the pattern and returns true if the pattern is not exhausted when the dir is, or hits `DoubleStar`, or already matches the dir.
- [ ] **Step 4: Switch callers.** `walk_local_dir` and `list_remote_folder` take `&PatternSet` instead of `&[String]` (Task 2 replaces this with `PathFilter`); `SyncRoot::local_excludes` pushes one pattern `format!("/{rel}")` instead of `rel` and `rel/**`. `root_has_content_at` keeps its exact-name check for now.
- [ ] **Step 5: Run** `cargo test` — Expected: all pass (old `matches_exclude` tests are gone; their cases live in `matches_table`).
- [ ] **Step 6: Docs and changelog.** `docs/src/guide/configuration.md` gets a "Patterns" subsection with the semantics above and the examples `node_modules`, `**/node_modules/**`, `/build`, `*.tmp`; `config/boxyncd.example.toml` changes `".git/**", "node_modules/**"` to `".git", "node_modules"`. CHANGES.md `### Changed`: `exclude` patterns with a folder in front of `**` (such as `node_modules/**`) now match only at the top of the sync folder; use `node_modules` or `**/node_modules/**` to match at any depth. `*` no longer matches across `/`. CHANGES.md `### Fixed`: a `remote_trash_path` with more than one folder level (such as `.trash/sub`) was synced to Box; it is now excluded.
- [ ] **Step 7: Commit** `feat(sync)!: anchored segment-aware glob patterns`

### Task 2: `include` in config and one `PathFilter` for the full walks

**Files:**
- Modify: `src/config.rs`, `src/sync/mod.rs` (`dry_run`, `sync_root`, `walk_remote_tree`, `walk_local_tree`, `walk_local_dir`, `list_remote_folder`), `src/sync/reconciler.rs` (`is_alert_path` becomes `pub`)
- Create: `src/sync/filter.rs` (this task: `PathFilter` and `Side` only)
- Test: `src/config.rs`, `src/sync/filter.rs`, `src/sync/mod.rs` (`guard_tests`)

**Interfaces:**
- Consumes: `PatternSet` (Task 1).
- Produces:
  - `SyncRoot.include: Vec<String>` (serde default `vec!["*".into()]`), `SyncRoot.filter_file: Option<PathBuf>`.
  - `SyncRoot::validate(&self) -> anyhow::Result<()>` (called for every root in `load_config`): `filter_file` must be relative, non-empty, without `..` components.
  - `SyncRoot::filter_rel(&self) -> Option<String>` and `SyncRoot::report_rel(&self) -> Option<String>` (forward slashes; report name adds `-report` before the last extension of the file name).
  - `pub enum Side { Local, Remote }`; `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum Verdict { Sync, PassThrough, Skip }`; `pub struct PathFilter`; `PathFilter::new(root: &SyncRoot, side: Side) -> PathFilter`; `PathFilter::with_rules(self, rules: &FilterRules) -> PathFilter` (added in Task 5); `PathFilter::verdict(&self, path: &str, is_dir: bool) -> Verdict`; `PathFilter::allows(&self, path: &str, is_dir: bool) -> bool` (= `verdict != Skip`); `PathFilter::prune_pass_through(&self, local: &mut Vec<LocalEntry>, remote: &mut Vec<RemoteEntry>)`; `PathFilter::probe_dirs(&self) -> Vec<String>`.

`verdict`: `Skip` for control files (`reconciler::is_alert_path`, exact `filter_rel`, exact `report_rel`) and for anything an exclude pattern matches. A file is `Sync` if every include layer (config `include`, and later the file's `INC` set) `any_match`, else `Skip`. A folder is `Sync` if every include layer `any_match` (named folders sync even when empty); else `PassThrough` if every layer `any_match` or `any_could_match_below` (the folder only leads to possible matches); else `Skip`. With the default `include = ["*"]` and no filter file every folder is `Sync`, so today's behaviour is unchanged. `Side::Local` uses `root.local_excludes()`, `Side::Remote` uses `root.exclude`. `probe_dirs` = union of the include layers' `probe_dirs`, deduplicated, sorted.

`prune_pass_through` runs after both walks, before `reconcile`: a `PassThrough` folder stays in a tree only if some `Sync` entry of **either** tree lies below it. Looking at both trees keeps a folder that one side still needs from turning into a delete on the other side. A pass-through folder whose last synced file is gone drops out of both trees; its DB entry then gets `RemoveDbEntry` and the folder stays on both sides (nothing is deleted).

- [ ] **Step 1: Write failing tests**

```rust
// config.rs
#[test]
fn include_defaults_to_everything() {
    let r: SyncRoot = toml::from_str("local_path='/s'\nbox_folder_id='1'").unwrap();
    assert_eq!(r.include, vec!["*".to_string()]);
}
#[test]
fn filter_file_must_stay_below_root() {
    for bad in ["/etc/x", "../x", "a/../../x", ""] {
        let r: SyncRoot = toml::from_str(&format!("local_path='/s'\nbox_folder_id='1'\nfilter_file='{bad}'")).unwrap();
        assert!(r.validate().is_err(), "{bad}");
    }
}
#[test]
fn report_name_derivation() {
    let mk = |f: &str| toml::from_str::<SyncRoot>(&format!("local_path='/s'\nbox_folder_id='1'\nfilter_file='{f}'")).unwrap().report_rel();
    assert_eq!(mk("boxyncd-filter.txt").as_deref(), Some("boxyncd-filter-report.txt"));
    assert_eq!(mk("sub/f.txt").as_deref(), Some("sub/f-report.txt"));
    assert_eq!(mk("filter").as_deref(), Some("filter-report"));
    assert_eq!(mk(".boxyncd").as_deref(), Some(".boxyncd-report"));
}
// filter.rs
#[test]
fn include_then_exclude_and_container_folders() {
    let root = root_with(&["Projects/Alpha", "Projects/Beta/Drawings/**"], &["*/old/**"], Some("boxyncd-filter.txt"));
    let f = PathFilter::new(&root, Side::Local);
    assert_eq!(f.verdict("Projects", true), Verdict::PassThrough);
    assert!(!f.allows("Projects/readme.txt", false));
    assert!(f.allows("Projects/Alpha/a.pdf", false));
    assert!(!f.allows("Projects/old/x.pdf", false));   // excluded wins
    assert!(!f.allows("Other", true));
    assert!(!f.allows("boxyncd-filter.txt", false));
    assert!(!f.allows("boxyncd-filter-report.txt", false));
    assert!(!f.allows("Projects/Alpha/00-BOXYNCD-ALERT.txt", false));
}
```
```rust
#[test]
fn pass_through_folders_without_matches_are_pruned() {
    // include ["**/*.pdf"]; local: a, a/b, a/b/x.pdf, c, c/d, c/d/notes.txt; remote: e, e/f (empty)
    f.prune_pass_through(&mut local, &mut remote);
    assert_eq!(paths(&local), ["a", "a/b", "a/b/x.pdf"]);
    assert!(remote.is_empty());
}
#[test]
fn pass_through_folder_needed_by_other_side_is_kept() {
    // include ["**/*.pdf"]; local: a (empty folder); remote: a, a/x.pdf
    f.prune_pass_through(&mut local, &mut remote);
    assert_eq!(paths(&local), ["a"]);
    assert_eq!(paths(&remote), ["a", "a/x.pdf"]);
}
#[test]
fn named_folder_syncs_even_when_empty() {
    // include ["Projects/Alpha"]; local: Projects, Projects/Alpha (empty)
    assert_eq!(f.verdict("Projects", true), Verdict::PassThrough);
    assert_eq!(f.verdict("Projects/Alpha", true), Verdict::Sync);
    f.prune_pass_through(&mut local, &mut vec![]);
    assert_eq!(paths(&local), ["Projects", "Projects/Alpha"]);
}
#[test]
fn default_include_makes_every_folder_sync() {
    assert_eq!(PathFilter::new(&default_root(), Side::Local).verdict("x/y", true), Verdict::Sync);
}
```
plus `walk_skips_paths_outside_include` in `guard_tests`: root with `include = ["keep/**"]`, files `keep/a.txt`, `drop/b.txt`, `top.txt`; `engine.walk_local_tree(base, &PathFilter::new(..), &HashMap::new(), true)` returns exactly `keep` (dir) and `keep/a.txt`.

- [ ] **Step 2: Run** `cargo test` — Expected: compile errors for the new fields and types.
- [ ] **Step 3: Implement.** Walks take `&PathFilter` (remote walk shares it as `Arc<PathFilter>`, so `PathFilter: Clone + Send + Sync`); `walk_local_tree` and `walk_local_dir` gain a final `hash_unknown: bool` parameter: when false, a file without a cached SHA-1 gets `sha1: None` instead of being hashed (Task 8 uses it; all existing callers pass `true`). The walks check `filter.allows(relative, is_dir)` where they checked the exclude list; a `Skip` folder is not entered, a `PassThrough` folder is entered and listed. `sync_root` and `dry_run` call `prune_pass_through` between the walks and `reconcile`.
- [ ] **Step 4: Run** `cargo test` — Expected: PASS.
- [ ] **Step 5: Commit** `feat(config): include patterns per sync root`

### Task 3: Single-file paths obey the filter (existing defect)

**Files:**
- Modify: `src/sync/mod.rs` (`sync_local_change`, `sync_remote_change`)
- Test: `src/sync/mod.rs` (`guard_tests`)

**Interfaces:**
- Consumes: `PathFilter::new`, `Side`, `Verdict` (Task 2).
- Produces: `SyncEngine::ensure_remote_parents(&self, root_index: i64, relative_path: &str) -> Result<String>`: returns the Box ID of the parent folder of `relative_path`, creating each missing folder of the chain on Box from the top down (`create_folder`; when it fails with "already exists", find the folder by name with `list_folder_items` on the parent and use its ID) and recording each one as a `folder` entry in `sync_entries`. `resolve_parent_id` and `resolve_parent_id_from_db` call it where they give up today.

- [ ] **Step 1: Write the failing tests** (they fail today because the engine goes to Box and gets "Not authenticated")

```rust
#[tokio::test]
async fn targeted_local_change_skips_excluded_file() {
    // root with exclude = ["*.tmp"], one real file "keep.txt" (so the guard passes) and "x.tmp"
    let out = engine.sync_local_change(0, "x.tmp").await;
    assert!(out.is_ok(), "excluded file must not reach Box: {out:?}");
}
#[tokio::test]
async fn targeted_local_change_skips_file_in_excluded_folder() {
    // exclude = ["build"], file "build/deep/x.o"
    assert!(engine.sync_local_change(0, "build/deep/x.o").await.is_ok());
}
#[tokio::test]
async fn targeted_remote_change_skips_excluded_file() {
    let ev = RemoteEvent { event_type: "ITEM_UPLOAD".into(), box_id: Some("99".into()),
                           name: Some("x.tmp".into()), parent_id: Some(root_box_folder_id.clone()) };
    assert!(engine.sync_remote_change(0, &ev).await.is_ok());
}
```

```rust
#[tokio::test]
async fn targeted_pass_through_folder_event_does_nothing() {
    // include ["**/*.pdf"], local folder "a" with "a/notes.txt"; no Box call may happen
    assert!(engine.sync_local_change(0, "a").await.is_ok());
}
```

- [ ] **Step 2: Run** `cargo test targeted_` — Expected: FAIL with "Not authenticated".
- [ ] **Step 3: Implement.** After the path is known (and before any Box call), compute `is_dir` from the local `symlink_metadata`, else the DB entry type, else false, and return `Ok(SyncOutcome::default())` with a `debug!` unless `PathFilter::new(root, side).verdict(path, is_dir) == Verdict::Sync`. A pass-through folder thus syncs only through its files: an upload creates the missing chain with `ensure_remote_parents`, a download already creates local parents (`downloader.rs` `create_dir_all`), and the next full sync records local-only folder entries. Local uses `Side::Local`, remote `Side::Remote`. `ensure_remote_parents` needs Box, so it has no offline test; check that `resolve_parent_id` still returns the root folder ID for a top-level path without touching Box.
- [ ] **Step 4: Run** `cargo test` — Expected: PASS.
- [ ] **Step 5: Changelog and commit.** CHANGES.md `### Fixed`: a file matching `exclude` was still uploaded when it was saved while boxyncd was running, and downloaded when it changed on Box; such files now stay out of the sync in both cases. Commit `fix(sync): watcher and Box events respect exclude`.

### Task 4: No recursive folder deletes

**Files:**
- Modify: `src/box_api/folders.rs` (`delete_folder` loses its `recursive` parameter), `src/sync/reconciler.rs` (`reconcile` ordering), `src/sync/mod.rs` (`DeleteLocal` / `DeleteRemote` for folders)
- Test: `src/sync/reconciler.rs`, `src/sync/mod.rs` (`guard_tests`)

**Interfaces:**
- Produces:
  - `BoxClient::delete_folder(&self, folder_id: &str, etag: Option<&str>) -> Result<()>` (never `recursive=true`).
  - `pub(crate) enum DeleteFailure { NotEmpty, NotFound, Modified, Other }` and `pub(crate) fn classify_delete_error(e: &anyhow::Error) -> DeleteFailure` in `src/sync/mod.rs`: message (`{e:#}`) contains `folder_not_empty` → NotEmpty; `404` or `not_found` → NotFound; `etag mismatch` → Modified.
  - `SyncEngine::delete_local_dir(&self, root_index: i64, base_path: &Path, rel: &str) -> Result<()>` and `SyncEngine::delete_remote_dir(&self, root_index: i64, box_id: &str, etag: Option<&str>) -> Result<SyncOutcome>`.

Rules (decision 1): both helpers take the DB entries strictly below the folder (`rel/` prefix), deepest first, then the folder itself. Local file: delete (or `trash::move_to_trash` when `remote_trash_path` is set) only if its SHA-1 equals the entry's `local_sha1`; a changed file is kept and logged; a missing one just loses its DB entry. Local folder: `tokio::fs::remove_dir`; "directory not empty" keeps folder and DB entry and logs `info!("folder kept: it holds files boxyncd does not sync")`. Box file: `delete_file(box_id, entry.remote_etag)`; Box folder: `delete_folder`; NotFound counts as deleted, NotEmpty and Modified keep the entry. `remove_dir_all` and `recursive=true` disappear from `src/sync/mod.rs` and `box_api`.

- [ ] **Step 1: Write failing tests**

```rust
// reconciler.rs
#[test]
fn deletes_come_after_other_actions_and_deepest_first() {
    // DB tracks d, d/e, d/e/b.txt, d/a.txt, all on Box; local has none of them; plus new local file n.txt
    let actions = reconcile(&[local_file("n.txt", "1")], &remote, &db);
    let pos = |id: &str| actions.iter().position(|a| matches!(a, SyncAction::DeleteRemote { box_id, .. } if box_id == id)).unwrap();
    assert!(matches!(actions[0], SyncAction::Upload { .. }));
    assert!(pos("b") < pos("e") && pos("e") < pos("d") && pos("a") < pos("d"));
}
// mod.rs
#[test]
fn delete_errors_are_classified() {
    assert_eq!(classify_delete_error(&anyhow::anyhow!("Box API error (400 Bad Request): {\"code\":\"folder_not_empty\"}")), DeleteFailure::NotEmpty);
    assert_eq!(classify_delete_error(&anyhow::anyhow!("Box API error (404 Not Found): x")), DeleteFailure::NotFound);
    assert_eq!(classify_delete_error(&anyhow::anyhow!("Folder 1 was modified (etag mismatch)")), DeleteFailure::Modified);
}
#[tokio::test]
async fn local_folder_delete_keeps_untracked_content() {
    // DB tracks "d" (folder) and "d/t.txt" (sha1 of its content); disk also has "d/x.tmp" (untracked)
    engine.delete_local_dir(0, base, "d").await.unwrap();
    assert!(!base.join("d/t.txt").exists());
    assert!(base.join("d/x.tmp").exists());
    assert!(state::get_by_path(&pool, 0, "d").await.unwrap().is_some());
    assert!(state::get_by_path(&pool, 0, "d/t.txt").await.unwrap().is_none());
}
#[tokio::test]
async fn local_folder_delete_keeps_changed_file() {
    // DB local_sha1 for d/t.txt differs from the file on disk
    engine.delete_local_dir(0, base, "d").await.unwrap();
    assert!(base.join("d/t.txt").exists());
}
#[tokio::test]
async fn local_folder_delete_removes_emptied_folder() { /* only d and d/t.txt: both gone, both DB rows gone */ }
```

- [ ] **Step 2: Run** `cargo test` — Expected: compile errors, then the ordering test fails (folder comes first today).
- [ ] **Step 3: Implement.** `reconcile` keeps its breadth-first order for everything except `DeleteLocal`/`DeleteRemote`, which it appends after the rest, sorted by path depth descending (keep the path next to each action while sorting). `execute_action` routes folder deletes to the helpers; file deletes stay as they are.
- [ ] **Step 4: Run** `cargo test` — Expected: PASS. Then `rg -n "remove_dir_all|recursive" src/sync/mod.rs src/box_api` — Expected: no hit.
- [ ] **Step 5: Changelog and commit.** CHANGES.md `### Changed`: when a folder is deleted on one side, boxyncd now deletes only the files it synced in that folder and removes the folder only when it is empty. Files that boxyncd does not sync (for example excluded files) and files changed since the last sync stay; before, the whole folder was deleted with everything in it. Commit `fix(sync): never delete folders recursively`.

### Task 5: Filter file format, key, templates and confirmation rules (pure)

**Files:**
- Modify: `src/sync/filter.rs`, `Cargo.toml` (`sha2 = "0.11"`)
- Test: `src/sync/filter.rs`

**Interfaces:**
- Produces:
  - `pub enum Rule { Inc(String), Exc(String) }`; `pub struct FilterRules { pub rules: Vec<Rule> }` with `fn normalized(&self) -> String` (`"INC <v>"`/`"EXC <v>"` lines in file order, joined by `\n`) and `fn from_normalized(s: &str) -> FilterRules`.
  - `pub struct LineError { pub line: usize, pub message: String }`; `pub struct ParsedFilter { pub rules: FilterRules, pub cnf: Option<String>, pub errors: Vec<LineError> }`.
  - `pub fn decode_filter_bytes(bytes: &[u8], charset: LegacyCharset) -> Result<String, LineError>`; `pub fn parse_filter(text: &str) -> ParsedFilter`.
  - `pub fn rules_key(local_path: &Path, rules: &FilterRules) -> String` = first 8 lowercase hex of SHA-256 over `local_path.display()`, `\n`, `rules.normalized()`.
  - `pub fn template_text(local_path: &Path) -> String`; `pub fn confirmed_file_text(local_path: &Path, rules: &FilterRules, key: &str) -> String`.
  - `pub struct ReportedKey { pub key: String, pub written_at: DateTime<Utc>, pub source_cnf: Option<String> }`; `pub enum Activation { Activate, NotConfirmed, Stale, Errors }`; `pub fn decide_activation(parsed: &ParsedFilter, key: &str, last: Option<&ReportedKey>, now: DateTime<Utc>) -> Activation`.
  - `PathFilter::with_rules(self, rules: &FilterRules) -> PathFilter` adds the `INC` set as a second include layer and `EXC` patterns to the excludes.

Parsing (spec "Filter file format"): BOM stripped; `FF FE`/`FE FF` start → `Err(LineError { line: 1, message: "file is UTF-16; save it as UTF-8" })`; valid UTF-8 kept, else decoded with `charset`. Lines split on `\n`, trimmed (removes `\r`). Keyword case-insensitive, followed by whitespace and a non-empty value. In `INC`/`EXC` values `\` becomes `/`. `CNF` value is lower-cased. Second `CNF` → error "more than one CNF line". Unknown keyword or missing value → error naming the line text. `decide_activation`, in this order: errors → `Errors`; no `cnf` or `cnf != key` → `NotConfirmed`; `last` missing or `last.key != key` → `NotConfirmed`; `last.source_cnf == Some(key)` (the CNF line was already there when the report was built) → `NotConfirmed`; `now - written_at > 7 days` → `Stale`; else `Activate`. The template has the explanation comments, a commented example (`# INC Projects/Alpha`), and no `INC` line.

- [ ] **Step 1: Write failing tests**

```rust
#[test] fn parses_rules_comments_and_case() {
    let p = parse_filter("# c\n\ninc Projects/Alpha\r\nEXC */old/**\nCnf 7F3A9C21\n");
    assert!(p.errors.is_empty());
    assert_eq!(p.rules.normalized(), "INC Projects/Alpha\nEXC */old/**");
    assert_eq!(p.cnf.as_deref(), Some("7f3a9c21"));
}
#[test] fn pattern_may_hold_spaces_and_backslashes() {
    assert_eq!(parse_filter("INC  My Docs\\Alpha ").rules.normalized(), "INC My Docs/Alpha");
}
#[test] fn bad_lines_are_reported_with_numbers() {
    let p = parse_filter("INC a\nFOO b\nINC\nCNF 1\nCNF 2\n");
    let lines: Vec<usize> = p.errors.iter().map(|e| e.line).collect();
    assert_eq!(lines, vec![2, 3, 5]);
}
#[test] fn decode_handles_bom_latin1_and_utf16() {
    assert_eq!(decode_filter_bytes(b"\xEF\xBB\xBFINC a", LegacyCharset::Latin1).unwrap(), "INC a");
    assert_eq!(decode_filter_bytes(b"INC M\xfcller", LegacyCharset::Latin1).unwrap(), "INC Müller");
    assert!(decode_filter_bytes(b"\xFF\xFEI\0", LegacyCharset::Latin1).unwrap_err().message.contains("UTF-16"));
}
#[test] fn key_ignores_layout_and_depends_on_root() {
    let a = parse_filter("INC x\n# note\nCNF 00000000\n").rules;
    let b = parse_filter("\r\ninc   x  \r\n").rules;
    let k = rules_key(Path::new("/s"), &a);
    assert_eq!(k, rules_key(Path::new("/s"), &b));
    assert_ne!(k, rules_key(Path::new("/t"), &a));
    assert!(k.len() == 8 && k.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
}
#[test] fn template_includes_nothing() {
    let p = parse_filter(&template_text(Path::new("/s")));
    assert!(p.errors.is_empty() && p.rules.rules.is_empty() && p.cnf.is_none());
}
#[test] fn confirmed_text_round_trips() {
    let r = parse_filter("INC a\nEXC b").rules;
    let p = parse_filter(&confirmed_file_text(Path::new("/s"), &r, "0123abcd"));
    assert_eq!(p.rules.normalized(), r.normalized());
    assert_eq!(p.cnf.as_deref(), Some("0123abcd"));
}
#[test] fn activation_rules() {
    // key K for rules "INC a"; now = T
    // cnf K, last {K, T-1h, source_cnf None}     -> Activate
    // cnf K, last {K, T-1h, source_cnf Some(K)}  -> NotConfirmed
    // cnf K, last {other, ...}                   -> NotConfirmed
    // cnf K, last None                           -> NotConfirmed
    // cnf K, last {K, T-8d, None}                -> Stale
    // cnf other                                  -> NotConfirmed
    // errors present                             -> Errors
}
#[test] fn file_rules_narrow_config_rules() {
    // config include ["*"], exclude ["*.tmp"]; file rules "INC Projects/Alpha\nEXC **/old/**"
    // allows: Projects/Alpha/a.pdf; denies: Other/a.pdf, Projects/Alpha/x.tmp, Projects/Alpha/old/a.pdf
}
```

- [ ] **Step 2: Run** `cargo test filter::` — Expected: compile errors.
- [ ] **Step 3: Implement** the functions above.
- [ ] **Step 4: Run** `cargo test` — Expected: PASS.
- [ ] **Step 5: Commit** `feat(sync): filter file parser, key and confirmation rules`

### Task 6: Filter state table

**Files:**
- Create: `migrations/20261211000000_add_sync_filter_state.sql`
- Modify: `src/sync/state.rs`
- Test: `src/sync/state.rs`

**Interfaces:**
- Produces (all `pub async fn` taking `pool: &SqlitePool, root_index: i64` first):
  - Table `sync_filter_state(sync_root_index INTEGER PRIMARY KEY, local_path TEXT NOT NULL, filter_file TEXT NOT NULL, confirmed_rules TEXT, confirmed_key TEXT, confirmed_at TEXT, reported_key TEXT, reported_at TEXT, reported_source_cnf TEXT, source_sha256 TEXT)`.
  - `pub struct FilterState` with one field per column (`Option<String>` for the nullable ones).
  - `get_filter_state(..) -> Result<Option<FilterState>>`.
  - `bind_filter_state(.., local_path: &str, filter_file: &str) -> Result<FilterState>`: inserts a fresh row, or, if the stored `local_path`/`filter_file` differ, resets every other column to NULL (root is Waiting again).
  - `drop_filter_state(..) -> Result<()>`.
  - `confirm_filter(.., rules: &str, key: &str, at: &str) -> Result<()>`.
  - `record_report(.., key: Option<&str>, source_cnf: Option<&str>, source_sha256: &str, at: &str) -> Result<()>`.
  - `delete_entries_by_id(.., ids: &[i64]) -> Result<u64>`.

- [ ] **Step 1: Write failing tests** (`test_pool` exists in `state.rs`): `bind_creates_waiting_row` (all optional fields None); `rebind_same_paths_keeps_confirmation`; `rebind_other_filter_file_resets` (after `confirm_filter`, binding with a different `filter_file` gives `confirmed_rules == None` and `source_sha256 == None`); `record_report_round_trip`; `drop_removes_row`.
- [ ] **Step 2: Run** `cargo test state::` — Expected: compile errors.
- [ ] **Step 3: Implement** the migration and functions (style of `suspend`/`clear_suspension`).
- [ ] **Step 4: Run** `cargo test` — Expected: PASS.
- [ ] **Step 5: Commit** `feat(db): table for confirmed filter rules`

### Task 7: Waiting and Active roots in the engine

**Files:**
- Modify: `src/sync/mod.rs` (`dry_run`, `sync_root`, `sync_local_change`, `sync_remote_change`, `root_has_content`, `root_has_content_at`, `resume_root*` callers)
- Test: `src/sync/mod.rs` (`guard_tests`)

**Interfaces:**
- Consumes: `FilterState` API (Task 6), `PathFilter::with_rules`, `FilterRules::from_normalized` (Task 5).
- Produces:
  - `pub(crate) enum RootFilter { Waiting, Ready(PathFilter) }`.
  - `SyncEngine::root_filter(&self, root_index: i64, side: Side) -> Result<RootFilter>`: no `filter_file` → `Ready(PathFilter::new)`; with `filter_file`: `Ready(new(..).with_rules(confirmed))` only if a state row exists whose `local_path`/`filter_file` equal the config and `confirmed_rules` is set; otherwise `Waiting`. Read-only (safe for `dry_run` on a read-only pool).
  - `root_has_content_at(base_path: &Path, filter: &PathFilter) -> bool`: for each `filter.probe_dirs()` folder, read it shallowly; true on the first child `c` with `filter.allows(dir/c, is_dir)`. A pass-through folder counts: the probe asks "is the shared folder there", not "is there a file to sync", so a mounted root whose PDFs are all in subfolders is not suspended.

Behaviour: `Waiting` makes `sync_root` return `Ok(SyncOutcome::default())` with an `info!` naming the filter file, before the vanished-root guard and before `create_dir_all`; `sync_local_change` and `sync_remote_change` return early the same way (`debug!`); `dry_run` returns `Ok(vec![])` for that root. Task 3's `PathFilter::new` calls become `root_filter`.

- [ ] **Step 1: Write failing tests**: `waiting_root_syncs_nothing` (root with `filter_file`, no state row, local file present, DB entry present; `sync_root` → Ok, no suspension row, `sync_local_change` → Ok without Box); `waiting_root_is_never_suspended` (empty folder, 5 DB entries, `sync_root` → `state::is_suspended` false); `probe_finds_content_below_include` (include `["Projects/Beta/Drawings/**"]`, only file `Projects/Beta/Drawings/a.dwg` → true; same tree with an empty `Projects` → false); `probe_counts_pass_through_folder` (include `["**/*.pdf"]`, root holds only folder `a` with `a/x.pdf` → true); `stale_binding_is_waiting` (state row confirmed for another `filter_file` → `Waiting`).
- [ ] **Step 2: Run** `cargo test guard_tests` — Expected: FAIL.
- [ ] **Step 3: Implement.** Update existing `root_has_content_at` tests to pass `PathFilter::new(&root, Side::Local)` built from a default root; their expectations stay.
- [ ] **Step 4: Run** `cargo test` — Expected: PASS.
- [ ] **Step 5: Commit** `feat(sync): roots with a filter file wait for confirmation`

### Task 8: Report data and text (pure)

**Files:**
- Create: `src/sync/filter_report.rs`
- Test: `src/sync/filter_report.rs`

**Interfaces:**
- Consumes: `LocalEntry`, `RemoteEntry` (`reconciler`), `SyncEntry`, `PathFilter`, `LineError`.
- Produces:
  - `#[derive(Default, Clone, Copy, PartialEq, Debug)] pub struct Counts { pub files: u64, pub bytes: u64 }`.
  - `pub struct ReportData { pub total, identical, upload, download, differ, delete_on_box, delete_locally, stops_syncing: Counts, pub per_top: BTreeMap<String, Counts>, pub paths: Vec<String>, pub box_reachable: bool }`.
  - `pub fn classify(local: &[LocalEntry], remote: Option<&[RemoteEntry]>, db: &[SyncEntry], candidate: &PathFilter) -> ReportData`.
  - `pub enum ReportStatus { Active, NotActive, Errors }`; `pub struct ReportInput<'a> { pub status: ReportStatus, pub generated_at: DateTime<Utc>, pub root: &'a Path, pub filter_rel: &'a str, pub data: Option<&'a ReportData>, pub rules: &'a FilterRules, pub errors: &'a [LineError], pub key: Option<&'a str>, pub cnf_was_present: bool, pub stale: bool }`; `pub fn render(input: &ReportInput) -> String`; `pub fn human_bytes(n: u64) -> String`.

Classification (files only; folders ignored; `local` and `remote` are already walked with `candidate`): for each file path in local ∪ remote: both sides and a DB entry and `local.sha1` is Some → three-way like `reconcile_three_way` (neither changed → identical, local only → upload, remote only → download, both → differ, equal SHA-1 → identical); both sides otherwise → identical if `local.sha1 == remote.sha1` (when Some) or sizes equal (when None), else differ; local only → DB entry ? `delete_locally` : `upload`; remote only → DB entry ? `delete_on_box` : `download`. Bytes: local size, except `download` and `delete_on_box` use remote size. `total` = identical + upload + download + differ; `per_top` and `paths` (sorted) cover the same files; top folder = first segment, `"(top level)"` for files in the root. `stops_syncing` = DB file entries with `!candidate.allows(path, false)`, bytes from `local_size`. `remote == None` → every local file counts in `total`/`per_top`/`paths`, the split stays zero, `box_reachable = false`.

Text order (spec "Report", items 1-6). Exact strings tests rely on: first line `STATUS: ACTIVE`, `STATUS: NOT ACTIVE (waiting for confirmation)` or `STATUS: ERRORS`; a line `Box could not be reached: the numbers show the local side only.` when `!box_reachable`; the path list ends with `... and N more paths not listed` past 2000; the last block shows `CNF <key>` when a key exists and the status is not Active; with `cnf_was_present` it says to delete the CNF line, save, wait for the new report, then add it again; with `stale` it says the old key expired after 7 days. `human_bytes`: binary units with one decimal plus exact bytes, e.g. `1.5 GiB (1610612736 bytes)`, `512 B (512 bytes)`.

- [ ] **Step 1: Write failing tests**: `classify_splits_by_action` (one fixture per branch above, asserting each `Counts`); `classify_without_box_counts_local_only`; `classify_counts_stops_syncing`; `render_puts_amount_before_rules` (index of "will be synced" < index of the first rule line); `render_caps_path_list` (2001 paths → contains `... and 1 more paths not listed`); `render_shows_cnf_line_only_when_not_active`; `render_errors_has_no_key`; `human_bytes_examples`.
- [ ] **Step 2: Run** `cargo test filter_report` — Expected: compile errors.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test` — Expected: PASS.
- [ ] **Step 5: Commit** `feat(sync): filter report data and text`

### Task 9: Process a filter file (engine glue)

**Files:**
- Create: `src/sync/filter_flow.rs` (`impl SyncEngine` block plus helpers)
- Modify: `src/sync/mod.rs` (`mod filter_flow; pub mod filter; mod filter_report;`)
- Test: `src/sync/filter_flow.rs` (reuse `guard_tests::offline_engine_with` and `mem_pool`; make them `pub(crate)`)

**Interfaces:**
- Consumes: Tasks 5-8.
- Produces:
  - `pub struct FilterOutcome { pub activated: bool }`.
  - `SyncEngine::prepare_filters(&self) -> Result<()>`: for each root, `drop_filter_state` if `filter_file` is unset, else `bind_filter_state` and `ensure_filter_file`.
  - `SyncEngine::process_filter_file(&self, root_index: i64) -> Result<FilterOutcome>`.
  - `fn adopt_owner(path: &Path, from_dir: &Path)`: `std::os::unix::fs::chown` to `from_dir`'s uid/gid; failure → `warn!`, never an error.

`ensure_filter_file`: root folder missing → do nothing; filter file missing → create missing parent folders below the root (each one `adopt_owner` from its parent), write `confirmed_file_text` if rules are confirmed, else `template_text`, `adopt_owner` from its folder.

`process_filter_file` steps: (1) no `filter_file` → `activated: false`; (2) `ensure_filter_file`; read bytes; a read error (folder, permission) → `error!` and `Ok(activated: false)`, state untouched; (3) SHA-256 of the bytes equals `source_sha256` and the report file exists → `Ok(activated: false)`; (4) decode, parse, `rules_key`; (5) `decide_activation` against `reported_*`; on `Activate`: `confirm_filter`, then `delete_entries_by_id` for DB entries the new `root_filter` does not allow (nothing on disk or Box is touched), `activated: true`; (6) status: Errors if errors, Active if `confirmed_key == key` and `cnf == key`, else NotActive; (7) unless Errors: local walk with `hash_unknown = false` and Box walk, both with the candidate filter (config rules plus the file's rules); a Box error → `remote = None`; `classify`; (8) write the report (`adopt_owner` from the filter file's folder), then `record_report(key unless Errors, parsed.cnf, sha, now)`.

- [ ] **Step 1: Write failing tests** (offline engine; Box unreachable is the normal case here):
  - `template_written_and_report_says_nothing_synced`: root with `filter_file`, files `a.txt`; `prepare_filters` then `process_filter_file` → filter file parses with no rules, report starts `STATUS: NOT ACTIVE`, contains "Box could not be reached", `total` line shows 0 files.
  - `confirm_after_report_activates`: write `INC a.txt`; process → NotActive report with key K; append `CNF K`; process → `activated == true`, `root_filter` is `Ready`, report starts `STATUS: ACTIVE`.
  - `cnf_written_with_rules_does_not_activate`: write `INC a.txt\nCNF <rules_key of it>` before any report → not activated; report tells to delete and re-add the CNF line.
  - `broken_edit_keeps_confirmed_rules`: after activation write `INC a.txt\nBOGUS` → `STATUS: ERRORS`, `root_filter` still `Ready` with the old rules.
  - `activation_drops_entries_outside`: DB entry `b.txt` before confirming `INC a.txt` → entry gone, file `b.txt` still on disk.
  - `unchanged_file_does_nothing`: second `process_filter_file` without edits → report file mtime unchanged.
  - `deleted_filter_file_is_recreated_with_cnf`: after activation delete the file; process → file holds the confirmed rules and `CNF K`; still Active.
  - `filter_path_is_a_folder`: `filter_file` points at an existing folder → `Ok(activated: false)`, no state change, no report file.
- [ ] **Step 2: Run** `cargo test filter_flow` — Expected: compile errors.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test` — Expected: PASS.
- [ ] **Step 5: Commit** `feat(sync): build reports and confirm filter files`

### Task 10: Main loop wiring, status, sync-now

**Files:**
- Modify: `src/main.rs` (`check_local_change`, the `Command::Start` loop, `Command::SyncNow`, `print_status`), `src/sync/filter_flow.rs` (scheduler)
- Test: `src/sync/filter_flow.rs`, `src/main.rs` (unit test for `check_local_change` classification)

**Interfaces:**
- Consumes: `prepare_filters`, `process_filter_file`, `FilterOutcome` (Task 9); `SyncEngine::sync_one_root` (exists).
- Produces:
  - `pub const FILTER_QUIET: Duration = Duration::from_secs(10)`.
  - `pub struct FilterScheduler` with `new()`, `mark(&mut self, root: usize, now: Instant)`, `due(&mut self, now: Instant) -> Vec<usize>` (roots marked at least `FILTER_QUIET` ago and not running; moves them to running), `finished(&mut self, root: usize)`.
  - `enum LocalChangeKind { Ignore, FilterFile, Path(String) }` returned by `check_local_change`: report and alert file → `Ignore`; the root's filter file → `FilterFile`; otherwise as today.

Loop: call `engine.prepare_filters()` before the initial `run_full_sync` (so templates exist), then `mark(root, now - FILTER_QUIET)` for every root with `filter_file`; same marking on every periodic full-sync tick. A 1-second `interval` branch spawns `process_filter_file` for each `due` root on a cloned `Arc<SyncEngine>` and sends `(root, result)` into an `mpsc::unbounded_channel`; the receiving branch calls `finished`, logs errors, and on `activated` runs `engine.sync_one_root(root)` with the usual remote-echo suppression. `SyncNow`: `prepare_filters` then `process_filter_file` for each filter root, then `run_full_sync`. `print_status`: one line per root with `filter_file`: `filter: ACTIVE (key 7f3a9c21, confirmed <time>)` or `filter: WAITING for confirmation in <path>`.

- [ ] **Step 1: Write failing tests**: `scheduler_waits_for_quiet` (marked at t → not due at t+9 s, due at t+10 s); `scheduler_runs_one_at_a_time` (due → mark again while running → not due → `finished` → due after quiet); `filter_file_event_is_classified` (`check_local_change` on the filter file path → `FilterFile`, on the report → `Ignore`).
- [ ] **Step 2: Run** `cargo test scheduler` — Expected: compile errors.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test` and `cargo clippy --all-targets -- -D warnings` — Expected: PASS, no warnings.
- [ ] **Step 5: Manual check** in a scratch folder under `/scratch/oetiker/claude-tmp/`: config with one root, `filter_file = "boxyncd-filter.txt"`, `full_sync_interval_secs = 3600`; `cargo run -- -c <cfg> start` (with a valid token if one is at hand, else expect Box errors in the log); edit the filter file, wait 10 s, read the report; add the `CNF` line, wait, see `STATUS: ACTIVE`. Stop the process you started by its PID.
- [ ] **Step 6: Commit** `feat: schedule filter reports and sync on confirmation`

### Task 11: Documentation and changelog

**Files:**
- Modify: `docs/src/guide/configuration.md`, `docs/src/guide/usage.md`, `config/boxyncd.example.toml`, `CHANGES.md`

- [ ] **Step 1:** `configuration.md`: `include` (default `["*"]`, include first then exclude) and `filter_file` (relative below `local_path`, report name, root syncs nothing until confirmed, `config.toml` rules are the outer limit, removing `filter_file` from the config makes the root sync by `config.toml` alone with no report — decision 6 warning).
- [ ] **Step 2:** `usage.md`: "Letting share users choose what syncs": the filter file format, the report, the CNF step, the 7-day expiry, what "stops syncing" means (nothing is deleted).
- [ ] **Step 3:** Example config: commented `include` and `filter_file` lines.
- [ ] **Step 4:** CHANGES.md `### New`: (a) `include` patterns per `[[sync]]` root, default `["*"]`; (b) `filter_file`: a file in the shared folder where its users list what syncs, a report next to it shows how much data that is, and nothing changes until the key from the report is added as a `CNF` line; (c) `boxyncd status` shows whether the filter of a root is active or waiting.
- [ ] **Step 5:** `mdbook build docs` if mdbook is installed (else skip and say so); `cargo test`.
- [ ] **Step 6: Commit** `docs: include patterns and the sync filter file`
