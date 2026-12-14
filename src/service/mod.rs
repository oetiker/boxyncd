#[cfg(any(target_os = "illumos", test))]
#[cfg_attr(not(target_os = "illumos"), allow(dead_code))]
mod smf;
#[cfg(target_os = "illumos")]
pub use smf::{install, log, status, uninstall};

#[cfg(not(target_os = "illumos"))]
mod systemd;
#[cfg(not(target_os = "illumos"))]
pub use systemd::{install, log, status, uninstall};
