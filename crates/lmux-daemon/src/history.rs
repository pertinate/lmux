//! A terminal's raw output, bounded in size and persisted to disk.
//!
//! Storing the byte stream (with the sizes it was produced at) means that
//! replaying it into a fresh emulator reproduces the screen exactly, colours,
//! modes and all.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

/// Consecutive output is merged into frames no larger than this, which also
/// sets the granularity of trimming.
const CHUNK: usize = 64 * 1024;

const TAG_OUTPUT: u8 = 1;
const TAG_RESIZE: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Output(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

#[derive(Debug)]
pub struct History {
    /// Always begins with a `Resize`.
    frames: VecDeque<Frame>,
    bytes: usize,
    cap: usize,
    /// Encoded frames not yet written to disk.
    pending: Vec<u8>,
    file_len: u64,
    /// The file no longer matches and must be rewritten.
    rewrite: bool,
}

fn encode(out: &mut Vec<u8>, frame: &Frame) {
    let mut put = |tag: u8, payload: &[u8]| {
        out.push(tag);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
    };
    match frame {
        Frame::Output(data) => put(TAG_OUTPUT, data),
        Frame::Resize { cols, rows } => {
            let [a, b] = cols.to_le_bytes();
            let [c, d] = rows.to_le_bytes();
            put(TAG_RESIZE, &[a, b, c, d]);
        }
    }
}

impl History {
    pub fn new(cols: u16, rows: u16, cap: usize) -> Self {
        let mut history = Self {
            frames: VecDeque::new(),
            bytes: 0,
            cap: cap.max(4 * CHUNK),
            pending: Vec::new(),
            file_len: 0,
            rewrite: true,
        };
        history.frames.push_back(Frame::Resize { cols, rows });
        history
    }

    /// Reads a history file. A truncated tail (from a crash mid-write) is dropped.
    pub fn load(path: &Path, cap: usize) -> Option<Self> {
        let mut data = Vec::new();
        File::open(path).ok()?.read_to_end(&mut data).ok()?;
        let mut history: Option<History> = None;
        let mut rest = data.as_slice();
        while rest.len() >= 5 {
            let len = u32::from_le_bytes(rest[1..5].try_into().ok()?) as usize;
            let Some(payload) = rest.get(5..5 + len) else {
                break;
            };
            match (rest[0], &mut history) {
                (TAG_RESIZE, history) if len == 4 => {
                    let cols = u16::from_le_bytes([payload[0], payload[1]]);
                    let rows = u16::from_le_bytes([payload[2], payload[3]]);
                    match history {
                        Some(h) => h.push_resize(cols, rows),
                        None => *history = Some(History::new(cols, rows, cap)),
                    }
                }
                (TAG_OUTPUT, Some(h)) => h.push_output(payload),
                _ => break,
            }
            rest = &rest[5 + len..];
        }
        let mut history = history?;
        // Start from a clean file so a damaged tail cannot corrupt appends.
        history.pending.clear();
        history.rewrite = true;
        Some(history)
    }

    pub fn frames(&self) -> impl Iterator<Item = &Frame> {
        self.frames.iter()
    }

    /// The most recent terminal size.
    pub fn size(&self) -> (u16, u16) {
        self.frames
            .iter()
            .rev()
            .find_map(|f| match f {
                Frame::Resize { cols, rows } => Some((*cols, *rows)),
                Frame::Output(_) => None,
            })
            .unwrap_or((80, 24))
    }

    pub fn has_output(&self) -> bool {
        self.bytes > 0
    }

    pub fn push_output(&mut self, data: &[u8]) {
        for part in data.chunks(CHUNK) {
            encode(&mut self.pending, &Frame::Output(part.to_vec()));
            self.bytes += part.len();
            match self.frames.back_mut() {
                Some(Frame::Output(last)) if last.len() + part.len() <= CHUNK => {
                    last.extend_from_slice(part)
                }
                _ => self.frames.push_back(Frame::Output(part.to_vec())),
            }
        }
        self.trim();
        self.bound_pending();
    }

    /// Output faster than the disk is flushed would otherwise pile up. Past
    /// this point the file gets rewritten from the (bounded) frames anyway.
    fn bound_pending(&mut self) {
        if self.pending.len() > 2 * self.cap {
            self.rewrite = true;
        }
        if self.rewrite {
            self.pending = Vec::new();
        }
    }

    pub fn push_resize(&mut self, cols: u16, rows: u16) {
        let frame = Frame::Resize { cols, rows };
        encode(&mut self.pending, &frame);
        match self.frames.back_mut() {
            // Nothing was drawn at the previous size.
            Some(last @ Frame::Resize { .. }) => *last = frame,
            _ => self.frames.push_back(frame),
        }
    }

    fn trim(&mut self) {
        if self.bytes <= self.cap {
            return;
        }
        let mut size = None;
        while self.bytes > self.cap {
            match self.frames.pop_front() {
                Some(Frame::Output(data)) => self.bytes -= data.len(),
                Some(resize) => size = Some(resize),
                None => break,
            }
        }
        while let Some(Frame::Resize { .. }) = self.frames.front() {
            size = self.frames.pop_front();
        }
        // Resume at a line boundary rather than inside an escape sequence.
        if let Some(Frame::Output(data)) = self.frames.front_mut()
            && let Some(newline) = data.iter().position(|&b| b == b'\n')
        {
            data.drain(..=newline);
            self.bytes -= newline + 1;
        }
        // `size` is set: the front frame was a resize.
        if let Some(size) = size {
            self.frames.push_front(size);
        }
    }

    /// Drops all output, keeping only the current size.
    pub fn clear(&mut self) {
        let (cols, rows) = self.size();
        self.frames.clear();
        self.frames.push_back(Frame::Resize { cols, rows });
        self.bytes = 0;
        self.pending.clear();
        self.rewrite = true;
    }

    /// Appends new output to `path`, compacting once the file has grown to
    /// twice the cap.
    pub fn flush(&mut self, path: &Path) -> std::io::Result<()> {
        if !self.rewrite && self.pending.is_empty() {
            return Ok(());
        }
        if self.rewrite || self.file_len + self.pending.len() as u64 > 2 * self.cap as u64 {
            let mut data = Vec::with_capacity(self.bytes + 64);
            for frame in &self.frames {
                encode(&mut data, frame);
            }
            // No fsync: this runs under the daemon's lock, and losing the last
            // moments of scrollback to a power cut is acceptable.
            replace_file(path, &data, false)?;
            self.file_len = data.len() as u64;
            self.rewrite = false;
        } else {
            let mut file = File::options().append(true).open(path)?;
            // A partial append would misalign later frames.
            if let Err(err) = file.write_all(&self.pending) {
                self.rewrite = true;
                return Err(err);
            }
            self.file_len += self.pending.len() as u64;
        }
        self.pending.clear();
        Ok(())
    }
}

/// Replaces a file readable only by the current user, never leaving it half-written.
pub fn replace_file(path: &Path, data: &[u8], sync: bool) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut options = File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(data)?;
    if sync {
        file.sync_data()?;
    }
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("lmux-history-{}-{name}", std::process::id()))
    }

    fn output(h: &History) -> Vec<u8> {
        h.frames()
            .filter_map(|f| match f {
                Frame::Output(d) => Some(d.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn round_trips_through_appends() {
        let path = temp("roundtrip");
        let mut h = History::new(80, 24, 1 << 20);
        h.push_output(b"one\r\n");
        h.flush(&path).unwrap();
        h.push_resize(100, 30);
        h.push_output(b"two\r\n");
        h.flush(&path).unwrap();
        let loaded = History::load(&path, 1 << 20).unwrap();
        assert_eq!(loaded.frames, h.frames);
        assert_eq!(loaded.size(), (100, 30));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn trimming_keeps_the_size_and_the_newest_whole_lines() {
        let mut h = History::new(90, 20, 0);
        let line = [vec![b'x'; 999], vec![b'\n']].concat();
        for _ in 0..1000 {
            h.push_output(&line);
        }
        h.push_output(b"last\n");
        assert!(h.bytes <= h.cap);
        assert_eq!(h.size(), (90, 20));
        assert!(matches!(h.frames.front(), Some(Frame::Resize { .. })));
        let out = output(&h);
        assert_eq!(out.len(), h.bytes);
        assert!(out.starts_with(b"xxx") && out.ends_with(b"last\n"));
    }

    #[test]
    fn a_flood_does_not_accumulate_unflushed() {
        let path = temp("flood");
        let mut h = History::new(80, 24, 0);
        h.flush(&path).unwrap();
        for _ in 0..1000 {
            h.push_output(&[b'z'; 4096]);
        }
        assert!(h.pending.len() <= 2 * h.cap);
        h.flush(&path).unwrap();
        assert_eq!(output(&History::load(&path, 0).unwrap()).len(), h.bytes);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_truncated_file_still_loads() {
        let path = temp("truncated");
        let mut h = History::new(80, 24, 1 << 20);
        h.push_output(b"kept");
        h.flush(&path).unwrap();
        h.push_resize(81, 25);
        h.push_output(&[b'y'; 100]);
        h.flush(&path).unwrap();
        let data = std::fs::read(&path).unwrap();
        std::fs::write(&path, &data[..data.len() - 10]).unwrap();
        let loaded = History::load(&path, 1 << 20).unwrap();
        assert_eq!(output(&loaded), b"kept");
        std::fs::remove_file(path).unwrap();
    }
}
