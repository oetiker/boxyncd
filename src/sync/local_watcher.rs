use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use notify::{EventKind, EventKindMask};
use notify_debouncer_full::{Config, DebounceEventResult, Debouncer, NoCache, new_debouncer_opt};
use tokio::sync::mpsc;

/// A change event from the local filesystem watcher.
#[derive(Debug, Clone)]
pub struct LocalChange {
    /// Which sync root this change belongs to (index into config.sync).
    pub root_index: usize,
    /// Absolute path of the changed file/directory.
    pub path: PathBuf,
    /// The watcher lost events for this root: only a full sync of the
    /// root finds the changes. `path` is the root itself.
    pub rescan: bool,
}

/// Whether an event can mean a change on disk. Reading a file or listing a
/// folder fires `Access` events (open, close without write); they change
/// nothing and must not start sync work. A close after writing is kept: it
/// marks the end of a write. The watcher does not ask for the others, but a
/// backend that filters in user space may still pass some through.
fn is_change(kind: &EventKind) -> bool {
    use notify::event::{AccessKind, AccessMode};
    match kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        EventKind::Access(_) => false,
        EventKind::Any
        | EventKind::Create(_)
        | EventKind::Modify(_)
        | EventKind::Remove(_)
        | EventKind::Other => true,
    }
}

/// Start watching all sync roots for local filesystem changes.
///
/// Returns a receiver that produces `LocalChange` events when files are
/// created, modified, or deleted. Events are debounced to coalesce
/// rapid-fire inotify bursts (e.g., editor save = truncate + write).
/// Reads do not produce events.
///
/// The watcher runs until the returned `WatcherHandle` is dropped.
pub fn start_local_watchers(
    roots: &[(usize, PathBuf)],
    debounce_ms: u64,
) -> Result<(mpsc::UnboundedReceiver<LocalChange>, WatcherHandle)> {
    let (tx, rx) = mpsc::unbounded_channel();

    // Build a mapping from watched root paths to root indices,
    // so we can tag events with the correct root.
    let root_map: Vec<(usize, PathBuf)> = roots.to_vec();

    let tx_clone = tx.clone();
    let root_map_clone = root_map.clone();

    // Without ACCESS_OPEN and ACCESS_CLOSE_NOWRITE, inotify is not even
    // asked for the events a read fires. NoCache: inotify pairs renames
    // itself; a file id cache would walk every sync root at start-up.
    let config = Config::default()
        .with_timeout(Duration::from_millis(debounce_ms))
        .with_notify_config(
            notify::Config::default()
                .with_event_kinds(EventKindMask::CORE | EventKindMask::ACCESS_CLOSE),
        );
    let mut debouncer = new_debouncer_opt(
        config,
        move |result: DebounceEventResult| match result {
            Ok(events) => {
                for event in events {
                    for change in changes_for(&event, &root_map_clone) {
                        let _ = tx_clone.send(change);
                    }
                }
            }
            Err(errors) => {
                for e in errors {
                    tracing::error!(error = %e, "local watcher error");
                }
            }
        },
        NoCache,
    )
    .context("Failed to create file watcher")?;

    // Watch each root recursively
    for (index, root_path) in &root_map {
        debouncer
            .watch(root_path, notify::RecursiveMode::Recursive)
            .with_context(|| format!("Failed to watch root {}: {}", index, root_path.display()))?;
        tracing::info!(root = %root_path.display(), "watching for local changes");
    }

    Ok((
        rx,
        WatcherHandle {
            _debouncer: debouncer,
        },
    ))
}

/// Handle that keeps the watcher alive. Drop to stop watching.
pub struct WatcherHandle {
    _debouncer: Debouncer<notify::RecommendedWatcher, NoCache>,
}

/// The changes one debounced event stands for.
fn changes_for(event: &notify::Event, roots: &[(usize, PathBuf)]) -> Vec<LocalChange> {
    if event.need_rescan() {
        // Lost events: rescan the roots named by the event, all without one.
        let hit: Vec<usize> = event
            .paths
            .iter()
            .filter_map(|p| find_root_for_path(p, roots))
            .collect();
        tracing::warn!(roots = ?hit, "local watcher lost events, running a full sync");
        return roots
            .iter()
            .filter(|(i, _)| hit.is_empty() || hit.contains(i))
            .map(|(root_index, path)| LocalChange {
                root_index: *root_index,
                path: path.clone(),
                rescan: true,
            })
            .collect();
    }
    if !is_change(&event.kind) {
        return Vec::new();
    }
    // A rename carries both the old and the new path.
    event
        .paths
        .iter()
        .filter_map(|path| {
            find_root_for_path(path, roots).map(|root_index| LocalChange {
                root_index,
                path: path.clone(),
                rescan: false,
            })
        })
        .collect()
}

/// Find which sync root a given path belongs to.
fn find_root_for_path(path: &Path, roots: &[(usize, PathBuf)]) -> Option<usize> {
    roots
        .iter()
        .find(|(_, root_path)| path.starts_with(root_path))
        .map(|(index, _)| *index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_not_changes() {
        use notify::event::{
            AccessKind, AccessMode, CreateKind, DataChange, MetadataKind, ModifyKind, RemoveKind,
            RenameMode,
        };
        // Reading a file or listing a folder.
        assert!(!is_change(&EventKind::Access(AccessKind::Open(
            AccessMode::Any
        ))));
        assert!(!is_change(&EventKind::Access(AccessKind::Close(
            AccessMode::Read
        ))));
        assert!(!is_change(&EventKind::Access(AccessKind::Read)));
        assert!(!is_change(&EventKind::Access(AccessKind::Any)));
        // Changes.
        assert!(is_change(&EventKind::Access(AccessKind::Close(
            AccessMode::Write
        ))));
        assert!(is_change(&EventKind::Create(CreateKind::File)));
        assert!(is_change(&EventKind::Modify(ModifyKind::Data(
            DataChange::Any
        ))));
        assert!(is_change(&EventKind::Modify(ModifyKind::Metadata(
            MetadataKind::Any
        ))));
        assert!(is_change(&EventKind::Modify(ModifyKind::Name(
            RenameMode::Both
        ))));
        assert!(is_change(&EventKind::Remove(RemoveKind::Folder)));
        assert!(is_change(&EventKind::Any));
        assert!(is_change(&EventKind::Other));
    }

    #[test]
    fn lost_events_ask_for_a_rescan_of_every_root() {
        let roots = vec![(0, PathBuf::from("/a")), (1, PathBuf::from("/b"))];
        let event = notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        let got: Vec<(usize, PathBuf, bool)> = changes_for(&event, &roots)
            .into_iter()
            .map(|c| (c.root_index, c.path, c.rescan))
            .collect();
        assert_eq!(
            got,
            [
                (0, PathBuf::from("/a"), true),
                (1, PathBuf::from("/b"), true)
            ]
        );

        // A rescan for a path inside one root concerns that root only.
        let event = notify::Event::new(EventKind::Other)
            .set_flag(notify::event::Flag::Rescan)
            .add_path(PathBuf::from("/b/x"));
        let got: Vec<usize> = changes_for(&event, &roots)
            .into_iter()
            .map(|c| c.root_index)
            .collect();
        assert_eq!(got, [1]);

        // A rename gives both paths.
        let event = notify::Event::new(EventKind::Modify(notify::event::ModifyKind::Name(
            notify::event::RenameMode::Both,
        )))
        .add_path(PathBuf::from("/a/x"))
        .add_path(PathBuf::from("/a/y"));
        let got: Vec<(PathBuf, bool)> = changes_for(&event, &roots)
            .into_iter()
            .map(|c| (c.path, c.rescan))
            .collect();
        assert_eq!(
            got,
            [
                (PathBuf::from("/a/x"), false),
                (PathBuf::from("/a/y"), false)
            ]
        );
    }

    #[tokio::test]
    async fn reading_fires_no_event_writing_does() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let read = root.join("read.txt");
        let written = root.join("written.txt");
        std::fs::write(&read, b"hello").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();

        let (mut rx, _handle) = start_local_watchers(&[(0, root.clone())], 100).unwrap();

        // Plain reads: open, read and close a file, list folders. Then a
        // write, whose event arrives in the same or a later batch.
        assert_eq!(std::fs::read(&read).unwrap(), b"hello");
        let _ = std::fs::read_dir(&root).unwrap().count();
        let _ = std::fs::read_dir(root.join("sub")).unwrap().count();
        std::fs::write(&written, b"new").unwrap();

        let mut seen = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !seen.contains(&written) {
            let change = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("no event for the write")
                .unwrap();
            assert_eq!(change.root_index, 0);
            assert!(!change.rescan);
            seen.push(change.path);
        }
        while let Ok(change) = rx.try_recv() {
            seen.push(change.path);
        }
        assert!(seen.iter().all(|p| p == &written), "a read fired: {seen:?}");
    }
}
