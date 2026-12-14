use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use notify::EventKind;
use notify_debouncer_full::{DebounceEventResult, Debouncer, NoCache, new_debouncer_opt};
use tokio::sync::mpsc;

/// A change event from the local filesystem watcher.
#[derive(Debug, Clone)]
pub struct LocalChange {
    /// Which sync root this change belongs to (index into config.sync).
    pub root_index: usize,
    /// Absolute path of the changed file/directory.
    pub path: PathBuf,
}

/// Whether an event can mean a change on disk. Reading a file or listing a
/// folder fires `Access` events (open, close without write); they change
/// nothing and must not start sync work. A close after writing is kept: it
/// marks the end of a write.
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

    // NoCache: inotify pairs renames itself; a file id cache would walk
    // every sync root at start-up.
    let mut debouncer = new_debouncer_opt(
        Duration::from_millis(debounce_ms),
        None,
        move |result: DebounceEventResult| match result {
            Ok(events) => {
                for event in events {
                    if event.need_rescan() {
                        tracing::warn!(
                            "local watcher lost events; the next full sync picks up the changes"
                        );
                        continue;
                    }
                    if !is_change(&event.kind) {
                        continue;
                    }
                    // A rename carries both the old and the new path.
                    for path in &event.paths {
                        if let Some(root_index) = find_root_for_path(path, &root_map_clone) {
                            let _ = tx_clone.send(LocalChange {
                                root_index,
                                path: path.clone(),
                            });
                        }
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
        notify::Config::default(),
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

    /// Wait for the next change, at most `ms` milliseconds.
    async fn next_change(
        rx: &mut mpsc::UnboundedReceiver<LocalChange>,
        ms: u64,
    ) -> Option<LocalChange> {
        tokio::time::timeout(Duration::from_millis(ms), rx.recv())
            .await
            .ok()
            .flatten()
    }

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

    #[tokio::test]
    async fn reading_fires_no_event_writing_does() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("a.txt");
        std::fs::write(&file, b"hello").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();

        let (mut rx, _handle) = start_local_watchers(&[(0, root.clone())], 100).unwrap();

        // Plain reads: open, read and close a file, list folders.
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");
        let _ = std::fs::read_dir(&root).unwrap().count();
        let _ = std::fs::read_dir(root.join("sub")).unwrap().count();
        let got = next_change(&mut rx, 1000).await;
        assert!(got.is_none(), "a read fired {got:?}");

        // A write is still seen.
        std::fs::write(&file, b"changed").unwrap();
        let got = next_change(&mut rx, 3000)
            .await
            .expect("no event for a write");
        assert_eq!(got.root_index, 0);
        assert_eq!(got.path, file);
    }
}
