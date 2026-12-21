//! Colours: the theme the app draws its interface with, and the palette its
//! terminals use. The daemon needs it too, to answer colour queries.
//!
//! The theme built in here is the default. Others are files of the same shape,
//! in `paths::themes_dir`, named by `config.theme`.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

/// `0xrrggbb`
pub type Color = u32;

/// The theme lmux starts with, and the one an unknown name falls back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    /// Colours programs ask for by index; see `indexed`.
    pub foreground: Color,
    pub background: Color,
    /// The cursor block, bar or underline.
    pub cursor: Color,
    /// Selected text.
    pub selection: Color,
    /// The sixteen ANSI colours, normal then bright.
    pub ansi: Ansi,
    /// The window behind everything.
    pub chrome: Color,
    /// Panels, dialogs and headers.
    pub panel: Color,
    pub hover: Color,
    pub selected: Color,
    pub border: Color,
    pub text: Color,
    /// Labels and hints.
    pub muted: Color,
    pub accent: Color,
    pub warning: Color,
    pub danger: Color,
    pub ok: Color,
}

/// The sixteen ANSI colours, normal then bright. Left out of a theme file, any
/// of them keeps its default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ansi {
    pub black: Color,
    pub red: Color,
    pub green: Color,
    pub yellow: Color,
    pub blue: Color,
    pub magenta: Color,
    pub cyan: Color,
    pub white: Color,
    pub bright_black: Color,
    pub bright_red: Color,
    pub bright_green: Color,
    pub bright_yellow: Color,
    pub bright_blue: Color,
    pub bright_magenta: Color,
    pub bright_cyan: Color,
    pub bright_white: Color,
}

impl Ansi {
    /// The colours by index, `black` first.
    pub fn array(self) -> [Color; 16] {
        [
            self.black,
            self.red,
            self.green,
            self.yellow,
            self.blue,
            self.magenta,
            self.cyan,
            self.white,
            self.bright_black,
            self.bright_red,
            self.bright_green,
            self.bright_yellow,
            self.bright_blue,
            self.bright_magenta,
            self.bright_cyan,
            self.bright_white,
        ]
    }
}

impl Default for Ansi {
    fn default() -> Self {
        Self {
            black: 0x22252b,
            red: 0xe5646e,
            green: 0x8fcf7a,
            yellow: 0xe5c06e,
            blue: 0x6ea8fe,
            magenta: 0xc58af9,
            cyan: 0x5fc9c4,
            white: 0xc3c7d1,
            bright_black: 0x5c6370,
            bright_red: 0xff7b85,
            bright_green: 0xa8e892,
            bright_yellow: 0xffd98a,
            bright_blue: 0x8fbfff,
            bright_magenta: 0xd9a8ff,
            bright_cyan: 0x7fe3de,
            bright_white: 0xf0f2f5,
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            foreground: 0xd4d7de,
            background: 0x16181d,
            cursor: 0x6ea8fe,
            selection: 0x33466b,
            ansi: Ansi::default(),
            chrome: 0x101216,
            panel: 0x1b1e25,
            hover: 0x1f232b,
            selected: 0x272d39,
            border: 0x2a2f39,
            text: 0xd4d7de,
            muted: 0x7f8696,
            accent: 0x6ea8fe,
            warning: 0xe5c06e,
            danger: 0xe5646e,
            ok: 0x8fcf7a,
        }
    }
}

impl Theme {
    /// The colour for an index as used by `alacritty_terminal`: 0–255 are the
    /// xterm palette, followed by the named special colours.
    pub fn indexed(self, index: usize) -> Color {
        let ansi = self.ansi.array();
        match index {
            0..=15 => ansi[index],
            16..=231 => {
                let n = index - 16;
                let level = |v: usize| if v == 0 { 0 } else { 55 + v as u32 * 40 };
                level(n / 36) << 16 | level(n / 6 % 6) << 8 | level(n % 6)
            }
            232..=255 => {
                let v = 8 + (index as u32 - 232) * 10;
                v << 16 | v << 8 | v
            }
            256 => self.foreground,
            257 => self.background,
            258 => self.cursor,
            // Dim variants of the eight normal colours.
            259..=266 => dim(ansi[index - 259]),
            267 => self.foreground,
            268 => dim(self.foreground),
            _ => self.foreground,
        }
    }

    /// A few of the colours, for showing a theme at a glance.
    pub fn preview(self) -> [Color; 4] {
        [self.background, self.text, self.accent, self.ansi.green]
    }
}

/// Two thirds of the way to black, as a dim cell asks for.
pub fn dim(color: Color) -> Color {
    let scale = |shift: u32| ((color >> shift & 0xff) * 2 / 3) << shift;
    scale(16) | scale(8) | scale(0)
}

/// Parses `#rrggbb`, in either case.
pub fn parse_color(text: &str) -> Option<Color> {
    let hex = text.strip_prefix('#')?;
    (hex.len() == 6)
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
}

/// Reads a theme, whose colours may be written as `#rrggbb` or as a number.
/// Anything left out keeps its default.
pub fn from_toml(text: &str) -> Result<Theme> {
    let given: toml::Value = toml::from_str(text).context("expected a table of colours")?;
    let mut merged = toml::Value::try_from(Theme::default())?;
    merge(&mut merged, given)?;
    if let Some(table) = merged.as_table_mut() {
        numbers(table)?;
    }
    let theme: Theme = Theme::deserialize(merged).context("invalid theme")?;
    Ok(theme)
}

/// Turns `"#rrggbb"` into the number it stands for, so that themes can be read
/// with the same code either way.
fn numbers(table: &mut toml::map::Map<String, toml::Value>) -> Result<()> {
    for (_, value) in table.iter_mut() {
        match value {
            toml::Value::String(text) => {
                let color =
                    parse_color(text).ok_or_else(|| anyhow!("expected #rrggbb, found {text:?}"))?;
                *value = toml::Value::Integer(color as i64);
            }
            toml::Value::Table(table) => numbers(table)?,
            _ => {}
        }
    }
    Ok(())
}

/// Overwrites `base` with `given`, table by table so that a theme can change
/// just the one colour it cares about.
fn merge(base: &mut toml::Value, given: toml::Value) -> Result<()> {
    let toml::Value::Table(given) = &given else {
        // A table where a colour belongs is left for the theme to complain of.
        *base = given;
        return Ok(());
    };
    let Some(base) = base.as_table_mut() else {
        // The default is a table, so this cannot happen.
        return Ok(());
    };
    for (key, value) in given.iter() {
        match base.entry(key.clone()) {
            toml::map::Entry::Occupied(mut entry) => merge(entry.get_mut(), value.clone())?,
            // Left in place, so that `deny_unknown_fields` names it.
            toml::map::Entry::Vacant(entry) => {
                entry.insert(value.clone());
            }
        }
    }
    Ok(())
}

/// The built-in theme, under the name a config may use for it.
pub const DEFAULT: &str = "default";

/// The names of the themes in `dir`, without their extension. A theme that does
/// not parse is still listed, so its problem can be seen and fixed.
pub fn available(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "toml"))
        .filter_map(|entry| {
            entry
                .path()
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    names
}

/// Reads the theme `name` from `dir`. A file of the built-in theme's own name
/// stands in for it; any other missing file is an error.
pub fn read(dir: &Path, name: &str) -> Result<Theme> {
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        bail!("{name:?} is not a theme name");
    }
    let path = dir.join(format!("{name}.toml"));
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && name == DEFAULT => {
            return Ok(Theme::default());
        }
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    from_toml(&text).with_context(|| format!("invalid theme {}", path.display()))
}

/// The theme `name` asks for. An empty name or one that cannot be read gives
/// the built-in theme, and the last says why on stderr.
pub fn resolve(name: &str) -> Theme {
    let (theme, problem) = resolve_quietly(name);
    if let Some(problem) = problem {
        eprintln!("lmux: {problem}");
    }
    theme
}

/// As `resolve`, but hands the problem back instead of printing it.
pub fn resolve_quietly(name: &str) -> (Theme, Option<String>) {
    if name.is_empty() {
        return (Theme::default(), None);
    }
    match read(&crate::paths::themes_dir(), name) {
        Ok(theme) => (theme, None),
        Err(err) => (Theme::default(), Some(format!("{err:#}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_theme_may_change_only_what_it_names() {
        let theme = from_toml(
            r##"
            background = "#101010"
            [ansi]
            red = "#ff0000"
            green = 65280
            "##,
        )
        .unwrap();
        let default = Theme::default();
        assert_eq!(theme.background, 0x101010);
        assert_eq!(theme.ansi.red, 0xff0000);
        assert_eq!(theme.ansi.green, 0x00ff00);
        // Everything else is untouched.
        assert_eq!(theme.foreground, default.foreground);
        assert_eq!(theme.ansi.blue, default.ansi.blue);
        assert_eq!(theme.accent, default.accent);
    }

    #[test]
    fn a_theme_that_does_not_make_sense_is_refused() {
        for text in [
            "background = 1.5",        // not a colour
            "background = \"#zzzz\"",  // not a colour either
            "backround = \"#101010\"", // a key that does not exist
            "[ansi]\nnde = \"#ff0000\"",
            "this is not toml",
        ] {
            let err = from_toml(text).unwrap_err().to_string();
            assert!(!err.is_empty(), "{text}");
        }
    }

    #[test]
    fn colours_read_either_way() {
        assert_eq!(parse_color("#6EA8FE"), Some(0x6ea8fe));
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("6ea8fe"), None);
        let theme = from_toml("cursor = \"#ffffff\"").unwrap();
        assert_eq!(theme.cursor, 0xffffff);
    }

    #[test]
    fn indexes_reach_the_theme() {
        let theme = from_toml(
            r##"
            foreground = "#eeeeee"
            [ansi]
            blue = "#0000ff"
            "##,
        )
        .unwrap();
        assert_eq!(theme.indexed(4), 0x0000ff);
        assert_eq!(theme.indexed(256), 0xeeeeee);
        assert_eq!(theme.indexed(257), Theme::default().background);
        assert_eq!(theme.indexed(259), dim(Theme::default().ansi.black));
        // The xterm cube and greyscale are computed, not stored.
        assert_eq!(theme.indexed(16), 0x000000);
        assert_eq!(theme.indexed(21), 0x0000ff);
        assert_eq!(theme.indexed(231), 0xffffff);
        assert_eq!(theme.indexed(232), 0x080808);
        assert_eq!(theme.indexed(255), 0xee_ee_ee);
    }

    #[test]
    fn lists_the_themes_a_directory_holds() {
        let dir = std::env::temp_dir().join(format!("lmux-themes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("night.toml"), "[ansi]\nred = \"#ff0000\"\n").unwrap();
        std::fs::write(dir.join("broken.toml"), "nonsense = true\n").unwrap();
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        assert_eq!(available(&dir), ["broken", "night"]);
        assert!(read(&dir, "night").is_ok());
        assert!(read(&dir, "broken").is_err());
        assert!(read(&dir, "../escape").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
