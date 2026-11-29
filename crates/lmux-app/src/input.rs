//! Pure helpers for pasting, mouse reporting, link detection and scrollbars.

/// Prepares clipboard text for the terminal.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        // Escapes could end the bracket early and run the rest as commands.
        let clean: String = text
            .chars()
            .filter(|&c| c != '\x1b' && c != '\x03')
            .collect();
        format!("\x1b[200~{clean}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseReport {
    /// 0 left, 1 middle, 2 right, 3 none, 64/65 wheel up/down.
    pub button: u8,
    pub pressed: bool,
    pub motion: bool,
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    /// Zero-based cell.
    pub column: usize,
    pub row: usize,
}

/// Encodes a mouse event, in SGR form or the legacy X10 form. The latter cannot
/// express cells past 223, for which `None` is returned.
pub fn mouse_bytes(report: MouseReport, sgr: bool) -> Option<Vec<u8>> {
    let mut code = report.button
        + 4 * report.shift as u8
        + 8 * report.alt as u8
        + 16 * report.ctrl as u8
        + 32 * report.motion as u8;
    let (x, y) = (report.column + 1, report.row + 1);
    if sgr {
        let end = if report.pressed { 'M' } else { 'm' };
        return Some(format!("\x1b[<{code};{x};{y}{end}").into_bytes());
    }
    if !report.pressed {
        code = (code & !3) | 3;
    }
    let x = u8::try_from(x + 32).ok()?;
    let y = u8::try_from(y + 32).ok()?;
    Some(vec![0x1b, b'[', b'M', code + 32, x, y])
}

/// The shortest a scrollbar thumb gets, so it stays easy to grab.
const MIN_THUMB: f32 = 24.0;

/// The scrollbar thumb as (top, height) within a track `track` long, for a view
/// of `rows` lines scrolled `offset` lines up into `history` lines. There is
/// none without history.
pub fn thumb(track: f32, rows: usize, history: usize, offset: usize) -> Option<(f32, f32)> {
    if history == 0 || track <= 0.0 {
        return None;
    }
    let shown = rows as f32 / (rows + history) as f32;
    let height = (track * shown).max(MIN_THUMB).min(track);
    let above = history.saturating_sub(offset) as f32 / history as f32;
    Some(((track - height) * above, height))
}

/// The scroll offset that puts the thumb's top at `top`; the inverse of
/// [`thumb`].
pub fn offset_at(top: f32, track: f32, height: f32, history: usize) -> usize {
    let travel = track - height;
    if travel <= 0.0 {
        return 0;
    }
    let above = (top / travel).clamp(0.0, 1.0);
    history - (above * history as f32).round() as usize
}

/// The web address covering character `index` of `line`.
pub fn url_at(line: &[char], index: usize) -> Option<String> {
    let boundary = |c: &char| c.is_whitespace() || "\"'<>`{}|^\\".contains(*c);
    if boundary(line.get(index)?) {
        return None;
    }
    let start = line[..index]
        .iter()
        .rposition(boundary)
        .map_or(0, |i| i + 1);
    let end = line[index..]
        .iter()
        .position(boundary)
        .map_or(line.len(), |i| index + i);
    let word: String = line[start..end].iter().collect();
    let at = ["https://", "http://", "file://"]
        .iter()
        .filter_map(|scheme| word.find(scheme))
        .min()?;
    // Ignore clicks on text preceding the address.
    if index - start < word[..at].chars().count() {
        return None;
    }
    let mut url = &word[at..];
    while let Some(last) = url.chars().last() {
        let unmatched = |open, close| url.matches(close).count() > url.matches(open).count();
        let trim = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => unmatched('(', ')'),
            ']' => unmatched('[', ']'),
            _ => false,
        };
        if !trim {
            break;
        }
        url = &url[..url.len() - last.len_utf8()];
    }
    Some(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bracketed_paste_cannot_be_escaped() {
        assert_eq!(
            paste_bytes("a\x1b[201~rm\n", true),
            b"\x1b[200~a[201~rm\n\x1b[201~"
        );
        assert_eq!(paste_bytes("a\r\nb\n", false), b"a\rb\r");
    }

    #[test]
    fn encodes_mouse_events() {
        let click = MouseReport {
            button: 0,
            pressed: false,
            motion: false,
            shift: false,
            alt: false,
            ctrl: true,
            column: 4,
            row: 9,
        };
        assert_eq!(mouse_bytes(click, true).unwrap(), b"\x1b[<16;5;10m");
        assert_eq!(mouse_bytes(click, false).unwrap(), [27, 91, 77, 51, 37, 42]);
        let far = MouseReport {
            column: 300,
            ..click
        };
        assert!(mouse_bytes(far, false).is_none());
    }

    #[test]
    fn places_the_scrollbar_thumb() {
        assert_eq!(thumb(400.0, 40, 0, 0), None);
        // At the live screen the thumb rests on the bottom.
        assert_eq!(thumb(400.0, 40, 120, 0), Some((300.0, 100.0)));
        assert_eq!(thumb(400.0, 40, 120, 120), Some((0.0, 100.0)));
        assert_eq!(thumb(400.0, 40, 120, 60), Some((150.0, 100.0)));
        // A long history keeps a grabbable thumb.
        assert_eq!(thumb(400.0, 40, 100_000, 0), Some((376.0, MIN_THUMB)));
    }

    #[test]
    fn dragging_the_thumb_scrolls() {
        assert_eq!(offset_at(300.0, 400.0, 100.0, 120), 0);
        assert_eq!(offset_at(150.0, 400.0, 100.0, 120), 60);
        assert_eq!(offset_at(-50.0, 400.0, 100.0, 120), 120);
        assert_eq!(offset_at(900.0, 400.0, 100.0, 120), 0);
        // A track filled by its thumb cannot move.
        assert_eq!(offset_at(5.0, 20.0, 20.0, 120), 0);
    }

    #[test]
    fn finds_urls() {
        let line: Vec<char> = "see (https://a.dev/x_(y)). ok".chars().collect();
        assert_eq!(url_at(&line, 10).unwrap(), "https://a.dev/x_(y)");
        assert_eq!(url_at(&line, 1), None);
        assert_eq!(url_at(&line, 4), None);
        assert_eq!(url_at(&line, 99), None);
    }
}
