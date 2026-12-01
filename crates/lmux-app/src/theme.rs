use gpui::{Global, Hsla, SharedString, rgb};
use lmux_core::config::Config;

pub const CHROME: u32 = 0x101216;
pub const PANEL: u32 = 0x1b1e25;
pub const HOVER: u32 = 0x1f232b;
pub const SELECTED: u32 = 0x272d39;
pub const BORDER: u32 = 0x2a2f39;
pub const TEXT: u32 = 0xd4d7de;
pub const MUTED: u32 = 0x7f8696;
pub const ACCENT: u32 = 0x6ea8fe;
pub const WARNING: u32 = 0xe5c06e;
pub const DANGER: u32 = 0xe5646e;
pub const OK: u32 = 0x8fcf7a;

pub fn color(value: u32) -> Hsla {
    rgb(value).into()
}

/// Parses `#rrggbb`.
pub fn parse_color(text: &str) -> Option<u32> {
    let hex = text.strip_prefix('#')?;
    (hex.len() == 6)
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
}

/// Display settings shared by every terminal.
pub struct Settings {
    pub font_family: SharedString,
    /// An installed Nerd Font, for the icons the chosen font lacks.
    pub icon_font: Option<String>,
    pub font_size: f32,
    pub default_font_size: f32,
    pub scrollback_lines: usize,
    pub check_for_updates: bool,
    /// The settings as saved, for editing.
    pub config: Config,
}

impl Global for Settings {}

impl Settings {
    pub fn new(config: &Config, installed_fonts: &[String]) -> Self {
        let font_family = if config.font_family.is_empty() {
            system_monospace()
        } else {
            config.font_family.clone()
        };
        let font_size = config.font_size.clamp(6.0, 72.0);
        Self {
            font_family: font_family.into(),
            icon_font: icon_font(installed_fonts),
            font_size,
            default_font_size: font_size,
            scrollback_lines: config.scrollback_lines,
            check_for_updates: config.check_for_updates,
            config: config.clone(),
        }
    }
}

/// The Nerd Font best suited to supply icons. Any of them has the full set; the
/// symbols-only and single-width ones fit a cell best.
fn icon_font(installed: &[String]) -> Option<String> {
    installed
        .iter()
        .filter_map(|name| {
            let mono = name.ends_with("Nerd Font Mono") || name.ends_with(" NFM");
            let nerd = mono || name.contains("Nerd Font") || name.ends_with(" NF");
            let rank = (!name.starts_with("Symbols Nerd Font"), !mono);
            nerd.then_some((rank, name))
        })
        .min()
        .map(|(_, name)| name.clone())
}

/// What fontconfig considers the monospace font.
#[cfg(target_os = "linux")]
fn system_monospace() -> String {
    std::process::Command::new("fc-match")
        .args(["-f", "%{family[0]}", "monospace"])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "DejaVu Sans Mono".into())
}

/// A monospace font that ships with the system.
#[cfg(not(target_os = "linux"))]
fn system_monospace() -> String {
    if cfg!(target_os = "macos") {
        "Menlo".into()
    } else {
        "Consolas".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_a_font_for_icons() {
        let pick = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|&n| n.into()).collect();
            icon_font(&names)
        };
        assert_eq!(pick(&["Menlo", "Monaco"]), None);
        assert_eq!(
            pick(&["Hack Nerd Font", "Menlo", "Hack Nerd Font Mono"]).unwrap(),
            "Hack Nerd Font Mono"
        );
        assert_eq!(
            pick(&["Hack Nerd Font Mono", "Symbols Nerd Font"]).unwrap(),
            "Symbols Nerd Font"
        );
        assert_eq!(pick(&["CaskaydiaCove NF"]).unwrap(), "CaskaydiaCove NF");
    }
}
