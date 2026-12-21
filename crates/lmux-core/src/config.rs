use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;
pub use toml_edit::Value;

/// `~/.config/lmux/config.toml`. Every field is optional.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Monospace font family. Empty means "ask fontconfig".
    pub font_family: String,
    /// Theme to draw with: the built-in `default`, or the name of a file in
    /// `paths::themes_dir`. Empty means the default.
    pub theme: String,
    pub font_size: f32,
    /// Lines of scrollback per terminal.
    pub scrollback_lines: usize,
    /// Megabytes of raw output persisted per terminal.
    pub history_megabytes: usize,
    /// Shell to launch. Empty means `$SHELL`.
    pub shell: String,
    /// Send desktop notifications (via `notify-send`) for unseen notifications.
    pub desktop_notifications: bool,
    /// Seconds a pop-up stays inside the app; 0 keeps it until dismissed.
    pub notification_seconds: u64,
    /// Raise notifications from the OSC 9, 777 and 99 escape sequences.
    pub osc_notifications: bool,
    /// Follow the shell's working directory from OSC 7.
    pub osc_cwd: bool,
    /// Show progress bars from OSC 9;4.
    pub osc_progress: bool,
    /// Act on programs reporting their status with OSC 7501: status entries,
    /// progress, notifications and answering support queries.
    pub program_status: bool,
    /// Let release builds ask GitHub whether there is a newer one.
    pub check_for_updates: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_family: String::new(),
            theme: String::new(),
            font_size: 14.0,
            scrollback_lines: 10_000,
            history_megabytes: 4,
            shell: String::new(),
            desktop_notifications: true,
            notification_seconds: 8,
            osc_notifications: true,
            osc_cwd: true,
            osc_progress: true,
            program_status: true,
            check_for_updates: true,
        }
    }
}

impl Config {
    /// Loads the user's config, falling back to defaults (with a message on
    /// stderr) if it is invalid.
    pub fn load() -> Self {
        let path = crate::paths::config_file();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        toml::from_str(&text).unwrap_or_else(|err| {
            eprintln!("lmux: ignoring invalid {}: {err}", path.display());
            Self::default()
        })
    }

    /// Changes one setting in the user's config file, keeping the rest of it as
    /// written. `None` returns the setting to its default.
    pub fn store(key: &str, value: Option<Value>) -> Result<()> {
        store_in(&crate::paths::config_file(), key, value)
    }
}

fn store_in(path: &Path, key: &str, value: Option<Value>) -> Result<()> {
    // Write through a link, as set up by dotfile managers.
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    // A file that is being ignored as invalid is for its owner to fix.
    toml::from_str::<Config>(&text).with_context(|| format!("{} is invalid", path.display()))?;
    let mut document: toml_edit::DocumentMut = text.parse()?;
    match value {
        Some(mut value) => {
            // Keep any comment trailing the old value.
            if let Some(old) = document.get(key).and_then(|item| item.as_value()) {
                *value.decor_mut() = old.decor().clone();
            }
            document[key] = toml_edit::Item::Value(value);
        }
        None => {
            document.remove(key);
        }
    }
    let new = document.to_string();
    toml::from_str::<Config>(&new).with_context(|| format!("invalid value for {key}"))?;
    let parent = path.parent().context("config file has no directory")?;
    std::fs::create_dir_all(parent)?;
    let temporary = path.with_extension("toml.new");
    std::fs::File::create(&temporary)
        .and_then(|mut file| file.write_all(new.as_bytes()))
        .and_then(|()| std::fs::rename(&temporary, &path))
        .with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storing_keeps_the_rest_of_the_file() {
        let root = std::env::temp_dir().join(format!("lmux-config-{}", std::process::id()));
        let path = root.join("lmux/config.toml");
        store_in(&path, "font_size", Some(15.0.into())).unwrap();
        std::fs::write(
            &path,
            "# mine\nfont_size = 15.0 # big\nshell = \"/bin/sh\"\n",
        )
        .unwrap();
        store_in(&path, "font_size", Some(16.0.into())).unwrap();
        store_in(&path, "shell", None).unwrap();
        store_in(&path, "desktop_notifications", Some(false.into())).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# mine\nfont_size = 16.0 # big\ndesktop_notifications = false\n"
        );

        assert!(store_in(&path, "scrollback_lines", Some("many".into())).is_err());
        std::fs::write(&path, "typo = 1\n").unwrap();
        assert!(store_in(&path, "font_size", Some(12.0.into())).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "typo = 1\n");
        std::fs::remove_dir_all(root).unwrap();
    }
}
