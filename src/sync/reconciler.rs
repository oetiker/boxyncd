use std::collections::{BTreeMap, HashMap, HashSet};

use super::state::SyncEntry;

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
pub fn is_alert_path(path: &str) -> bool {
    path.rsplit('/').next() == Some(ALERT_FILENAME)
}

/// Snapshot of a locally-observed file or directory.
#[derive(Debug, Clone)]
pub struct LocalEntry {
    pub relative_path: String,
    pub is_dir: bool,
    /// SHA-1 hex digest (None for directories).
    pub sha1: Option<String>,
    pub size: u64,
    /// ISO 8601 mtime string.
    pub modified_at: String,
}

/// Snapshot of a remotely-observed file or directory from Box.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct RemoteEntry {
    pub relative_path: String,
    pub is_dir: bool,
    pub box_id: String,
    pub parent_id: String,
    pub sha1: Option<String>,
    pub etag: Option<String>,
    pub size: u64,
    pub modified_at: Option<String>,
}

/// An action the sync engine should execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncAction {
    /// Upload a new file to Box.
    Upload {
        relative_path: String,
        parent_id: String,
    },
    /// Upload a new version of an existing file.
    UploadVersion {
        relative_path: String,
        file_id: String,
        etag: Option<String>,
    },
    /// Download a file from Box to local disk.
    Download {
        relative_path: String,
        box_id: String,
    },
    /// Delete a local file/folder.
    DeleteLocal { relative_path: String },
    /// Delete a remote file/folder on Box.
    DeleteRemote {
        box_id: String,
        etag: Option<String>,
        is_dir: bool,
    },
    /// Create a directory locally.
    CreateLocalDir { relative_path: String },
    /// Create a directory on Box.
    CreateRemoteDir {
        relative_path: String,
        parent_id: String,
    },
    /// Both sides changed — create a conflicted copy.
    Conflict {
        relative_path: String,
        box_id: String,
    },
    /// Remove a DB entry that no longer exists on either side.
    RemoveDbEntry { entry_id: i64 },
    /// Record the current state to DB without any transfer (already in sync).
    RecordSynced { relative_path: String },
}

/// Run the three-way reconciliation algorithm.
///
/// Compares the current local tree, current remote tree, and the DB baseline
/// to produce a list of actions needed to bring both sides into sync.
pub fn reconcile(
    local_tree: &[LocalEntry],
    remote_tree: &[RemoteEntry],
    db_entries: &[SyncEntry],
) -> Vec<SyncAction> {
    let local_map: BTreeMap<&str, &LocalEntry> = local_tree
        .iter()
        .map(|e| (e.relative_path.as_str(), e))
        .collect();
    let remote_map: BTreeMap<&str, &RemoteEntry> = remote_tree
        .iter()
        .map(|e| (e.relative_path.as_str(), e))
        .collect();
    let db_map: BTreeMap<&str, &SyncEntry> = db_entries
        .iter()
        .map(|e| (e.relative_path.as_str(), e))
        .collect();

    // Collect all known paths
    let mut all_paths: HashSet<&str> = HashSet::new();
    all_paths.extend(local_map.keys());
    all_paths.extend(remote_map.keys());
    all_paths.extend(db_map.keys());

    // Sort paths for deterministic ordering: directories before files (breadth-first).
    let mut sorted_paths: Vec<&str> = all_paths.into_iter().collect();
    sorted_paths.sort_by(|a, b| {
        let a_depth = a.matches('/').count();
        let b_depth = b.matches('/').count();
        a_depth.cmp(&b_depth).then(a.cmp(b))
    });

    let mut actions = Vec::new();
    // Deletes run after everything else and deepest first, so a folder is
    // only removed after the entries inside it.
    let mut deletes: Vec<(&str, SyncAction)> = Vec::new();
    // Re-uploads of files deleted on Box run after the deletes: when their
    // folder was deleted on Box too, its delete drops the folder's DB entry
    // first, so the upload creates the folder anew instead of targeting the
    // deleted one. A new file in such a folder waits for the same reason.
    let mut reuploads: Vec<SyncAction> = Vec::new();
    // Paths deleted on Box (their DeleteLocal is queued). Parents sort
    // before their children, so a folder is in here before its files.
    let mut deleted_on_box: HashSet<&str> = HashSet::new();

    for path in sorted_paths {
        if is_alert_path(path) {
            continue;
        }
        let local = local_map.get(path).copied();
        let remote = remote_map.get(path).copied();
        let db = db_map.get(path).copied();

        match reconcile_entry(path, local, remote, db) {
            Some(a @ (SyncAction::DeleteLocal { .. } | SyncAction::DeleteRemote { .. })) => {
                if matches!(a, SyncAction::DeleteLocal { .. }) {
                    deleted_on_box.insert(path);
                }
                deletes.push((path, a));
            }
            Some(a @ SyncAction::Upload { .. })
                if db.is_some() || in_folder_of(path, &deleted_on_box) =>
            {
                reuploads.push(a)
            }
            Some(a) => actions.push(a),
            None => {}
        }
    }

    // Stable sort: equal depths keep their path order.
    deletes.sort_by_key(|(path, _)| std::cmp::Reverse(path.matches('/').count()));
    actions.extend(deletes.into_iter().map(|(_, a)| a));
    actions.extend(reuploads);
    actions
}

/// Whether an ancestor folder of `path` is in `folders`.
fn in_folder_of(path: &str, folders: &HashSet<&str>) -> bool {
    path.match_indices('/')
        .any(|(i, _)| folders.contains(&path[..i]))
}

/// Drop folders that exist on one side only, are not tracked, and hold only
/// files boxyncd does not sync. `local_unsynced` and `remote_unsynced` name
/// the folders in which the tree walk skipped something (an `exclude` match,
/// a symlink, a Box web link).
///
/// Such a folder is one boxyncd kept after it was deleted on the other side,
/// or one that never held anything to sync: creating it on the other side
/// would only make an empty folder there. A folder that is empty on its side
/// is still created, as is one that holds anything boxyncd syncs.
pub fn prune_unsynced_only_dirs(
    local: &mut Vec<LocalEntry>,
    remote: &mut Vec<RemoteEntry>,
    db: &[SyncEntry],
    local_unsynced: &HashSet<String>,
    remote_unsynced: &HashSet<String>,
) {
    let db_paths: HashSet<&str> = db.iter().map(|e| e.relative_path.as_str()).collect();
    let local_items: Vec<(&str, bool)> = local
        .iter()
        .map(|e| (e.relative_path.as_str(), e.is_dir))
        .collect();
    let remote_items: Vec<(&str, bool)> = remote
        .iter()
        .map(|e| (e.relative_path.as_str(), e.is_dir))
        .collect();
    let local_paths: HashSet<&str> = local_items.iter().map(|(p, _)| *p).collect();
    let remote_paths: HashSet<&str> = remote_items.iter().map(|(p, _)| *p).collect();
    let drop_local = unsynced_only_dirs(&local_items, &remote_paths, &db_paths, local_unsynced);
    let drop_remote = unsynced_only_dirs(&remote_items, &local_paths, &db_paths, remote_unsynced);
    for path in drop_local.iter().chain(&drop_remote) {
        tracing::debug!(path = %path, "folder not synced: it holds only files boxyncd does not sync");
    }
    local.retain(|e| !drop_local.contains(&e.relative_path));
    remote.retain(|e| !drop_remote.contains(&e.relative_path));
}

/// The one-sided, untracked folders of `items` whose subtree holds nothing
/// but folders and something the walk skipped.
fn unsynced_only_dirs(
    items: &[(&str, bool)],
    other_side: &HashSet<&str>,
    db: &HashSet<&str>,
    unsynced: &HashSet<String>,
) -> HashSet<String> {
    let mut children: HashMap<&str, Vec<(&str, bool)>> = HashMap::new();
    for &(path, is_dir) in items {
        if let Some((parent, _)) = path.rsplit_once('/') {
            children.entry(parent).or_default().push((path, is_dir));
        }
    }
    let mut dirs: Vec<&str> = items
        .iter()
        .filter(|(_, is_dir)| *is_dir)
        .map(|(p, _)| *p)
        .collect();
    // Deepest first, so a folder sees the verdict on its subfolders.
    dirs.sort_by_key(|p| std::cmp::Reverse(p.matches('/').count()));

    let mut dropped: HashSet<String> = HashSet::new();
    for dir in dirs {
        if other_side.contains(dir) || db.contains(dir) {
            continue;
        }
        let kids = children.get(dir).map(Vec::as_slice).unwrap_or_default();
        let keeps_something = kids
            .iter()
            .any(|(p, is_dir)| !is_dir || !dropped.contains(*p));
        if keeps_something || (kids.is_empty() && !unsynced.contains(dir)) {
            continue;
        }
        dropped.insert(dir.to_string());
    }
    dropped
}

/// Reconcile a single path across local, remote, and DB.
pub fn reconcile_entry(
    path: &str,
    local: Option<&LocalEntry>,
    remote: Option<&RemoteEntry>,
    db: Option<&SyncEntry>,
) -> Option<SyncAction> {
    match (local, remote, db) {
        // --- Exists in all three: check for changes ---
        (Some(l), Some(r), Some(d)) => reconcile_three_way(path, l, r, d),

        // --- Not in DB (initial sync or new on both sides) ---
        (Some(l), Some(r), None) => {
            // Both sides have it but DB doesn't know about it yet.
            if l.is_dir && r.is_dir {
                // Both are directories — just record.
                Some(SyncAction::RecordSynced {
                    relative_path: path.to_string(),
                })
            } else if !l.is_dir && !r.is_dir && l.sha1 == r.sha1 {
                // Same content — just record.
                Some(SyncAction::RecordSynced {
                    relative_path: path.to_string(),
                })
            } else {
                // Different content on both sides — conflict.
                Some(SyncAction::Conflict {
                    relative_path: path.to_string(),
                    box_id: r.box_id.clone(),
                })
            }
        }

        // --- Exists only locally (new local file) ---
        (Some(l), None, None) => {
            if l.is_dir {
                // Need to find the parent folder's Box ID.
                // The sync engine will resolve this using the DB.
                Some(SyncAction::CreateRemoteDir {
                    relative_path: path.to_string(),
                    parent_id: String::new(), // resolved by sync engine
                })
            } else {
                Some(SyncAction::Upload {
                    relative_path: path.to_string(),
                    parent_id: String::new(), // resolved by sync engine
                })
            }
        }

        // --- Exists only remotely (new remote file) ---
        (None, Some(r), None) => {
            if r.is_dir {
                Some(SyncAction::CreateLocalDir {
                    relative_path: path.to_string(),
                })
            } else {
                Some(SyncAction::Download {
                    relative_path: path.to_string(),
                    box_id: r.box_id.clone(),
                })
            }
        }

        // --- In DB but deleted locally ---
        (None, Some(r), Some(_d)) => {
            // Deleted locally, still on remote.
            // Check if remote changed since last sync.
            // For simplicity: if remote SHA1 changed, download (remote wins over local delete).
            // Otherwise, delete on remote.
            if !r.is_dir && r.sha1.as_deref() != _d.remote_sha1.as_deref() {
                // Remote was modified — remote wins, re-download.
                Some(SyncAction::Download {
                    relative_path: path.to_string(),
                    box_id: r.box_id.clone(),
                })
            } else {
                // Remote unchanged — propagate the delete.
                Some(SyncAction::DeleteRemote {
                    box_id: r.box_id.clone(),
                    etag: r.etag.clone(),
                    is_dir: r.is_dir,
                })
            }
        }

        // --- In DB but deleted remotely ---
        (Some(l), None, Some(d)) => {
            // Deleted remotely, still local.
            if !l.is_dir && l.sha1.as_deref() != d.local_sha1.as_deref() {
                // Local was modified — local wins, re-upload. The parent is
                // resolved when the upload runs: the Box folder recorded in
                // the DB may have been deleted along with the file.
                Some(SyncAction::Upload {
                    relative_path: path.to_string(),
                    parent_id: String::new(),
                })
            } else {
                // Local unchanged — propagate the delete.
                Some(SyncAction::DeleteLocal {
                    relative_path: path.to_string(),
                })
            }
        }

        // --- In DB but deleted on both sides ---
        (None, None, Some(d)) => Some(SyncAction::RemoveDbEntry { entry_id: d.id }),

        // --- No info at all (shouldn't happen) ---
        (None, None, None) => None,
    }
}

/// Three-way comparison: entry exists in local, remote, AND DB.
fn reconcile_three_way(
    path: &str,
    local: &LocalEntry,
    remote: &RemoteEntry,
    db: &SyncEntry,
) -> Option<SyncAction> {
    // Directories don't have content to compare — just ensure they exist.
    if local.is_dir && remote.is_dir {
        return None; // Both exist, nothing to do.
    }

    let local_changed = local.sha1.as_deref() != db.local_sha1.as_deref();
    let remote_changed = remote.sha1.as_deref() != db.remote_sha1.as_deref();

    match (local_changed, remote_changed) {
        // Neither changed — in sync.
        (false, false) => None,

        // Only local changed — upload.
        (true, false) => Some(SyncAction::UploadVersion {
            relative_path: path.to_string(),
            file_id: remote.box_id.clone(),
            etag: remote.etag.clone(),
        }),

        // Only remote changed — download.
        (false, true) => Some(SyncAction::Download {
            relative_path: path.to_string(),
            box_id: remote.box_id.clone(),
        }),

        // Both changed — conflict.
        (true, true) => {
            // If they happen to have the same content now, no conflict.
            if local.sha1 == remote.sha1 {
                Some(SyncAction::RecordSynced {
                    relative_path: path.to_string(),
                })
            } else {
                Some(SyncAction::Conflict {
                    relative_path: path.to_string(),
                    box_id: remote.box_id.clone(),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_file(path: &str, sha1: &str) -> LocalEntry {
        LocalEntry {
            relative_path: path.to_string(),
            is_dir: false,
            sha1: Some(sha1.to_string()),
            size: 100,
            modified_at: "2025-01-01T00:00:00Z".to_string(),
        }
    }

    fn remote_file(path: &str, sha1: &str, box_id: &str) -> RemoteEntry {
        RemoteEntry {
            relative_path: path.to_string(),
            is_dir: false,
            box_id: box_id.to_string(),
            parent_id: "0".to_string(),
            sha1: Some(sha1.to_string()),
            etag: Some("etag1".to_string()),
            size: 100,
            modified_at: Some("2025-01-01T00:00:00Z".to_string()),
        }
    }

    fn db_entry(path: &str, local_sha1: &str, remote_sha1: &str, box_id: &str) -> SyncEntry {
        SyncEntry {
            id: 1,
            sync_root_index: 0,
            box_id: Some(box_id.to_string()),
            box_parent_id: Some("0".to_string()),
            entry_type: "file".to_string(),
            relative_path: path.to_string(),
            local_sha1: Some(local_sha1.to_string()),
            remote_sha1: Some(remote_sha1.to_string()),
            remote_etag: Some("etag1".to_string()),
            remote_version_id: None,
            remote_modified_at: None,
            local_modified_at: None,
            local_size: Some(100),
            sync_status: "synced".to_string(),
            last_sync_at: None,
            last_error: None,
            retry_count: 0,
            trashed_at: None,
            trash_path: None,
        }
    }

    #[test]
    fn test_no_changes() {
        let local = vec![local_file("a.txt", "aaa")];
        let remote = vec![remote_file("a.txt", "aaa", "f1")];
        let db = vec![db_entry("a.txt", "aaa", "aaa", "f1")];

        let actions = reconcile(&local, &remote, &db);
        assert!(actions.is_empty(), "expected no actions, got: {actions:?}");
    }

    #[test]
    fn test_local_modified() {
        let local = vec![local_file("a.txt", "bbb")];
        let remote = vec![remote_file("a.txt", "aaa", "f1")];
        let db = vec![db_entry("a.txt", "aaa", "aaa", "f1")];

        let actions = reconcile(&local, &remote, &db);
        assert_eq!(actions.len(), 1);
        assert!(
            matches!(&actions[0], SyncAction::UploadVersion { relative_path, .. } if relative_path == "a.txt")
        );
    }

    #[test]
    fn test_remote_modified() {
        let local = vec![local_file("a.txt", "aaa")];
        let remote = vec![remote_file("a.txt", "ccc", "f1")];
        let db = vec![db_entry("a.txt", "aaa", "aaa", "f1")];

        let actions = reconcile(&local, &remote, &db);
        assert_eq!(actions.len(), 1);
        assert!(
            matches!(&actions[0], SyncAction::Download { relative_path, .. } if relative_path == "a.txt")
        );
    }

    #[test]
    fn test_conflict() {
        let local = vec![local_file("a.txt", "bbb")];
        let remote = vec![remote_file("a.txt", "ccc", "f1")];
        let db = vec![db_entry("a.txt", "aaa", "aaa", "f1")];

        let actions = reconcile(&local, &remote, &db);
        assert_eq!(actions.len(), 1);
        assert!(
            matches!(&actions[0], SyncAction::Conflict { relative_path, .. } if relative_path == "a.txt")
        );
    }

    #[test]
    fn test_conflict_same_content() {
        // Both sides changed to the same content — no conflict.
        let local = vec![local_file("a.txt", "bbb")];
        let remote = vec![remote_file("a.txt", "bbb", "f1")];
        let db = vec![db_entry("a.txt", "aaa", "aaa", "f1")];

        let actions = reconcile(&local, &remote, &db);
        assert_eq!(actions.len(), 1);
        assert!(matches!(&actions[0], SyncAction::RecordSynced { .. }));
    }

    #[test]
    fn test_new_local_file() {
        let local = vec![local_file("new.txt", "xxx")];
        let remote = vec![];
        let db = vec![];

        let actions = reconcile(&local, &remote, &db);
        assert_eq!(actions.len(), 1);
        assert!(
            matches!(&actions[0], SyncAction::Upload { relative_path, .. } if relative_path == "new.txt")
        );
    }

    #[test]
    fn test_new_remote_file() {
        let local = vec![];
        let remote = vec![remote_file("new.txt", "xxx", "f2")];
        let db = vec![];

        let actions = reconcile(&local, &remote, &db);
        assert_eq!(actions.len(), 1);
        assert!(
            matches!(&actions[0], SyncAction::Download { relative_path, .. } if relative_path == "new.txt")
        );
    }

    #[test]
    fn test_deleted_locally_remote_unchanged() {
        let local = vec![];
        let remote = vec![remote_file("a.txt", "aaa", "f1")];
        let db = vec![db_entry("a.txt", "aaa", "aaa", "f1")];

        let actions = reconcile(&local, &remote, &db);
        assert_eq!(actions.len(), 1);
        assert!(matches!(&actions[0], SyncAction::DeleteRemote { .. }));
    }

    #[test]
    fn test_deleted_locally_remote_changed() {
        // Local deleted, but remote was updated — remote wins.
        let local = vec![];
        let remote = vec![remote_file("a.txt", "ccc", "f1")];
        let db = vec![db_entry("a.txt", "aaa", "aaa", "f1")];

        let actions = reconcile(&local, &remote, &db);
        assert_eq!(actions.len(), 1);
        assert!(matches!(&actions[0], SyncAction::Download { .. }));
    }

    #[test]
    fn test_deleted_remotely_local_unchanged() {
        let local = vec![local_file("a.txt", "aaa")];
        let remote = vec![];
        let db = vec![db_entry("a.txt", "aaa", "aaa", "f1")];

        let actions = reconcile(&local, &remote, &db);
        assert_eq!(actions.len(), 1);
        assert!(matches!(&actions[0], SyncAction::DeleteLocal { .. }));
    }

    #[test]
    fn test_deleted_remotely_local_changed() {
        // Remote deleted, but local was modified — local wins.
        let local = vec![local_file("a.txt", "bbb")];
        let remote = vec![];
        let db = vec![db_entry("a.txt", "aaa", "aaa", "f1")];

        let actions = reconcile(&local, &remote, &db);
        assert_eq!(actions.len(), 1);
        assert!(matches!(&actions[0], SyncAction::Upload { .. }));
    }

    #[test]
    fn test_deleted_both_sides() {
        let local = vec![];
        let remote = vec![];
        let db = vec![db_entry("a.txt", "aaa", "aaa", "f1")];

        let actions = reconcile(&local, &remote, &db);
        assert_eq!(actions.len(), 1);
        assert!(matches!(
            &actions[0],
            SyncAction::RemoveDbEntry { entry_id: 1 }
        ));
    }

    #[test]
    fn guard_never_synced_is_ok() {
        assert!(matches!(
            evaluate_root_guard(0, false, false),
            RootGuard::Ok
        ));
        assert!(matches!(evaluate_root_guard(0, false, true), RootGuard::Ok));
    }

    #[test]
    fn guard_synced_with_content_is_ok() {
        assert!(matches!(
            evaluate_root_guard(10, false, true),
            RootGuard::Ok
        ));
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
    fn deletes_come_after_other_actions_and_deepest_first() {
        fn remote_dir(path: &str, box_id: &str) -> RemoteEntry {
            RemoteEntry {
                is_dir: true,
                sha1: None,
                ..remote_file(path, "", box_id)
            }
        }
        fn db_dir(path: &str, box_id: &str) -> SyncEntry {
            SyncEntry {
                entry_type: "folder".to_string(),
                local_sha1: None,
                remote_sha1: None,
                ..db_entry(path, "", "", box_id)
            }
        }
        // DB tracks d, d/e, d/e/b.txt, d/a.txt, all on Box; local has none
        // of them; plus a new local file n.txt.
        let remote = vec![
            remote_dir("d", "d"),
            remote_dir("d/e", "e"),
            remote_file("d/e/b.txt", "bbb", "b"),
            remote_file("d/a.txt", "aaa", "a"),
        ];
        let db = vec![
            db_dir("d", "d"),
            db_dir("d/e", "e"),
            db_entry("d/e/b.txt", "bbb", "bbb", "b"),
            db_entry("d/a.txt", "aaa", "aaa", "a"),
        ];
        let actions = reconcile(&[local_file("n.txt", "1")], &remote, &db);
        let pos = |id: &str| {
            actions
                .iter()
                .position(|a| matches!(a, SyncAction::DeleteRemote { box_id, .. } if box_id == id))
                .unwrap()
        };
        assert!(
            matches!(actions[0], SyncAction::Upload { .. }),
            "{actions:?}"
        );
        assert!(pos("b") < pos("e") && pos("e") < pos("d") && pos("a") < pos("d"));
    }

    #[test]
    fn changed_file_in_folder_deleted_on_box_uploads_after_the_folder_delete() {
        // Box deleted folder d; locally d/t.txt changed since the last sync.
        let local = vec![local_dir("d"), local_file("d/t.txt", "new")];
        let db = vec![
            SyncEntry {
                entry_type: "folder".to_string(),
                local_sha1: None,
                remote_sha1: None,
                ..db_entry("d", "", "", "fd")
            },
            SyncEntry {
                box_parent_id: Some("fd".to_string()),
                ..db_entry("d/t.txt", "old", "old", "ft")
            },
        ];
        let actions = reconcile(&local, &[], &db);
        // The folder delete runs first and drops the entry of the deleted
        // folder; the upload then resolves its parent anew instead of using
        // the deleted Box folder "fd".
        assert_eq!(
            actions,
            [
                SyncAction::DeleteLocal {
                    relative_path: "d".into()
                },
                SyncAction::Upload {
                    relative_path: "d/t.txt".into(),
                    parent_id: String::new()
                },
            ]
        );
    }

    #[test]
    fn new_file_in_folder_deleted_on_box_uploads_after_the_folder_delete() {
        // Box deleted folder d; locally d/t.txt changed and d/n.txt is new.
        let local = vec![
            local_dir("d"),
            local_file("d/n.txt", "n"),
            local_file("d/t.txt", "new"),
        ];
        let db = vec![
            SyncEntry {
                entry_type: "folder".to_string(),
                local_sha1: None,
                remote_sha1: None,
                ..db_entry("d", "", "", "fd")
            },
            SyncEntry {
                box_parent_id: Some("fd".to_string()),
                ..db_entry("d/t.txt", "old", "old", "ft")
            },
        ];
        let actions = reconcile(&local, &[], &db);
        assert_eq!(
            actions,
            [
                SyncAction::DeleteLocal {
                    relative_path: "d".into()
                },
                SyncAction::Upload {
                    relative_path: "d/n.txt".into(),
                    parent_id: String::new()
                },
                SyncAction::Upload {
                    relative_path: "d/t.txt".into(),
                    parent_id: String::new()
                },
            ]
        );
    }

    fn local_dir(path: &str) -> LocalEntry {
        LocalEntry {
            is_dir: true,
            sha1: None,
            ..local_file(path, "")
        }
    }

    fn unsynced(paths: &[&str]) -> HashSet<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    fn local_paths(v: &[LocalEntry]) -> Vec<&str> {
        v.iter().map(|e| e.relative_path.as_str()).collect()
    }

    #[test]
    fn untracked_local_folder_with_only_unsynced_files_is_dropped() {
        // "k" and "k/sub" were kept after a delete on Box: they hold only
        // files boxyncd does not sync and are no longer tracked.
        let mut local = vec![local_dir("k"), local_dir("k/sub"), local_dir("new")];
        let mut remote = vec![];
        prune_unsynced_only_dirs(
            &mut local,
            &mut remote,
            &[],
            &unsynced(&["k/sub"]),
            &HashSet::new(),
        );
        // An empty new folder still goes to Box.
        assert_eq!(local_paths(&local), ["new"]);
        assert_eq!(
            reconcile(&local, &remote, &[]),
            [SyncAction::CreateRemoteDir {
                relative_path: "new".into(),
                parent_id: String::new()
            }]
        );
    }

    #[test]
    fn folder_with_synced_content_or_known_folder_stays() {
        let mut local = vec![
            local_dir("a"),
            local_file("a/f.txt", "1"),
            local_dir("b"),
            local_dir("c"),
        ];
        let mut remote = vec![RemoteEntry {
            is_dir: true,
            sha1: None,
            ..remote_file("c", "", "c")
        }];
        let db = vec![SyncEntry {
            entry_type: "folder".to_string(),
            ..db_entry("b", "", "", "b")
        }];
        prune_unsynced_only_dirs(
            &mut local,
            &mut remote,
            &db,
            &unsynced(&["a", "b", "c"]),
            &HashSet::new(),
        );
        assert_eq!(local_paths(&local), ["a", "a/f.txt", "b", "c"]);
        assert_eq!(remote.len(), 1);
    }

    #[test]
    fn untracked_remote_folder_with_only_unsynced_files_is_dropped() {
        let mut local = vec![];
        let mut remote = vec![
            RemoteEntry {
                is_dir: true,
                sha1: None,
                ..remote_file("k", "", "k")
            },
            RemoteEntry {
                is_dir: true,
                sha1: None,
                ..remote_file("e", "", "e")
            },
        ];
        prune_unsynced_only_dirs(
            &mut local,
            &mut remote,
            &[],
            &HashSet::new(),
            &unsynced(&["k"]),
        );
        let left: Vec<&str> = remote.iter().map(|e| e.relative_path.as_str()).collect();
        assert_eq!(left, ["e"]);
    }

    #[test]
    fn reconcile_ignores_alert_file() {
        // Local has only the alert file; DB/remote empty. No action for it.
        let local = vec![local_file(ALERT_FILENAME, "zzz")];
        let actions = reconcile(&local, &[], &[]);
        assert!(
            actions.is_empty(),
            "alert file must be ignored, got: {actions:?}"
        );
    }
}
