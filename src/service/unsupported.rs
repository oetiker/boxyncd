//! Service commands on systems without systemd or SMF (macOS, for example).
//! The daemon itself runs there; only the service management is missing.

use std::path::Path;

use anyhow::{Result, bail};

fn unsupported() -> Result<()> {
    bail!(
        "boxyncd service is not supported on {}: it manages systemd (Linux) and SMF (illumos) services only; run `boxyncd start` from your own service manager instead",
        std::env::consts::OS
    )
}

pub fn install(_config_path: Option<&Path>) -> Result<()> {
    unsupported()
}

pub fn uninstall() -> Result<()> {
    unsupported()
}

pub fn status() -> Result<()> {
    unsupported()
}

pub fn log() -> Result<()> {
    unsupported()
}
