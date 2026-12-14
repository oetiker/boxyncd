# Sync filter file: design

Date: 2026-12-11
Branch: `feat/sync-filter-file` (stacked on `feat/latin1-names-alert-mounts`)

## Intent

A sync root such as `/share/sales/projects` on an illumos file server is a Samba share.
The person who decides which parts of it go to Box often has only Samba
access: they cannot read `config.toml`, the service log or `boxyncd status`.
They need a way to choose what is synced, and to see what their choice will
do, before anything moves.

The design gives them two files inside the share: a filter file they edit,
and a report boxyncd writes next to it. The report says what will be synced
and how much data that is. At its bottom is a key. Adding the key to the
filter file is the person's confirmation that they want exactly what the
report shows. Only then does the filter take effect.

The motivating case: a huge project folder where only a few subfolders
should go to Box. Nothing may be synced before the person has seen the
report and confirmed it.

## Goals

- `include` patterns per `[[sync]]` root in `config.toml`, default `["*"]`
  (everything). A path is synced if it matches an include pattern and no
  exclude pattern (include first, then exclude).
- A per-root `filter_file` setting naming a file below the root. When set:
  - boxyncd creates a template there if it is missing, owned by the user and
    group of the folder it sits in;
  - boxyncd writes a report file next to it whenever the filter file changes;
  - the root syncs nothing until a filter is confirmed with its key.
- The report leads with the amount of data (files and bytes) that will be
  synced, split by what will happen to it.
- Filters hold for every sync path, including the single-file fast path
  (see "Existing defect" below).

## Non-goals

- No deletions on Box or locally because of a filter change. A path that
  leaves the filter stops syncing; both copies stay where they are. This is
  the current behaviour for `exclude` and is kept.
- No admin approval step. The person editing the filter file confirms it;
  the admin's control is the `config.toml` rules, which the filter file
  cannot widen.
- No web UI, no mail notification.

## Anti-goals

- A filter edit that takes effect before its report was written and its key
  added. That would send data to Box nobody has looked at.
- A half-edited or broken filter file changing what is synced.
- boxyncd syncing the filter file or the report to Box.

## Constraints

- Patterns use a new anchored, segment-aware matcher (see decision 2 below);
  the existing one in `src/util/path.rs` cannot express the examples here.
- Path keys are UTF-8 (legacy-charset names are decoded, see
  `general.legacy_filename_charset`). Patterns match against keys.
- Samba users edit with Windows tools: the filter file may have CRLF line
  ends, a UTF-8 BOM, or be Latin-1 encoded (decode as UTF-8, else with
  `general.legacy_filename_charset`).
- Some roots are large (tens of thousands of files). Building a report must
  not transfer file content and must not compute SHA-1 of files that are not
  already known.
- On that file server boxyncd runs as root; elsewhere it runs as a normal user (systemd
  user service). Setting owner and group may fail for a normal user when the
  folder belongs to someone else: log it and continue.

## Approaches considered

Format of the filter file:

- **A. Plain lines**, one rule per line: `INC <pattern>`, `EXC <pattern>`,
  `CNF <key>`, `#` comments. No quoting; one bad line gives one error with
  its line number. **Chosen by the user**, with these three keywords.
- **B. TOML** like `config.toml`. One syntax for everyone, but a single
  missing quote breaks the whole file, and Samba users do not know TOML.
- **C. Two files**, rules and key separate. One more file to explain for no
  gain.

How `config.toml` rules and the filter file combine (**decided by the
user**):

- **(a) chosen:** `config.toml` rules are the outer limit; the filter file
  can only narrow them.
- (b) rejected: the filter file replaces the `config.toml` lists.

What happens before the first confirmation (**decided by the user**):
nothing is synced for that root.

What happens to paths that leave the filter (**decided by the user**):
current behaviour, no deletes.

## Design

### Configuration (`config.toml`, per `[[sync]]`)

```toml
[[sync]]
local_path = "/share/sales/projects"
box_folder_id = "123"
include = ["*"]                       # new, default ["*"]
exclude = ["*.tmp"]
filter_file = "boxyncd-filter.txt"    # new, optional, relative to local_path
```

- `filter_file` must be a relative path that stays below `local_path` (no
  `..`, not absolute). Config loading rejects anything else.
- The report path is derived: same folder, file name with `-report` added
  before the extension (`boxyncd-filter.txt` ->
  `boxyncd-filter-report.txt`).
- The filter file, the report, and `00-BOXYNCD-ALERT.txt` are always
  excluded from sync, on both sides.

### Filter file format

```
# boxyncd sync filter for /share/sales/projects
# INC: a path is synced only if it matches one of these
# EXC: ... and none of these
# CNF: the key from the report, confirms what the report shows
INC Projects/Alpha
INC Projects/Beta/Drawings/**
EXC */old/**
CNF 7f3a9c21
```

- Lines are trimmed. Blank lines and lines starting with `#` are ignored.
- A line is a keyword, whitespace, and the rest of the line as its value
  (trimmed; a pattern may contain spaces). Keywords are accepted in any case
  (`inc`, `Inc`); the template and report write them in upper case.
- `INC` and `EXC` take one pattern each. Order does not matter.
- No `INC` line means nothing is included.
- `CNF` holds the key. At most one; a second one is an error.
- Any other line is an error, reported with its line number.
- A pattern that matches a directory includes or excludes everything below
  it (`INC Projects/Alpha` syncs the whole folder). Today an excluded
  directory already prunes its subtree; include gets the same rule.

### Key

- The key is the first 8 hex digits of the SHA-256 of the normalised rules:
  the `INC`/`EXC` lines, keyword upper-cased and value trimmed, in file order, joined with
  `\n`. Comments, blank lines, line ends, encoding do not affect it (nor the `CNF` line). New or changed files in the share do not affect it.
- The key confirms intent, it is not a secret.

### States of a root with `filter_file`

- **Waiting:** no confirmed rules yet. The root syncs nothing (no full sync,
  no targeted sync, no remote downloads). The vanished-root guard is not
  evaluated while waiting. Reports are written.
- **Active:** confirmed rules are stored in the database. Sync uses
  `config.toml` rules AND the confirmed rules.
- On a filter file change:
  - file parses and its `CNF` key equals the key of its rules -> store
    these rules as confirmed (state Active), write the report showing
    "ACTIVE".
  - file parses, key missing or different -> keep the previously confirmed
    rules (or stay Waiting), write the report with the new key and a
    "NOT ACTIVE: waiting for confirmation" status.
  - file has errors -> keep the previously confirmed rules, write a report
    listing the errors and no key.
- Filter file deleted: recreate it from the confirmed rules with their
  `CNF` line (or the template if Waiting). Nothing changes in sync.
- The confirmed rules live in a new table (per root: rules text, key,
  confirmed_at), not in the filter file, so a broken edit cannot change sync.

### Rules for confirmation (designer's calls after review)

- (Refined by decision 3 below.) A `CNF` key is accepted only if boxyncd
  wrote that key into a report for this root (the last reported key is
  stored per root). A filter file copied
  from elsewhere, or a `CNF` line written together with new rules in one
  edit, does not activate anything until a report with that key exists.
- Confirmed rules are tied to the root's `local_path` and `filter_file`. If
  either changes in `config.toml`, the stored rules are dropped and the root
  is Waiting again. If `filter_file` is removed from the config, the stored
  rules are dropped and the root syncs by the `config.toml` rules alone.
- Confirming rules removes the database entries of paths outside them (they
  stop syncing; nothing is deleted). The vanished-root guard then counts
  only entries inside the active filter, so narrowing the filter cannot
  suspend the root. Its content probe looks for any entry inside the filter,
  not only at the top level.
- Deletions that happened while the root was Waiting, or since the last
  sync, are real user deletions. The report lists them as their own line
  ("will be deleted on Box", "will be deleted locally", counts and bytes)
  so the person sees them before confirming.

### Template

Written when `filter_file` is set and the file is missing (at start-up and
when a change shows it was removed). It contains comments explaining the
format and the confirmation step, a commented-out example, and no
`INC` line, so its report says that nothing will be synced. Missing
parent folders below the root are created. If the root folder itself does
not exist, nothing is created (same rule as for the alert file). New files
and folders get the user and group of the folder they are created in.

### Report

Written as UTF-8 next to the filter file, same owner and group as the
filter file. Regenerated when the filter file changes (local watcher event
or a changed content hash seen at start-up or at the full sync), never on
other changes. Content, in this order:

1. Status line: ACTIVE, NOT ACTIVE (waiting for confirmation), or ERRORS.
   Time of the report. The root path.
2. **Amount of data**, as file counts and sizes (human-readable and bytes),
   computed for the rules in the file (not the active ones):
   - total that will be synced;
   - of that: already identical on both sides; will be uploaded; will be
     downloaded; differ on both sides (conflict copies);
   - stops syncing compared to the currently active rules (stays on Box and
     locally, nothing is deleted).
3. Per top-level folder: files and bytes that will be synced.
4. The rules as boxyncd read them, and errors with line numbers.
5. List of paths that will be synced, capped at 2000 lines with a note on
   how many were left out.
6. At the bottom: what the key means and how to add it, for example
   `CNF 7f3a9c21`.

Data for the report comes from one local walk and one Box walk with the
combined filter, without transfers. Local sizes come from metadata; "already
identical" uses the database baseline (SHA-1 cached there) and otherwise
compares size only and counts the rest as "differ". If Box cannot be
reached, the report shows the local side only and says so.

### Applying filters everywhere

One filter check (config include/exclude, then confirmed file rules, then
the always-excluded control files) is used by:

- the local walk and the Box walk of a full sync;
- the single-file path for local changes (`sync_local_change` and the echo
  check in `main.rs`) and for Box events (`sync_remote_change`);
- `root_has_content` for the vanished-root guard.

### Existing defect fixed on the way

The single-file paths (`sync_local_change`, `sync_remote_change`) do not
check `exclude` today; only the full walks do. A save of an excluded file
seen by the watcher is very likely uploaded, and a Box event for one
downloaded. Add a test that shows it, then route both through the filter
check.

## Decisions after the pushback review (2026-12-11, approved by the user)

1. **No recursive folder deletes, on any root.** When a folder is deleted on
   one side, boxyncd deletes the tracked entries inside it one by one,
   deepest first, and removes the folder only if it is then empty (Box
   `recursive=false`, local `remove_dir`; with `remote_trash_path`, move
   tracked entries, not the whole folder). Applies to full sync and to the
   single-file paths, and to roots without `filter_file` too (today an
   excluded subtree is wiped the same way). Parent folders that exist only
   to hold included paths are never deleted as a whole.
2. **New anchored, segment-aware matcher, for filter files and for
   `config.toml` `include`/`exclude` alike.** A pattern with `/` is
   anchored at the root; a pattern without `/` matches a name at any depth;
   `*` and `?` stay within one path segment; `**` matches zero or more
   segments. A path is matched if it or any of its parent folders matches.
   The examples in this document are tests. This changes what existing
   `exclude` patterns match (for example `node_modules/**` now matches only
   at the top; `**/node_modules/**` or `node_modules` match anywhere):
   needs a CHANGES entry under Changed and a docs update. It also fixes the
   trash path exclude for multi-segment `remote_trash_path` (for example
   `.trash/sub`), which never matched.
3. **When a confirmation counts.** A `CNF` key activates the filter only if
   (a) it equals the key of the last report boxyncd wrote for this root,
   (b) the `CNF` line was added after that report was written (it was not in
   the file the report was built from), and (c) the key hash includes the
   root's `local_path`. A report older than 7 days is stale: its key is not
   accepted and boxyncd writes a fresh report.
4. **Timing.** A confirmation triggers an immediate full sync of that root.
   Reports are built off the main event loop, at most one at a time per root,
   after the filter file has been quiet for 10 seconds.
5. **Single-file paths and guard probe.** The filter check covers parent
   folders (see 2). The vanished-root content probe must not walk the tree on
   every event: limit it to the literal leading folders of each `INC`
   pattern, or run the full check only in full syncs.
6. **Removing `filter_file` from `config.toml`** makes the root sync by the
   `config.toml` rules with no report. This is an admin action; the docs
   warn about it.

## Left to the builder

- Module layout (for example a `sync::filter` module for parsing, key and
  matching, and a `sync::filter_report` module).
- Pruning of directories during the walks: descend into a directory only if
  an include pattern could match below it, where that can be decided from
  the pattern's literal prefix; otherwise descend. Correctness first.
- Exact report wording and layout within the order above.
- How the watcher event for the filter file reaches the report builder.
- Migration number and table shape for the confirmed rules.
- Docs (`docs/src/guide/configuration.md`, `usage.md`), example config and
  `CHANGES.md` entries.
