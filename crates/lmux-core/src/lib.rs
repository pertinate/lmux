//! Types shared by the lmux daemon, CLI and GUI.

pub mod client;
pub mod config;
pub mod ipc;
pub mod keys;
pub mod model;
pub mod palette;
pub mod paths;
pub mod protocol;

/// The version of this build. Release builds are numbered by CI, which sets
/// `LMUX_VERSION`; other builds report the version in `Cargo.toml`.
pub const VERSION: &str = match option_env!("LMUX_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// Whether CI built this as a release.
pub const IS_RELEASE: bool = option_env!("LMUX_VERSION").is_some();
