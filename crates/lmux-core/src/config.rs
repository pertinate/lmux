use serde::Deserialize;

/// `~/.config/lmux/config.toml`. Every field is optional.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Monospace font family. Empty means "ask fontconfig".
    pub font_family: String,
    pub font_size: f32,
    /// Lines of scrollback per terminal.
    pub scrollback_lines: usize,
    /// Megabytes of raw output persisted per terminal.
    pub history_megabytes: usize,
    /// Shell to launch. Empty means `$SHELL`.
    pub shell: String,
    /// Send desktop notifications (via `notify-send`) for unseen notifications.
    pub desktop_notifications: bool,
    /// Let release builds ask GitHub whether there is a newer one.
    pub check_for_updates: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_family: String::new(),
            font_size: 14.0,
            scrollback_lines: 10_000,
            history_megabytes: 4,
            shell: String::new(),
            desktop_notifications: true,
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
}
