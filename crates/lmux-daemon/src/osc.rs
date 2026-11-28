//! Watches terminal output for notification escape sequences, which the
//! emulator ignores: OSC 9, OSC 777 and OSC 99 (kitty).

/// Longer sequences are discarded.
const MAX: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub subtitle: Option<String>,
    pub body: String,
}

#[derive(Default)]
enum Parse {
    #[default]
    Ground,
    Escape,
    Osc,
    OscEscape,
}

#[derive(Default)]
pub struct Scanner {
    state: Parse,
    buffer: Vec<u8>,
    /// A kitty notification still being assembled.
    kitty: Option<(String, Notice)>,
}

impl Scanner {
    /// Consumes output, which may split a sequence at any byte.
    pub fn feed(&mut self, data: &[u8]) -> Vec<Notice> {
        let mut found = Vec::new();
        for &byte in data {
            match (&self.state, byte) {
                (Parse::Ground, 0x1b) => self.state = Parse::Escape,
                (Parse::Ground, _) => {}
                (Parse::Escape, b']') => {
                    self.buffer.clear();
                    self.state = Parse::Osc;
                }
                (Parse::Escape, 0x1b) => {}
                (Parse::Escape, _) => self.state = Parse::Ground,
                (Parse::Osc, 0x07) => {
                    self.state = Parse::Ground;
                    found.extend(self.dispatch());
                }
                (Parse::Osc, 0x1b) => self.state = Parse::OscEscape,
                (Parse::Osc, 0x18 | 0x1a) => self.state = Parse::Ground,
                (Parse::Osc, _) if self.buffer.len() >= MAX => self.state = Parse::Ground,
                (Parse::Osc, byte) => self.buffer.push(byte),
                (Parse::OscEscape, b'\\') => {
                    self.state = Parse::Ground;
                    found.extend(self.dispatch());
                }
                (Parse::OscEscape, b']') => {
                    self.buffer.clear();
                    self.state = Parse::Osc;
                }
                (Parse::OscEscape, _) => self.state = Parse::Ground,
            }
        }
        found
    }

    fn dispatch(&mut self) -> Option<Notice> {
        let text = String::from_utf8_lossy(&self.buffer).into_owned();
        let (code, rest) = text.split_once(';')?;
        match code {
            // "9;4;…" is ConEmu's progress report, not a message.
            "9" if !rest.is_empty() && rest != "4" && !rest.starts_with("4;") => Some(Notice {
                title: String::new(),
                subtitle: None,
                body: rest.to_string(),
            }),
            "777" => {
                let rest = rest.strip_prefix("notify;")?;
                let (title, body) = rest.split_once(';').unwrap_or((rest, ""));
                Some(Notice {
                    title: title.to_string(),
                    subtitle: None,
                    body: body.to_string(),
                })
            }
            "99" => self.kitty(rest),
            _ => None,
        }
    }

    fn kitty(&mut self, rest: &str) -> Option<Notice> {
        let (meta, payload) = rest.split_once(';')?;
        let (mut id, mut part, mut done, mut base64) = ("", "title", true, false);
        for pair in meta.split(':') {
            match pair.split_once('=') {
                Some(("i", v)) => id = v,
                Some(("p", v)) => part = v,
                Some(("d", v)) => done = v != "0",
                Some(("e", v)) => base64 = v == "1",
                _ => {}
            }
        }
        let payload = if base64 {
            String::from_utf8_lossy(&lmux_core::protocol::decode_bytes(payload).ok()?).into_owned()
        } else {
            payload.to_string()
        };
        let mut notice = match self.kitty.take() {
            Some((pending, notice)) if pending == id => notice,
            _ => Notice {
                title: String::new(),
                subtitle: None,
                body: String::new(),
            },
        };
        let target = match part {
            "title" => Some(&mut notice.title),
            "subtitle" => Some(notice.subtitle.get_or_insert_default()),
            "body" => Some(&mut notice.body),
            // Capability queries, close requests, icons.
            _ => return None,
        };
        if let Some(target) = target
            && target.len() < MAX
        {
            target.push_str(&payload);
        }
        if done {
            Some(notice)
        } else {
            self.kitty = Some((id.to_string(), notice));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(title: &str, body: &str) -> Notice {
        Notice {
            title: title.into(),
            subtitle: None,
            body: body.into(),
        }
    }

    #[test]
    fn recognises_sequences_split_across_reads() {
        let mut s = Scanner::default();
        let input = b"hi\x1b]777;notify;Build;done; really\x07 and \x1b]9;ping\x1b\\";
        let found: Vec<_> = input.iter().flat_map(|&b| s.feed(&[b])).collect();
        assert_eq!(found, [notice("Build", "done; really"), notice("", "ping")]);
    }

    #[test]
    fn ignores_progress_and_titles() {
        let mut s = Scanner::default();
        assert!(s.feed(b"\x1b]9;4;1;50\x07\x1b]0;title\x07").is_empty());
    }

    #[test]
    fn assembles_kitty_parts() {
        let mut s = Scanner::default();
        assert!(s.feed(b"\x1b]99;i=1:d=0;Agent\x1b\\").is_empty());
        let found = s.feed(b"\x1b]99;i=1:d=1:p=body:e=1;aGVsbG8=\x1b\\");
        assert_eq!(found, [notice("Agent", "hello")]);
    }
}
