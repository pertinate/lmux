//! Filesystem locations. Every one can be overridden so that several isolated
//! instances (e.g. tests) can run side by side.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// `%name%`, or `fallback` under the home directory if it is unset.
#[cfg(windows)]
fn app_data(name: &str, fallback: &str) -> PathBuf {
    env_path(name)
        .unwrap_or_else(|| home().join(fallback))
        .join("lmux")
}

pub fn socket_path() -> PathBuf {
    if let Some(path) = env_path("LMUX_SOCKET_PATH") {
        return path;
    }
    // Private to the user by inheritance from the profile directory.
    #[cfg(windows)]
    return app_data("LOCALAPPDATA", "AppData/Local").join("lmux.sock");
    // macOS has no runtime directory, and its socket paths must be short.
    #[cfg(unix)]
    match env_path("XDG_RUNTIME_DIR") {
        Some(dir) => dir.join("lmux/lmux.sock"),
        // SAFETY: getuid has no preconditions.
        None => PathBuf::from(format!("/tmp/lmux-{}/lmux.sock", unsafe { libc::getuid() })),
    }
}

pub fn data_dir() -> PathBuf {
    env_path("LMUX_DATA_DIR").unwrap_or_else(|| {
        #[cfg(windows)]
        return app_data("LOCALAPPDATA", "AppData/Local");
        #[cfg(unix)]
        env_path("XDG_DATA_HOME")
            .unwrap_or_else(|| home().join(".local/share"))
            .join("lmux")
    })
}

pub fn config_file() -> PathBuf {
    env_path("LMUX_CONFIG").unwrap_or_else(|| {
        #[cfg(windows)]
        return app_data("APPDATA", "AppData/Roaming").join("config.toml");
        #[cfg(unix)]
        env_path("XDG_CONFIG_HOME")
            .unwrap_or_else(|| home().join(".config"))
            .join("lmux/config.toml")
    })
}

/// Themes the user has written, one file each, beside the config file.
pub fn themes_dir() -> PathBuf {
    let mut dir = config_file();
    dir.pop();
    dir.push("themes");
    dir
}

/// Replaces a leading `~` with the home directory.
pub fn expand_home(path: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) if rest.as_os_str().is_empty() => home(),
        Ok(rest) => home().join(rest),
        Err(_) => path.into(),
    }
}

/// Creates `dir` readable only by the current user, and refuses to use a
/// directory owned by somebody else. Terminal history and the control socket
/// both live behind this check.
#[cfg(unix)]
pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let meta = std::fs::metadata(dir)?;
    // SAFETY: getuid has no preconditions.
    if meta.uid() != unsafe { libc::getuid() } {
        anyhow::bail!("{} is owned by another user", dir.display());
    }
    // It may have existed already with looser permissions.
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restricting {}", dir.display()))?;
    }
    Ok(())
}

/// Creates `dir`. The default locations are inside the user's profile, whose
/// access control keeps other users out.
#[cfg(windows)]
pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))
}
