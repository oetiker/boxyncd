//! One path filter for the full tree walks: include patterns, exclude
//! patterns and the control files the daemon manages itself.

use crate::config::SyncRoot;
use crate::sync::reconciler::{LocalEntry, RemoteEntry, is_alert_path};
use crate::util::glob::PatternSet;

/// Which tree a filter is applied to; the sides differ in their excludes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Local,
    Remote,
}

/// What the sync does with a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Synced.
    Sync,
    /// A folder that is only walked because something below it may match.
    PassThrough,
    /// Ignored; folders are not entered.
    Skip,
}

#[derive(Debug, Clone)]
pub struct PathFilter {
    /// A path must match at least one pattern of every layer.
    include_layers: Vec<PatternSet>,
    excludes: PatternSet,
    /// Control files (filter file, its report) that never sync.
    control_files: Vec<String>,
}

impl PathFilter {
    pub fn new(root: &SyncRoot, side: Side) -> PathFilter {
        let excludes = match side {
            Side::Local => PatternSet::new(&root.local_excludes()),
            Side::Remote => PatternSet::new(&root.exclude),
        };
        PathFilter {
            include_layers: vec![PatternSet::new(&root.include)],
            excludes,
            control_files: root
                .filter_rel()
                .into_iter()
                .chain(root.report_rel())
                .collect(),
        }
    }

    pub fn verdict(&self, path: &str, is_dir: bool) -> Verdict {
        if is_alert_path(path)
            || self.control_files.iter().any(|c| c == path)
            || self.excludes.any_match(path)
        {
            return Verdict::Skip;
        }
        if self.include_layers.iter().all(|l| l.any_match(path)) {
            return Verdict::Sync;
        }
        if is_dir
            && self
                .include_layers
                .iter()
                .all(|l| l.any_match(path) || l.any_could_match_below(path))
        {
            return Verdict::PassThrough;
        }
        Verdict::Skip
    }

    pub fn allows(&self, path: &str, is_dir: bool) -> bool {
        self.verdict(path, is_dir) != Verdict::Skip
    }

    /// Drop pass-through folders that no synced entry of either tree lies
    /// below. Looking at both trees keeps a folder that one side still needs
    /// from turning into a delete on the other side.
    pub fn prune_pass_through(&self, local: &mut Vec<LocalEntry>, remote: &mut Vec<RemoteEntry>) {
        let mut needed: std::collections::HashSet<String> = std::collections::HashSet::new();
        let synced = local
            .iter()
            .map(|e| (e.relative_path.as_str(), e.is_dir))
            .chain(remote.iter().map(|e| (e.relative_path.as_str(), e.is_dir)));
        for (path, is_dir) in synced {
            if self.verdict(path, is_dir) == Verdict::Sync {
                let mut p = path;
                while let Some((parent, _)) = p.rsplit_once('/') {
                    needed.insert(parent.to_string());
                    p = parent;
                }
            }
        }
        let keep = |path: &str, is_dir: bool| {
            !is_dir || self.verdict(path, true) != Verdict::PassThrough || needed.contains(path)
        };
        local.retain(|e| keep(&e.relative_path, e.is_dir));
        remote.retain(|e| keep(&e.relative_path, e.is_dir));
    }

    /// Folders worth probing remotely to find out whether an include
    /// pattern can match anything; deduplicated and sorted.
    // Used by a later task of the filter-file feature.
    #[allow(dead_code)]
    pub fn probe_dirs(&self) -> Vec<String> {
        let mut dirs: Vec<String> = self
            .include_layers
            .iter()
            .flat_map(|l| l.probe_dirs())
            .collect();
        dirs.sort();
        dirs.dedup();
        dirs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root_with(include: &[&str], exclude: &[&str], filter_file: Option<&str>) -> SyncRoot {
        let mut r: SyncRoot = toml::from_str("local_path='/s'\nbox_folder_id='1'").unwrap();
        r.include = include.iter().map(|s| s.to_string()).collect();
        r.exclude = exclude.iter().map(|s| s.to_string()).collect();
        r.filter_file = filter_file.map(Into::into);
        r
    }

    fn local(path: &str, is_dir: bool) -> LocalEntry {
        LocalEntry {
            relative_path: path.into(),
            is_dir,
            sha1: None,
            size: 0,
            modified_at: String::new(),
        }
    }

    fn remote(path: &str, is_dir: bool) -> RemoteEntry {
        RemoteEntry {
            relative_path: path.into(),
            is_dir,
            box_id: "1".into(),
            parent_id: "0".into(),
            sha1: None,
            etag: None,
            size: 0,
            modified_at: None,
        }
    }

    fn lpaths(v: &[LocalEntry]) -> Vec<&str> {
        v.iter().map(|e| e.relative_path.as_str()).collect()
    }

    fn rpaths(v: &[RemoteEntry]) -> Vec<&str> {
        v.iter().map(|e| e.relative_path.as_str()).collect()
    }

    #[test]
    fn include_then_exclude_and_container_folders() {
        let root = root_with(
            &["Projects/Alpha", "Projects/Beta/Drawings/**"],
            &["*/old/**"],
            Some("boxyncd-filter.txt"),
        );
        let f = PathFilter::new(&root, Side::Local);
        assert_eq!(f.verdict("Projects", true), Verdict::PassThrough);
        assert!(!f.allows("Projects/readme.txt", false));
        assert!(f.allows("Projects/Alpha/a.pdf", false));
        assert!(!f.allows("Projects/old/x.pdf", false)); // excluded wins
        assert!(!f.allows("Other", true));
        assert!(!f.allows("boxyncd-filter.txt", false));
        assert!(!f.allows("boxyncd-filter-report.txt", false));
        assert!(!f.allows("Projects/Alpha/00-BOXYNCD-ALERT.txt", false));
    }

    #[test]
    fn dotted_filter_file_is_still_a_control_file() {
        let root = root_with(&["*"], &[], Some("./f.txt"));
        let f = PathFilter::new(&root, Side::Local);
        assert_eq!(f.verdict("f.txt", false), Verdict::Skip);
        assert_eq!(f.verdict("f-report.txt", false), Verdict::Skip);
    }

    #[test]
    fn pass_through_folders_without_matches_are_pruned() {
        let f = PathFilter::new(&root_with(&["**/*.pdf"], &[], None), Side::Local);
        let mut l = vec![
            local("a", true),
            local("a/b", true),
            local("a/b/x.pdf", false),
            local("c", true),
            local("c/d", true),
        ];
        let mut r = vec![remote("e", true), remote("e/f", true)];
        f.prune_pass_through(&mut l, &mut r);
        assert_eq!(lpaths(&l), ["a", "a/b", "a/b/x.pdf"]);
        assert!(r.is_empty());
    }

    #[test]
    fn pass_through_folder_needed_by_other_side_is_kept() {
        let f = PathFilter::new(&root_with(&["**/*.pdf"], &[], None), Side::Local);
        let mut l = vec![local("a", true)];
        let mut r = vec![remote("a", true), remote("a/x.pdf", false)];
        f.prune_pass_through(&mut l, &mut r);
        assert_eq!(lpaths(&l), ["a"]);
        assert_eq!(rpaths(&r), ["a", "a/x.pdf"]);
    }

    #[test]
    fn named_folder_syncs_even_when_empty() {
        let f = PathFilter::new(&root_with(&["Projects/Alpha"], &[], None), Side::Local);
        assert_eq!(f.verdict("Projects", true), Verdict::PassThrough);
        assert_eq!(f.verdict("Projects/Alpha", true), Verdict::Sync);
        let mut l = vec![local("Projects", true), local("Projects/Alpha", true)];
        f.prune_pass_through(&mut l, &mut vec![]);
        assert_eq!(lpaths(&l), ["Projects", "Projects/Alpha"]);
    }

    #[test]
    fn default_include_makes_every_folder_sync() {
        let root = root_with(&["*"], &[], None);
        assert_eq!(
            PathFilter::new(&root, Side::Local).verdict("x/y", true),
            Verdict::Sync
        );
    }

    #[test]
    fn sides_use_their_own_excludes() {
        let mut root = root_with(&["*"], &["tmp"], None);
        root.remote_trash_path = Some(".trash".into());
        assert!(!PathFilter::new(&root, Side::Local).allows(".trash/x", false));
        assert!(PathFilter::new(&root, Side::Remote).allows(".trash/x", false));
        assert!(!PathFilter::new(&root, Side::Remote).allows("tmp", true));
    }
}
