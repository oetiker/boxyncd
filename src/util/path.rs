use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

/// 8-bit character set assumed for local file names that are not valid UTF-8.
///
/// Such names are decoded with this charset into the sync key (and the Box
/// name); the mapping is one byte per character in both directions, so the
/// key can be turned back into the exact on-disk bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub enum LegacyCharset {
    #[default]
    #[serde(rename = "latin1", alias = "iso-8859-1")]
    Latin1,
    #[serde(rename = "iso-8859-15", alias = "latin9")]
    Iso8859_15,
    #[serde(rename = "windows-1252", alias = "cp1252")]
    Windows1252,
}

/// Bytes 0xA4..=0xBE where ISO-8859-15 differs from Latin-1.
const ISO8859_15_DIFF: [(u8, char); 8] = [
    (0xA4, '\u{20AC}'),
    (0xA6, '\u{0160}'),
    (0xA8, '\u{0161}'),
    (0xB4, '\u{017D}'),
    (0xB8, '\u{017E}'),
    (0xBC, '\u{0152}'),
    (0xBD, '\u{0153}'),
    (0xBE, '\u{0178}'),
];

/// Windows-1252 for 0x80..=0x9F. Unassigned bytes map to the C1 control
/// character of the same value (as WHATWG does), keeping the mapping reversible.
const WINDOWS1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

impl LegacyCharset {
    fn decode_byte(self, b: u8) -> char {
        match self {
            Self::Latin1 => char::from(b),
            Self::Iso8859_15 => ISO8859_15_DIFF
                .iter()
                .find(|(byte, _)| *byte == b)
                .map_or(char::from(b), |(_, c)| *c),
            Self::Windows1252 if (0x80..=0x9F).contains(&b) => {
                WINDOWS1252_HIGH[(b - 0x80) as usize]
            }
            Self::Windows1252 => char::from(b),
        }
    }

    fn encode_char(self, c: char) -> Option<u8> {
        (0u8..=255).find(|&b| self.decode_byte(b) == c)
    }

    /// Decode raw name bytes into a string, one character per byte.
    pub fn decode(self, bytes: &[u8]) -> String {
        bytes.iter().map(|&b| self.decode_byte(b)).collect()
    }

    /// Encode a string back into raw bytes. None if a character has no byte.
    pub fn encode(self, s: &str) -> Option<Vec<u8>> {
        s.chars().map(|c| self.encode_char(c)).collect()
    }
}

/// Turn one on-disk name into its sync-key form. Valid UTF-8 is kept as is;
/// anything else is decoded with `charset`. The flag is true when decoded.
pub fn name_to_key(name: &OsStr, charset: LegacyCharset) -> (String, bool) {
    match name.to_str() {
        Some(s) => (s.to_string(), false),
        None => (charset.decode(name.as_bytes()), true),
    }
}

/// Compute the relative path from `base` to `full`.
/// Both paths should be absolute. Returns a forward-slash separated string
/// suitable for use as a platform-independent sync key. Path components that
/// are not valid UTF-8 are decoded with `charset`.
pub fn relative_path(base: &Path, full: &Path, charset: LegacyCharset) -> Result<String> {
    let rel = full
        .strip_prefix(base)
        .with_context(|| format!("{} is not under {}", full.display(), base.display()))?;

    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(name_to_key(n, charset).0),
            _ => None,
        })
        .collect();
    Ok(parts.join("/"))
}

/// Map a sync key back to the path on disk. Each component is taken as UTF-8
/// if that name exists; otherwise, if its legacy-charset byte form exists,
/// that is used. Components that exist in neither form (new entries) stay
/// UTF-8. ASCII keys take a fast path with no filesystem access.
pub fn local_path(base: &Path, relative: &str, charset: LegacyCharset) -> PathBuf {
    if relative.is_ascii() {
        return base.join(relative);
    }
    let mut cur = base.to_path_buf();
    let mut resolving = true;
    for part in relative.split('/').filter(|p| !p.is_empty()) {
        let utf8 = cur.join(part);
        if resolving && std::fs::symlink_metadata(&utf8).is_err() {
            if let Some(bytes) = charset.encode(part)
                && bytes.as_slice() != part.as_bytes()
            {
                let legacy = cur.join(OsStr::from_bytes(&bytes));
                if std::fs::symlink_metadata(&legacy).is_ok() {
                    cur = legacy;
                    continue;
                }
            }
            // Neither form exists: nothing below can exist either.
            resolving = false;
        }
        cur = utf8;
    }
    cur
}

/// Check whether a relative path matches any of the exclude glob patterns.
pub fn matches_exclude(relative: &str, patterns: &[String]) -> bool {
    for pattern in patterns {
        if glob_match(pattern, relative) {
            return true;
        }
    }
    false
}

/// Simple glob matching supporting `*` (single segment) and `**` (any depth).
/// This matches against the relative path using forward slashes.
fn glob_match(pattern: &str, path: &str) -> bool {
    // Handle ** patterns (match any number of path segments)
    if pattern.contains("**") {
        let parts: Vec<&str> = pattern.split("**").collect();
        if parts.len() == 2 {
            let prefix = parts[0].trim_end_matches('/');
            let suffix = parts[1].trim_start_matches('/');

            if prefix.is_empty() {
                // Pattern like `**/foo` — suffix can appear anywhere
                let suffix_ok = suffix.is_empty()
                    || path.split('/').any(|segment| simple_glob(suffix, segment));
                return suffix_ok;
            }

            // Pattern like `dir/**` or `dir/**/suffix` — prefix can match
            // any path segment or sequence. Check if any segment matches
            // the prefix, and everything after it satisfies the suffix.
            let segments: Vec<&str> = path.split('/').collect();
            for i in 0..segments.len() {
                if simple_glob(prefix, segments[i]) {
                    // Everything after this segment must match suffix
                    let rest = segments[i + 1..].join("/");
                    let suffix_ok = suffix.is_empty()
                        || simple_glob(suffix, &rest)
                        || rest.split('/').any(|seg| simple_glob(suffix, seg));
                    if suffix_ok {
                        return true;
                    }
                }
            }
            return false;
        }
    }

    // For patterns without path separators, match against the filename only
    if !pattern.contains('/') {
        let filename = path.rsplit('/').next().unwrap_or(path);
        return simple_glob(pattern, filename);
    }

    // Otherwise match the full path
    simple_glob(pattern, path)
}

/// Match a simple glob pattern (only `*` wildcard, no `**`) against a string.
fn simple_glob(pattern: &str, text: &str) -> bool {
    let mut pi = pattern.chars().peekable();
    let mut ti = text.chars().peekable();

    while pi.peek().is_some() || ti.peek().is_some() {
        match pi.peek() {
            Some('*') => {
                pi.next();
                // * matches zero or more characters
                if pi.peek().is_none() {
                    return true; // trailing * matches everything
                }
                // Try matching the rest of the pattern at every position
                let remaining_pattern: String = pi.clone().collect();
                let remaining_text: String = ti.clone().collect();
                for (i, _) in remaining_text.char_indices() {
                    if simple_glob(&remaining_pattern, &remaining_text[i..]) {
                        return true;
                    }
                }
                // Also try matching at the very end (empty string)
                if simple_glob(&remaining_pattern, "") {
                    return true;
                }
                return false;
            }
            Some('?') => {
                pi.next();
                if ti.next().is_none() {
                    return false;
                }
            }
            Some(&pc) => {
                pi.next();
                match ti.next() {
                    Some(tc) if tc == pc => {}
                    _ => return false,
                }
            }
            None => return false,
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relative_path_decodes_latin1_name() {
        let base = Path::new("/srv/sync");
        let mut raw = b"/srv/sync/sub/T".to_vec();
        raw.extend_from_slice(b"\xdcVS\xdcD.pdf");
        let full = Path::new(OsStr::from_bytes(&raw));
        assert_eq!(
            relative_path(base, full, LegacyCharset::Latin1).unwrap(),
            "sub/TÜVSÜD.pdf"
        );
    }

    #[test]
    fn utf8_name_is_not_reinterpreted() {
        let (key, converted) = name_to_key(OsStr::new("TÜV.pdf"), LegacyCharset::Latin1);
        assert_eq!(key, "TÜV.pdf");
        assert!(!converted);
    }

    #[test]
    fn charsets_decode_their_differences() {
        assert_eq!(LegacyCharset::Latin1.decode(&[0xA4]), "\u{A4}");
        assert_eq!(LegacyCharset::Iso8859_15.decode(&[0xA4]), "€");
        assert_eq!(LegacyCharset::Windows1252.decode(&[0x80]), "€");
        assert_eq!(LegacyCharset::Latin1.decode(&[0x80]), "\u{80}");
    }

    #[test]
    fn every_charset_round_trips_all_bytes() {
        let all: Vec<u8> = (0u8..=255).collect();
        for cs in [
            LegacyCharset::Latin1,
            LegacyCharset::Iso8859_15,
            LegacyCharset::Windows1252,
        ] {
            let s = cs.decode(&all);
            assert_eq!(s.chars().count(), 256, "{cs:?}");
            assert_eq!(cs.encode(&s).as_deref(), Some(all.as_slice()), "{cs:?}");
        }
    }

    #[test]
    fn encode_rejects_unmappable_char() {
        assert_eq!(LegacyCharset::Latin1.encode("€"), None);
    }

    #[test]
    fn local_path_finds_legacy_named_dir_and_file() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_dir = dir.path().join(OsStr::from_bytes(b"M\xfcller"));
        std::fs::create_dir(&legacy_dir).unwrap();
        let legacy_file = legacy_dir.join(OsStr::from_bytes(b"Gr\xfc\xdfe.txt"));
        std::fs::write(&legacy_file, b"x").unwrap();

        let p = local_path(dir.path(), "Müller/Grüße.txt", LegacyCharset::Latin1);
        assert_eq!(p, legacy_file);
    }

    #[test]
    fn local_path_prefers_utf8_and_keeps_new_names_utf8() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Grüße.txt"), b"x").unwrap();
        std::fs::write(dir.path().join(OsStr::from_bytes(b"Gr\xfc\xdfe.txt")), b"y").unwrap();
        assert_eq!(
            local_path(dir.path(), "Grüße.txt", LegacyCharset::Latin1),
            dir.path().join("Grüße.txt")
        );
        assert_eq!(
            local_path(dir.path(), "Neu/Ä.txt", LegacyCharset::Latin1),
            dir.path().join("Neu/Ä.txt")
        );
    }

    #[test]
    fn local_path_ascii_fast_path() {
        let base = Path::new("/nonexistent");
        assert_eq!(
            local_path(base, "a/b.txt", LegacyCharset::Latin1),
            base.join("a/b.txt")
        );
    }

    #[test]
    fn test_relative_path() {
        let base = Path::new("/home/user/sync");
        let full = Path::new("/home/user/sync/docs/report.pdf");
        assert_eq!(
            relative_path(base, full, LegacyCharset::Latin1).unwrap(),
            "docs/report.pdf"
        );
    }

    #[test]
    fn test_relative_path_root() {
        let base = Path::new("/home/user/sync");
        let full = Path::new("/home/user/sync/file.txt");
        assert_eq!(
            relative_path(base, full, LegacyCharset::Latin1).unwrap(),
            "file.txt"
        );
    }

    #[test]
    fn test_exclude_glob_star() {
        assert!(matches_exclude("foo.tmp", &["*.tmp".into()]));
        assert!(!matches_exclude("foo.txt", &["*.tmp".into()]));
    }

    #[test]
    fn test_exclude_glob_doublestar() {
        assert!(matches_exclude(
            "deep/nested/dir/.git/config",
            &[".git/**".into()]
        ));
        assert!(matches_exclude(
            "node_modules/foo/bar.js",
            &["node_modules/**".into()]
        ));
        assert!(!matches_exclude("src/main.rs", &["node_modules/**".into()]));
    }

    #[test]
    fn test_exclude_filename_only() {
        assert!(matches_exclude(
            "some/path/thumbs.db",
            &["thumbs.db".into()]
        ));
        assert!(!matches_exclude(
            "some/path/readme.md",
            &["thumbs.db".into()]
        ));
    }

    #[test]
    fn test_glob_with_combining_unicode() {
        // ä as a + combining umlaut (U+0308) — multi-byte char boundary
        let name = "Solidarita\u{308}tsanlass_24.2.2026.jpg";
        assert!(matches_exclude(name, &["*.jpg".into()]));
        assert!(!matches_exclude(name, &["*.png".into()]));
    }
}
