//! The colour theme. The daemon needs it too, to answer colour queries.

/// `0xrrggbb`
pub type Color = u32;

pub const FOREGROUND: Color = 0xd4d7de;
pub const BACKGROUND: Color = 0x16181d;
pub const CURSOR: Color = 0x6ea8fe;
pub const SELECTION: Color = 0x33466b;

/// The 16 ANSI colours: normal then bright.
pub const ANSI: [Color; 16] = [
    0x22252b, 0xe5646e, 0x8fcf7a, 0xe5c06e, 0x6ea8fe, 0xc58af9, 0x5fc9c4, 0xc3c7d1, 0x5c6370,
    0xff7b85, 0xa8e892, 0xffd98a, 0x8fbfff, 0xd9a8ff, 0x7fe3de, 0xf0f2f5,
];

/// The default colour for an index as used by `alacritty_terminal`: 0–255 are
/// the xterm palette, followed by the named special colours.
pub fn indexed(index: usize) -> Color {
    match index {
        0..=15 => ANSI[index],
        16..=231 => {
            let n = index - 16;
            let level = |v: usize| if v == 0 { 0 } else { 55 + v as u32 * 40 };
            level(n / 36) << 16 | level(n / 6 % 6) << 8 | level(n % 6)
        }
        232..=255 => {
            let v = 8 + (index as u32 - 232) * 10;
            v << 16 | v << 8 | v
        }
        256 => FOREGROUND,
        257 => BACKGROUND,
        258 => CURSOR,
        // Dim variants of the eight normal colours.
        259..=266 => dim(ANSI[index - 259]),
        267 => FOREGROUND,
        268 => dim(FOREGROUND),
        _ => FOREGROUND,
    }
}

pub fn dim(color: Color) -> Color {
    let scale = |shift: u32| ((color >> shift & 0xff) * 2 / 3) << shift;
    scale(16) | scale(8) | scale(0)
}
