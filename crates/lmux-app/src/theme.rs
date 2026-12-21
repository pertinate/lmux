use gpui::{App, Context, Global, Hsla, SharedString, rgb};
use lmux_core::config::Config;

pub use lmux_core::theme::{Color, Theme, parse_color};

/// A theme colour, for GPUI.
pub fn color(value: Color) -> Hsla {
    rgb(value).into()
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
    /// Colours to draw with.
    pub theme: Theme,
    /// Why the theme is not the one the config asks for, if it is not.
    pub theme_error: Option<SharedString>,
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
        let (theme, theme_error) = lmux_core::theme::resolve_quietly(&config.theme);
        Self {
            font_family: font_family.into(),
            icon_font: icon_font(installed_fonts),
            font_size,
            default_font_size: font_size,
            scrollback_lines: config.scrollback_lines,
            check_for_updates: config.check_for_updates,
            theme,
            theme_error: theme_error.map(SharedString::from),
            config: config.clone(),
        }
    }
}

/// The theme in effect, from any GPUI context. Read it as `cx.theme()`.
pub trait ThemeAccess {
    fn theme(&self) -> Theme;
}

impl ThemeAccess for App {
    fn theme(&self) -> Theme {
        self.global::<Settings>().theme
    }
}

impl<T> ThemeAccess for Context<'_, T> {
    fn theme(&self) -> Theme {
        self.global::<Settings>().theme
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
