//! Translating key presses into the bytes a terminal program expects.

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

/// Parses `enter`, `ctrl+c`, `alt-shift-tab`, … into a key name and modifiers.
pub fn parse(spec: &str) -> Option<(String, Mods)> {
    let mut mods = Mods::default();
    let mut rest = spec;
    while let Some(split) = rest
        .find(['+', '-'])
        .filter(|&i| i > 0 && i + 1 < rest.len())
    {
        match rest[..split].to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "c" => mods.ctrl = true,
            "alt" | "meta" | "m" => mods.alt = true,
            "shift" | "s" => mods.shift = true,
            _ => return None,
        }
        rest = &rest[split + 1..];
    }
    if rest.is_empty() {
        return None;
    }
    let key = if rest.chars().count() == 1 {
        rest.to_string()
    } else {
        match rest.to_ascii_lowercase().as_str() {
            "return" => "enter".into(),
            "esc" => "escape".into(),
            "del" => "delete".into(),
            "pgup" | "page_up" => "pageup".into(),
            "pgdn" | "page_down" => "pagedown".into(),
            other => other.to_string(),
        }
    };
    Some((key, mods))
}

/// Encodes a key. `app_cursor` is the terminal's application cursor mode.
/// Returns `None` for key names it does not know.
pub fn encode(key: &str, mods: Mods, app_cursor: bool) -> Option<Vec<u8>> {
    // xterm modifier parameter.
    let modifier = 1 + mods.shift as u8 + 2 * mods.alt as u8 + 4 * mods.ctrl as u8;
    let cursor = |letter: char| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{letter}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    };
    let tilde = |code: u8| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[{code};{modifier}~").into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        }
    };
    let ss3 = |letter: char| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{letter}").into_bytes()
        } else {
            format!("\x1bO{letter}").into_bytes()
        }
    };
    let prefixed = |bytes: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        if mods.alt {
            out.push(0x1b);
        }
        out.extend_from_slice(bytes);
        out
    };
    Some(match key {
        "enter" if mods.shift && !mods.ctrl => b"\x1b\r".to_vec(),
        "enter" => prefixed(b"\r"),
        "tab" if mods.shift => b"\x1b[Z".to_vec(),
        "tab" => prefixed(b"\t"),
        "escape" => prefixed(b"\x1b"),
        "backspace" if mods.ctrl => prefixed(b"\x08"),
        "backspace" => prefixed(b"\x7f"),
        "space" if mods.ctrl => prefixed(b"\0"),
        "space" => prefixed(b" "),
        "up" => cursor('A'),
        "down" => cursor('B'),
        "right" => cursor('C'),
        "left" => cursor('D'),
        "home" => cursor('H'),
        "end" => cursor('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => ss3('P'),
        "f2" => ss3('Q'),
        "f3" => ss3('R'),
        "f4" => ss3('S'),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        _ => {
            let mut chars = key.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            return encode_char(c, mods);
        }
    })
}

/// A single character with modifiers.
pub fn encode_char(c: char, mods: Mods) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    if mods.alt {
        out.push(0x1b);
    }
    if mods.ctrl {
        let byte = match c.to_ascii_lowercase() {
            c @ 'a'..='z' => c as u8 - b'a' + 1,
            '@' | '2' | ' ' => 0,
            '[' | '3' => 27,
            '\\' | '4' => 28,
            ']' | '5' => 29,
            '^' | '6' => 30,
            '_' | '/' | '7' | '-' => 31,
            '?' | '8' => 127,
            _ => return None,
        };
        out.push(byte);
    } else {
        let c = if mods.shift {
            c.to_ascii_uppercase()
        } else {
            c
        };
        out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(spec: &str) -> Vec<u8> {
        let (key, mods) = parse(spec).unwrap();
        encode(&key, mods, false).unwrap()
    }

    #[test]
    fn named_and_control_keys() {
        assert_eq!(run("enter"), b"\r");
        assert_eq!(run("ctrl+c"), b"\x03");
        assert_eq!(run("Ctrl-D"), b"\x04");
        assert_eq!(run("up"), b"\x1b[A");
        assert_eq!(run("ctrl+right"), b"\x1b[1;5C");
        assert_eq!(run("shift+tab"), b"\x1b[Z");
        assert_eq!(run("alt+b"), b"\x1bb");
        assert_eq!(run("-"), b"-");
        assert_eq!(encode("up", Mods::default(), true).unwrap(), b"\x1bOA");
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(parse("hyper+x").is_none());
        assert!(encode("nonsense", Mods::default(), false).is_none());
    }
}
