//! Watches terminal output for escape sequences the emulator ignores: the
//! notifications OSC 9, OSC 777 and OSC 99 (kitty), progress (OSC 9;4), the
//! working directory (OSC 7) and the program status protocol, OSC 7501.

use std::collections::BTreeMap;

/// Longer sequences are discarded.
const MAX: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub subtitle: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    /// Removes records rather than describing one.
    Clear,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::Working => "working",
            Phase::Done => "done",
            Phase::Blocked => "blocked",
            Phase::Error => "error",
            Phase::Clear => "clear",
        }
    }
}

/// One program status record, as it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Names the record: its `id`, else the program, else `status`.
    pub key: String,
    pub state: Phase,
    pub kind: Option<String>,
    pub progress: Option<u8>,
    pub title: String,
    pub msg: String,
}

/// Something found in the output.
#[derive(Debug, PartialEq)]
pub enum Seen {
    Notice(Notice),
    /// A notification raised by an OSC 7501 report.
    StatusNotice(Notice),
    Status(Status),
    /// A support query, which wants a reply.
    Query,
    /// The shell's working directory (OSC 7).
    Cwd(std::path::PathBuf),
    /// ConEmu-style progress (OSC 9;4): a fraction, or `None` to remove it.
    Progress(Option<f32>),
}

/// What to answer an OSC 7501 query with.
pub const QUERY_REPLY: &[u8] =
    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

/// Reports longer than this are discarded.
const MAX_REPORT: usize = 4096;

#[derive(Clone)]
struct Record {
    state: Phase,
    app: String,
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
    /// Live program status records by `id` (the root is "").
    records: BTreeMap<String, Record>,
}

impl Scanner {
    /// Consumes output, which may split a sequence at any byte.
    pub fn feed(&mut self, data: &[u8]) -> Vec<Seen> {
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

    fn dispatch(&mut self) -> Vec<Seen> {
        let text = String::from_utf8_lossy(&self.buffer).into_owned();
        let Some((code, rest)) = text.split_once(';') else {
            return Vec::new();
        };
        match code {
            "7501" => return self.status(rest, text.len()),
            "7" => return cwd(rest).map(Seen::Cwd).into_iter().collect(),
            "9" if rest == "4" || rest.starts_with("4;") => {
                return progress(rest).map(Seen::Progress).into_iter().collect();
            }
            // A new prompt means whatever was running or waiting is gone.
            "133" if rest.starts_with('A') => return self.prompt(),
            _ => {}
        }
        self.notice(code, rest)
            .map(Seen::Notice)
            .into_iter()
            .collect()
    }

    fn notice(&mut self, code: &str, rest: &str) -> Option<Notice> {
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

    /// Handles OSC 7501, the program status protocol.
    fn status(&mut self, rest: &str, len: usize) -> Vec<Seen> {
        if rest == "?" {
            return vec![Seen::Query];
        }
        if len > MAX_REPORT {
            return Vec::new();
        }
        let mut fields: BTreeMap<&str, &str> = BTreeMap::new();
        for pair in rest.split(':') {
            if let Some((key, value)) = pair.split_once('=')
                && !key.is_empty()
                && key.bytes().all(|b| b.is_ascii_lowercase())
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b))
            {
                fields.insert(key, value);
            }
        }
        let state = match fields.get("state").copied() {
            Some("idle") => Phase::Idle,
            Some("working") => Phase::Working,
            Some("done") => Phase::Done,
            Some("blocked") => Phase::Blocked,
            Some("error") => Phase::Error,
            Some("clear") => Phase::Clear,
            _ => return Vec::new(),
        };
        let id = fields.get("id").copied().unwrap_or("");
        if !id.is_empty() && !valid_id(id) {
            return Vec::new();
        }
        if state == Phase::Clear {
            return self.clear(id);
        }
        let app = fields.get("app").copied().unwrap_or("");
        if app.len() > 32 {
            return Vec::new();
        }
        let (Some(title), Some(msg)) = (
            text_field(&fields, "title", 192),
            text_field(&fields, "msg", 2048),
        ) else {
            return Vec::new();
        };
        let kind = fields
            .get("kind")
            .copied()
            .filter(|k| state == Phase::Blocked && matches!(*k, "permission" | "question" | "auth"))
            .map(str::to_string);
        let progress = fields
            .get("progress")
            .and_then(|p| p.parse::<u8>().ok())
            .filter(|p| *p <= 100 && matches!(state, Phase::Working | Phase::Blocked));

        // A record without an app takes its nearest parent's.
        let app = if app.is_empty() {
            let mut parent = id;
            loop {
                parent = parent.rsplit_once('/').map_or("", |(p, _)| p);
                if let Some(r) = self.records.get(parent)
                    && !r.app.is_empty()
                {
                    break r.app.clone();
                }
                if parent.is_empty() {
                    break String::new();
                }
            }
        } else {
            app.to_string()
        };
        let key = match (id.is_empty(), app.is_empty()) {
            (false, _) => id.to_string(),
            (true, false) => app.clone(),
            (true, true) => "status".to_string(),
        };

        let previous = self.records.insert(
            id.to_string(),
            Record {
                state,
                app: app.clone(),
            },
        );
        let mut found = vec![Seen::Status(Status {
            key,
            state,
            kind: kind.clone(),
            progress,
            title: title.clone(),
            msg: msg.clone(),
        })];
        let fresh = previous.is_none_or(|p| p.state != state);
        if fresh && matches!(state, Phase::Blocked | Phase::Done | Phase::Error) {
            let stock = match (state, kind.as_deref()) {
                (Phase::Blocked, Some("permission")) => "Needs permission",
                (Phase::Blocked, Some("question")) => "Has a question",
                (Phase::Blocked, Some("auth")) => "Needs authentication",
                (Phase::Blocked, _) => "Needs your attention",
                (Phase::Error, _) => "Failed",
                _ => "Finished",
            };
            found.push(Seen::StatusNotice(Notice {
                title: if title.is_empty() { app } else { title },
                subtitle: None,
                body: if msg.is_empty() {
                    stock.to_string()
                } else {
                    msg
                },
            }));
        }
        found
    }

    /// Removes the record named `id` and everything beneath it; all with no id.
    fn clear(&mut self, id: &str) -> Vec<Seen> {
        let below = format!("{id}/");
        let gone: Vec<String> = self
            .records
            .keys()
            .filter(|k| id.is_empty() || *k == id || k.starts_with(&below))
            .cloned()
            .collect();
        self.drop_records(gone)
    }

    /// Working and blocked records describe a live program, which a prompt ends.
    fn prompt(&mut self) -> Vec<Seen> {
        let gone: Vec<String> = self
            .records
            .iter()
            .filter(|(_, r)| matches!(r.state, Phase::Working | Phase::Blocked))
            .map(|(k, _)| k.clone())
            .collect();
        self.drop_records(gone)
    }

    fn drop_records(&mut self, ids: Vec<String>) -> Vec<Seen> {
        ids.into_iter()
            .filter_map(|id| {
                let record = self.records.remove(&id)?;
                let key = match (id.is_empty(), record.app.is_empty()) {
                    (false, _) => id,
                    (true, false) => record.app,
                    (true, true) => "status".to_string(),
                };
                Some(Seen::Status(Status {
                    key,
                    state: Phase::Clear,
                    kind: None,
                    progress: None,
                    title: String::new(),
                    msg: String::new(),
                }))
            })
            .collect()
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

/// Parses `4;state;percent`: 0 removes, 1 sets, 2 is an error, 3 has no
/// percentage, 4 is paused.
fn progress(rest: &str) -> Option<Option<f32>> {
    let mut parts = rest.split(';').skip(1);
    let state = parts.next().unwrap_or("0");
    let percent = parts
        .next()
        .and_then(|p| p.parse::<f32>().ok())
        .map(|p| (p / 100.0).clamp(0.0, 1.0));
    match state {
        "0" => Some(None),
        "1" | "2" | "4" => Some(Some(percent.unwrap_or(0.0))),
        // Indeterminate: there is nothing to fill in.
        "3" => Some(None),
        _ => None,
    }
}

/// Parses `file://host/path` from OSC 7, for directories on this machine.
fn cwd(uri: &str) -> Option<std::path::PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    let local = host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || std::fs::read_to_string("/proc/sys/kernel/hostname")
            .is_ok_and(|h| h.trim().eq_ignore_ascii_case(host));
    if !local {
        return None;
    }
    let mut bytes = Vec::with_capacity(path.len());
    let raw = path.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && let Some(hex) = path.get(i + 1..i + 3)
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            bytes.push(b);
            i += 3;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(bytes).ok()?;
    // "/C:/dir" on Windows.
    let path = match path.as_bytes() {
        [b'/', d, b':', ..] if d.is_ascii_alphabetic() => &path[1..],
        _ => &path,
    };
    let path = std::path::PathBuf::from(path);
    (path.is_absolute() || cfg!(windows)).then_some(path)
}

fn valid_id(id: &str) -> bool {
    id.len() <= 128
        && id.split('/').count() <= 8
        && id.split('/').all(|seg| {
            (1..=32).contains(&seg.len())
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
        })
}

/// A base64 text field, or `Some("")` when absent. `None` means the report is
/// invalid. Bidi overrides and invisible formatting characters are stripped.
fn text_field(fields: &BTreeMap<&str, &str>, name: &str, max: usize) -> Option<String> {
    let Some(raw) = fields.get(name) else {
        return Some(String::new());
    };
    let bytes = lmux_core::protocol::decode_bytes(raw).ok()?;
    if bytes.len() > max {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    if text.chars().any(char::is_control) {
        return None;
    }
    Some(
        text.chars()
            .filter(|c| {
                !matches!(*c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
            })
            .collect(),
    )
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
        assert_eq!(
            found,
            [
                Seen::Notice(notice("Build", "done; really")),
                Seen::Notice(notice("", "ping"))
            ]
        );
    }

    #[test]
    fn does_not_notify_for_progress_or_titles() {
        let mut s = Scanner::default();
        let found = s.feed(b"\x1b]9;4;1;50\x07\x1b]0;title\x07");
        assert!(found.iter().all(|f| !matches!(f, Seen::Notice(_))));
    }

    #[test]
    fn assembles_kitty_parts() {
        let mut s = Scanner::default();
        assert!(s.feed(b"\x1b]99;i=1:d=0;Agent\x1b\\").is_empty());
        let found = s.feed(b"\x1b]99;i=1:d=1:p=body:e=1;aGVsbG8=\x1b\\");
        assert_eq!(found, [Seen::Notice(notice("Agent", "hello"))]);
    }

    fn statuses(found: &[Seen]) -> Vec<&Status> {
        found
            .iter()
            .filter_map(|s| {
                if let Seen::Status(s) = s {
                    Some(s)
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn reports_program_status() {
        let mut s = Scanner::default();
        // msg = "Syncing" in base64
        let found = s.feed(b"\x1b]7501;state=working:app=rsync:progress=40:msg=U3luY2luZw==\x1b\\");
        let [st] = statuses(&found)[..] else { panic!() };
        assert_eq!(
            (st.key.as_str(), st.state, st.progress),
            ("rsync", Phase::Working, Some(40))
        );
        assert_eq!(st.msg, "Syncing");
        assert_eq!(found.len(), 1, "working does not notify");

        let found = s.feed(b"\x1b]7501;state=done:app=rsync\x07");
        assert!(found.contains(&Seen::StatusNotice(notice("rsync", "Finished"))));
        // Repeating a state does not notify again.
        assert_eq!(s.feed(b"\x1b]7501;state=done:app=rsync\x07").len(), 1);
    }

    #[test]
    fn discards_bad_reports() {
        let mut s = Scanner::default();
        assert!(s.feed(b"\x1b]7501;state=sleeping\x07").is_empty());
        assert!(s.feed(b"\x1b]7501;app=x\x07").is_empty());
        assert!(s.feed(b"\x1b]7501;state=done:msg=a=b=c\x07").is_empty());
        assert!(s.feed(b"\x1b]7501;state=done:id=a//b\x07").is_empty());
    }

    #[test]
    fn clears_records_and_ends_them_at_a_prompt() {
        let mut s = Scanner::default();
        s.feed(b"\x1b]7501;state=working:id=a/b\x07\x1b]7501;state=working:id=a\x07");
        s.feed(b"\x1b]7501;state=done:id=c\x07");
        let found = s.feed(b"\x1b]7501;state=clear:id=a\x07");
        assert_eq!(statuses(&found).len(), 2);
        s.feed(b"\x1b]7501;state=working:id=d\x07");
        let found = s.feed(b"\x1b]133;A\x07");
        let cleared = statuses(&found);
        assert_eq!(cleared.len(), 1, "done records survive a prompt");
        assert_eq!(cleared[0].key, "d");
    }

    #[test]
    fn answers_queries() {
        let mut s = Scanner::default();
        assert_eq!(s.feed(b"\x1b]7501;?\x1b\\"), [Seen::Query]);
    }

    #[test]
    fn reads_the_working_directory() {
        let mut s = Scanner::default();
        let found = s.feed(b"\x1b]7;file:///tmp/a%20b\x07");
        assert_eq!(found, [Seen::Cwd("/tmp/a b".into())]);
        let found = s.feed(b"\x1b]7;file://localhost/srv\x1b\\");
        assert_eq!(found, [Seen::Cwd("/srv".into())]);
        assert!(s.feed(b"\x1b]7;file://some.remote.host/srv\x07").is_empty());
    }

    #[test]
    fn reads_conemu_progress() {
        let mut s = Scanner::default();
        assert_eq!(s.feed(b"\x1b]9;4;1;50\x07"), [Seen::Progress(Some(0.5))]);
        assert_eq!(s.feed(b"\x1b]9;4;0\x07"), [Seen::Progress(None)]);
        assert_eq!(s.feed(b"\x1b]9;4;3\x07"), [Seen::Progress(None)]);
    }
}
