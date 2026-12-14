#[cfg(any(target_os = "illumos", test))]
#[cfg_attr(not(target_os = "illumos"), allow(dead_code))]
mod smf;
#[cfg(target_os = "illumos")]
pub use smf::{install, log, status, uninstall};

#[cfg(target_os = "linux")]
mod systemd;
#[cfg(target_os = "linux")]
pub use systemd::{install, log, status, uninstall};

#[cfg(not(any(target_os = "linux", target_os = "illumos")))]
mod unsupported;
#[cfg(not(any(target_os = "linux", target_os = "illumos")))]
pub use unsupported::{install, log, status, uninstall};
