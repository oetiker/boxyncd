use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

/// Built-in Box app credentials, injected at compile time via environment variables.
/// Release builds set these via GitHub secrets; dev builds get empty strings.
const BUILTIN_CLIENT_ID: &str = match option_env!("BOX_CLIENT_ID") {
    Some(v) => v,
    None => "",
};
const BUILTIN_CLIENT_SECRET: &str = match option_env!("BOX_CLIENT_SECRET") {
    Some(v) => v,
    None => "",
};

fn default_client_id() -> String {
    BUILTIN_CLIENT_ID.to_string()
}
fn default_client_secret() -> String {
    BUILTIN_CLIENT_SECRET.to_string()
}

/// Returns true when the binary ships with built-in Box app credentials.
pub fn has_builtin_credentials() -> bool {
    !BUILTIN_CLIENT_ID.is_empty() && !BUILTIN_CLIENT_SECRET.is_empty()
}

const EXAMPLE_CONFIG: &str = include_str!("../config/boxyncd.example.toml");

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub general: GeneralConfig,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default)]
    pub sync: Vec<SyncRoot>,
    /// Config file given with `-c`, if any (not read from the file).
    #[serde(skip)]
    pub config_path: Option<PathBuf>,
}

impl Config {
    /// The `boxyncd` command line prefix a user must type to reach this
    /// config: with `-c <path>` when the config is not at the default place.
    pub fn cli_prefix(&self) -> String {
        match &self.config_path {
            Some(p) => format!("boxyncd -c {}", p.display()),
            None => "boxyncd".to_string(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct GeneralConfig {
    #[serde(default = "default_full_sync_interval")]
    pub full_sync_interval_secs: u64,
    #[serde(default = "default_debounce_ms")]
    pub local_debounce_ms: u64,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent_transfers: usize,
    /// Custom path for the SQLite database file
    pub db_path: Option<PathBuf>,
    /// Charset assumed for local file names that are not valid UTF-8
    #[serde(default)]
    pub legacy_filename_charset: crate::util::path::LegacyCharset,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            full_sync_interval_secs: default_full_sync_interval(),
            local_debounce_ms: default_debounce_ms(),
            log_level: default_log_level(),
            max_concurrent_transfers: default_max_concurrent(),
            db_path: None,
            legacy_filename_charset: Default::default(),
        }
    }
}

fn default_full_sync_interval() -> u64 {
    86400
}
fn default_debounce_ms() -> u64 {
    2000
}
fn default_log_level() -> String {
    "info".into()
}
fn default_max_concurrent() -> usize {
    4
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthConfig {
    #[serde(default = "default_client_id")]
    pub client_id: String,
    #[serde(default = "default_client_secret")]
    pub client_secret: String,
    /// Port for the local OAuth callback server
    pub redirect_port: Option<u16>,
    /// Custom path for token storage
    pub token_path: Option<PathBuf>,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            client_id: default_client_id(),
            client_secret: default_client_secret(),
            redirect_port: None,
            token_path: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct SyncRoot {
    pub local_path: PathBuf,
    pub box_folder_id: String,
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Optional local trash directory for remote-initiated deletions.
    /// When a file is removed on Box and the sync engine deletes it locally,
    /// it is moved here instead of being permanently deleted.
    /// User-initiated local deletions are not affected — they propagate to Box normally.
    pub remote_trash_path: Option<PathBuf>,
    /// Days to keep trashed files before permanent deletion (default: 30).
    /// Only used when `remote_trash_path` is set.
    pub remote_trash_days: Option<u64>,
}

impl SyncRoot {
    /// Resolve remote_trash_path: relative paths are resolved against local_path.
    pub fn resolved_remote_trash_path(&self) -> Option<PathBuf> {
        self.remote_trash_path.as_ref().map(|tp| {
            if tp.is_absolute() {
                tp.clone()
            } else {
                self.local_path.join(tp)
            }
        })
    }

    /// Return the effective exclude patterns for local operations,
    /// including the trash directory if it sits inside the sync tree.
    pub fn local_excludes(&self) -> Vec<String> {
        let mut excludes = self.exclude.clone();
        if let Some(resolved) = self.resolved_remote_trash_path()
            && let Ok(rel) = resolved.strip_prefix(&self.local_path)
        {
            let rel_str = rel.to_string_lossy();
            excludes.push(rel_str.to_string());
            excludes.push(format!("{rel_str}/**"));
        }
        excludes
    }

    /// Number of days to keep trashed files (default 30).
    pub fn remote_trash_retention_days(&self) -> u64 {
        self.remote_trash_days.unwrap_or(30)
    }
}

pub fn default_config_path() -> Result<PathBuf> {
    let dir = dirs::config_dir().context("Could not determine config directory")?;
    Ok(dir.join("boxyncd").join("config.toml"))
}

/// Create a minimal Config suitable for `boxyncd auth` when no config file exists.
/// Uses built-in credentials (or empty strings for dev builds).
pub fn auth_only_config() -> Config {
    Config {
        general: GeneralConfig::default(),
        auth: AuthConfig::default(),
        sync: Vec::new(),
        config_path: None,
    }
}

/// Offer to create a default config file at `path`. Returns Ok(true) if created.
fn offer_create_config(path: &Path) -> Result<bool> {
    eprint!(
        "Config file not found at {}.\nCreate it with defaults? [Y/n] ",
        path.display()
    );
    std::io::stderr().flush()?;

    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    let answer = answer.trim();

    if !answer.is_empty() && !answer.eq_ignore_ascii_case("y") {
        eprintln!(
            "No config created. To get started, copy the example:\n  \
             mkdir -p {dir} && cp config/boxyncd.example.toml {path}",
            dir = path
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            path = path.display(),
        );
        return Ok(false);
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory: {}", parent.display()))?;
    }
    std::fs::write(path, EXAMPLE_CONFIG)
        .with_context(|| format!("Failed to write config: {}", path.display()))?;

    eprintln!("Config written to {}", path.display());
    eprintln!("Edit it to add your sync roots, then run `boxyncd auth`.");
    Ok(true)
}

/// Local paths of the sync roots in the config file, for `service install`.
/// Unlike `load_config` this needs no credentials and never prompts; a
/// missing or unreadable file yields an error the caller can report.
pub fn sync_root_paths(path: Option<&Path>) -> Result<Vec<PathBuf>> {
    #[derive(Deserialize)]
    struct Roots {
        #[serde(default)]
        sync: Vec<RootPath>,
    }
    #[derive(Deserialize)]
    struct RootPath {
        local_path: PathBuf,
    }
    let path = match path {
        Some(p) => p.to_path_buf(),
        None => default_config_path()?,
    };
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("Failed to read config file: {}", path.display()))?;
    let roots: Roots = toml::from_str(&content)
        .with_context(|| format!("Failed to parse config file: {}", path.display()))?;
    Ok(roots.sync.into_iter().map(|r| r.local_path).collect())
}

pub fn load_config(path: Option<&Path>) -> Result<Config> {
    let explicit_path = path.map(Path::to_path_buf);
    let path = match path {
        Some(p) => p.to_path_buf(),
        None => default_config_path()?,
    };

    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if offer_create_config(&path)? {
                std::process::exit(0);
            }
            anyhow::bail!("No config file — cannot continue.");
        }
        Err(e) => {
            return Err(e)
                .with_context(|| format!("Failed to read config file: {}", path.display()));
        }
    };

    let mut config: Config = toml::from_str(&content)
        .with_context(|| format!("Failed to parse config file: {}", path.display()))?;
    config.config_path = explicit_path;

    // Only require credentials in the config when no built-in values are available
    if config.auth.client_id.is_empty() && !has_builtin_credentials() {
        anyhow::bail!(
            "auth.client_id is empty and no built-in credentials are available.\n\
             Set client_id/client_secret in [auth] or use an official release build."
        );
    }
    if config.auth.client_secret.is_empty() && !has_builtin_credentials() {
        anyhow::bail!(
            "auth.client_secret is empty and no built-in credentials are available.\n\
             Set client_id/client_secret in [auth] or use an official release build."
        );
    }

    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_prefix_names_explicit_config() {
        let mut cfg = auth_only_config();
        assert_eq!(cfg.cli_prefix(), "boxyncd");
        cfg.config_path = Some(PathBuf::from("/opt/boxyncd/config.toml"));
        assert_eq!(cfg.cli_prefix(), "boxyncd -c /opt/boxyncd/config.toml");
    }
}
