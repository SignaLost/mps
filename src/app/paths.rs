//! Where mps keeps things: its config folder, the home folder, the XDG folders.

use std::path::PathBuf;

pub(in crate) fn config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("MPS_CONFIG_DIR") {
        return PathBuf::from(d);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    base.join("mps")
}

/// mps itself, to start again as a helper: what's running, also after an update has put another in its place
pub(in crate) const ITSELF: &str = "/proc/self/exe";

pub(in crate) fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub(in crate) fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| home().join(fallback)).join("mps")
}
