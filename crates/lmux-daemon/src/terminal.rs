//! One terminal: a PTY with a shell, plus a headless emulator that tracks its
//! screen so that queries get answered and the CLI can read it.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config as TermConfig, TermMode};
use alacritty_terminal::vte::ansi::{Processor, Rgb};
use alacritty_terminal::{Term, event};
use anyhow::{Context, Result};
use lmux_core::config::Config;
use lmux_core::model::Id;
use lmux_core::theme::Theme;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::history::{Frame, History};
use crate::osc::{Scanner, Seen};

/// Written after restored history. It undoes modes a dead program may have left
/// on (alternate screen, mouse reporting, …) without moving the cursor.
const RESTORE_RESET: &str = "\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\
    \x1b[?1006l\x1b[?2004l\x1b[?2026l\x1b[<99u\x1b[?1l\x1b>\x1b[?25h\x1b[0m\x1b(B\
    \x1b7\x1b[r\x1b8";

#[derive(Clone)]
pub struct Proxy(Sender<event::Event>);

impl EventListener for Proxy {
    fn send_event(&self, event: event::Event) {
        // The receiver lives as long as the terminal.
        let _ = self.0.send(event);
    }
}

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

pub struct Terminal {
    /// Colours to answer queries with. Terminals opened after a theme change
    /// get the new one; the rest keep theirs.
    theme: Theme,
    emulator: Term<Proxy>,
    events: Receiver<event::Event>,
    parser: Processor,
    scanner: Scanner,
    pub history: History,
    /// Bytes queued for the PTY; a thread writes them so callers never block.
    input: Sender<Vec<u8>>,
    master: Box<dyn MasterPty + Send>,
    pub pid: Option<u32>,
    #[cfg(windows)]
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
}

/// What processing some output asks the daemon to do.
#[derive(Default)]
pub struct Effects {
    pub title: Option<String>,
    pub notices: Vec<crate::osc::Notice>,
    pub statuses: Vec<crate::osc::Status>,
    pub status_notices: Vec<crate::osc::Notice>,
    /// An OSC 7501 support query is waiting for a reply.
    pub status_query: bool,
    pub cwd: Option<std::path::PathBuf>,
    /// `Some(None)` removes the progress bar.
    pub progress: Option<Option<f32>>,
}

/// The parts of a new terminal that run on their own threads.
pub struct Io {
    pub reader: Box<dyn Read + Send>,
    pub child: Box<dyn Child + Send + Sync>,
}

pub struct Launch<'a> {
    pub surface: Id,
    pub workspace: Id,
    pub cwd: &'a Path,
}

fn shell(config: &Config) -> String {
    if !config.shell.is_empty() {
        return config.shell.clone();
    }
    crate::platform::default_shell()
}

fn command(config: &Config, launch: &Launch) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(shell(config));
    crate::platform::prepare_shell(&mut cmd);
    let cwd: PathBuf = if launch.cwd.is_dir() {
        launch.cwd.into()
    } else {
        lmux_core::paths::home()
    };
    cmd.cwd(cwd);
    // Inherited from whichever terminal happened to start the daemon.
    for name in [
        "TMUX",
        "TMUX_PANE",
        "STY",
        "WINDOWID",
        "TERM_PROGRAM_VERSION",
        "KITTY_WINDOW_ID",
        "KITTY_PID",
        "ALACRITTY_WINDOW_ID",
        "KONSOLE_VERSION",
        "COLUMNS",
        "LINES",
    ] {
        cmd.env_remove(name);
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("TERM_PROGRAM", "lmux");
    cmd.env("LMUX_SOCKET_PATH", lmux_core::paths::socket_path());
    cmd.env("LMUX_SURFACE_ID", launch.surface.to_string());
    cmd.env("LMUX_WORKSPACE_ID", launch.workspace.to_string());
    // Make `lmux` callable even when it is not installed.
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let path = std::env::var_os("PATH").unwrap_or_default();
        if !std::env::split_paths(&path).any(|p| p == dir) {
            let paths = std::env::split_paths(&path).chain([dir.to_path_buf()]);
            if let Ok(joined) = std::env::join_paths(paths) {
                cmd.env("PATH", joined);
            }
        }
    }
    cmd
}

fn emulator(config: &Config, cols: u16, rows: u16) -> (Term<Proxy>, Receiver<event::Event>) {
    let (tx, rx) = channel();
    let term_config = TermConfig {
        scrolling_history: config.scrollback_lines,
        kitty_keyboard: false,
        ..Default::default()
    };
    let size = Size {
        cols: cols as usize,
        rows: rows as usize,
    };
    (Term::new(term_config, &size, Proxy(tx)), rx)
}

impl Terminal {
    /// Replays any saved history, then starts a shell.
    pub fn spawn(
        config: &Config,
        theme: Theme,
        launch: Launch,
        saved: Option<History>,
    ) -> Result<(Self, Io)> {
        let cap = config.history_megabytes.saturating_mul(1 << 20);
        let history = saved.unwrap_or_else(|| History::new(80, 24, cap));
        let (cols, rows) = history.size();

        let pty = native_pty_system()
            .openpty(PtySize {
                cols,
                rows,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("opening a pty")?;
        let child = pty
            .slave
            .spawn_command(command(config, &launch))
            .context("starting the shell")?;
        drop(pty.slave);
        let reader = pty.master.try_clone_reader()?;
        let mut writer = pty.master.take_writer()?;
        let (input, pending) = channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for bytes in pending {
                if writer.write_all(&bytes).is_err() {
                    break;
                }
            }
        });

        // Replay at each recorded size so line wrapping comes out the same.
        let first = history.frames().find_map(|f| match f {
            Frame::Resize { cols, rows } => Some((*cols, *rows)),
            Frame::Output(_) => None,
        });
        let (first_cols, first_rows) = first.unwrap_or((cols, rows));
        let (mut emulator, events) = emulator(config, first_cols, first_rows);
        let mut parser = Processor::new();
        for frame in history.frames() {
            match frame {
                Frame::Output(data) => parser.advance(&mut emulator, data),
                Frame::Resize { cols, rows } => emulator.resize(Size {
                    cols: *cols as usize,
                    rows: *rows as usize,
                }),
            }
        }
        parser.stop_sync(&mut emulator);
        // Replies to queries in old output must not reach the new shell.
        while events.try_recv().is_ok() {}

        let mut terminal = Self {
            theme,
            emulator,
            events,
            parser,
            scanner: Scanner::default(),
            history,
            input,
            master: pty.master,
            pid: child.process_id(),
            #[cfg(windows)]
            killer: child.clone_killer(),
        };
        if terminal.history.has_output() {
            terminal.feed_internal(RESTORE_RESET.as_bytes());
            if terminal.emulator.grid().cursor.point.column.0 > 0 {
                terminal.feed_internal(b"\r\n");
            }
            terminal.feed_internal(
                "\x1b[2m\u{2500}\u{2500} session restored \u{2500}\u{2500}\x1b[0m\r\n".as_bytes(),
            );
        }
        Ok((terminal, Io { reader, child }))
    }

    /// Output generated by lmux itself rather than the program.
    fn feed_internal(&mut self, data: &[u8]) {
        self.history.push_output(data);
        self.parser.advance(&mut self.emulator, data);
    }

    /// Processes output from the program.
    pub fn output(&mut self, data: &[u8]) -> Effects {
        self.history.push_output(data);
        self.parser.advance(&mut self.emulator, data);
        let mut effects = self.drain_events();
        for seen in self.scanner.feed(data) {
            match seen {
                Seen::Notice(n) => effects.notices.push(n),
                Seen::Status(s) => effects.statuses.push(s),
                Seen::Cwd(dir) => effects.cwd = Some(dir),
                Seen::Progress(p) => effects.progress = Some(p),
                Seen::StatusNotice(n) => effects.status_notices.push(n),
                Seen::Query => effects.status_query = true,
            }
        }
        effects
    }

    /// Ends a synchronized update that the program never finished.
    pub fn expire_sync(&mut self) -> Effects {
        if self
            .parser
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|t| t <= Instant::now())
        {
            self.parser.stop_sync(&mut self.emulator);
        }
        self.drain_events()
    }

    fn drain_events(&mut self) -> Effects {
        let mut effects = Effects::default();
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::PtyWrite(text) => self.write(text.into_bytes()),
                Event::ColorRequest(index, reply) => {
                    let color = self.emulator.colors()[index].unwrap_or_else(|| {
                        let c = self.theme.indexed(index);
                        Rgb {
                            r: (c >> 16) as u8,
                            g: (c >> 8) as u8,
                            b: c as u8,
                        }
                    });
                    self.write(reply(color).into_bytes());
                }
                Event::TextAreaSizeRequest(reply) => {
                    let size = WindowSize {
                        num_lines: self.emulator.screen_lines() as u16,
                        num_cols: self.emulator.columns() as u16,
                        cell_width: 8,
                        cell_height: 16,
                    };
                    self.write(reply(size).into_bytes());
                }
                Event::Title(title) => effects.title = Some(title),
                Event::ResetTitle => effects.title = Some(String::new()),
                _ => {}
            }
        }
        effects
    }

    pub fn write(&self, bytes: Vec<u8>) {
        // Fails only once the program has exited.
        let _ = self.input.send(bytes);
    }

    /// Returns false if the size is unchanged.
    pub fn resize(&mut self, cols: u16, rows: u16) -> bool {
        if self.history.size() == (cols, rows) {
            return false;
        }
        self.history.push_resize(cols, rows);
        self.emulator.resize(Size {
            cols: cols as usize,
            rows: rows as usize,
        });
        if let Err(err) = self.master.resize(PtySize {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        }) {
            eprintln!("lmuxd: resize failed: {err}");
        }
        true
    }

    pub fn app_cursor(&self) -> bool {
        self.emulator.mode().contains(TermMode::APP_CURSOR)
    }

    /// Whether something other than the shell is running in the foreground. Not
    /// known on Windows.
    pub fn busy(&self) -> bool {
        match (self.foreground_pid(), self.pid) {
            (Some(foreground), Some(shell)) => foreground != shell,
            _ => false,
        }
    }

    /// The process in the foreground, or the shell itself.
    pub fn foreground_pid(&self) -> Option<u32> {
        #[cfg(unix)]
        let leader = self
            .master
            .process_group_leader()
            .and_then(|p| u32::try_from(p).ok());
        #[cfg(windows)]
        let leader = None;
        leader.or(self.pid)
    }

    /// Ends the programs in the terminal, which is about to be discarded. The
    /// reader thread still holds the PTY open, so closing it is not enough.
    #[cfg(unix)]
    pub fn hang_up(self) {
        if let Some(pid) = self.pid.and_then(|p| i32::try_from(p).ok()) {
            // SAFETY: kill has no memory-safety preconditions.
            unsafe { libc::kill(-pid, libc::SIGHUP) };
        }
    }

    /// Ends the programs in the terminal, which is about to be discarded.
    #[cfg(windows)]
    pub fn hang_up(mut self) {
        // Fails only if the shell has already exited.
        let _ = self.killer.kill();
    }

    /// The text on screen, with wrapped lines rejoined and trailing blanks removed.
    pub fn text(&self, scrollback: bool) -> Vec<String> {
        let grid = self.emulator.grid();
        let top = if scrollback {
            -(grid.history_size() as i32)
        } else {
            0
        };
        let mut lines = Vec::new();
        let mut line = String::new();
        for row in top..grid.screen_lines() as i32 {
            let cells = &grid[Line(row)];
            for column in 0..grid.columns() {
                let cell = &cells[Column(column)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                // A tab is stored in its first cell, followed by spaces.
                line.push(if cell.c == '\t' { ' ' } else { cell.c });
                line.extend(cell.zerowidth().into_iter().flatten());
            }
            if !cells[Column(grid.columns() - 1)]
                .flags
                .contains(Flags::WRAPLINE)
            {
                line.truncate(line.trim_end().len());
                lines.push(std::mem::take(&mut line));
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }

    /// Discards scrollback and saved output, keeping what is on screen as plain
    /// text. Returns the escape sequence clients need to apply.
    pub fn clear_history(&mut self) -> &'static [u8] {
        const CLEAR: &[u8] = b"\x1b[3J";
        self.parser.advance(&mut self.emulator, CLEAR);
        let cursor = self.emulator.grid().cursor.point;
        let screen = self.text(false).join("\r\n");
        self.history.clear();
        let restore = format!(
            "{screen}\x1b[{};{}H",
            cursor.line.0 + 1,
            cursor.column.0 + 1
        );
        self.history.push_output(restore.as_bytes());
        CLEAR
    }
}
