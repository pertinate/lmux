//! One terminal on screen: a local emulator fed by the daemon, its painting,
//! and keyboard and mouse input.

use std::ops::Range;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config as TermConfig, TermMode, viewport_to_point};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor};
use gpui::{
    App, BorderStyle, Bounds, ClipboardItem, Context, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, Font, FontFallbacks, FontFeatures,
    FontStyle, FontWeight, Hsla, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollEvent, ShapedLine,
    StrikethroughStyle, Task, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, actions,
    canvas, div, fill, font, outline, point, prelude::*, px, size,
};
use lmux_core::keys::{self, Mods};
use lmux_core::model::Id;
use lmux_core::protocol::{Command, encode_bytes};

use crate::backend::Backend;
use crate::input::{self, MouseReport};
use crate::theme::{Settings, Theme, ThemeAccess, color};

actions!(
    terminal,
    [
        Copy,
        Paste,
        ScrollPageUp,
        ScrollPageDown,
        ScrollToTop,
        ScrollToBottom
    ]
);

const PADDING: f32 = 4.0;
/// Width kept at the right edge for the scrollbar, whether or not it shows, so
/// that its appearing does not resize the terminal.
const SCROLLBAR: f32 = 10.0;
/// How long a new size must hold before the program is told.
/// How far the pointer must move from where the middle button went down before
/// that is a scroll rather than a paste.
const PAN_DEAD_ZONE: f32 = 6.0;
const PAN_TICK: Duration = Duration::from_millis(30);
/// Lines per second for each line height the pointer is beyond the dead zone,
/// and the most.
const PAN_SPEED: f32 = 8.0;
const PAN_MAX: f32 = 120.0;

/// A middle button held down in the text: a click pastes, a drag scrolls.
struct Pan {
    origin: Point<Pixels>,
    position: Point<Pixels>,
    modifiers: Modifiers,
    cell: (usize, usize),
    /// The pointer has left the dead zone, so releasing does not paste.
    moved: bool,
    /// Unapplied lines.
    pending: f32,
}

const RESIZE_DELAY: Duration = Duration::from_millis(60);

#[derive(Clone)]
pub struct Proxy(Sender<Event>);

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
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

/// Where the grid was last painted.
#[derive(Clone, Copy)]
struct Geometry {
    /// The whole element, grid and scrollbar.
    bounds: Bounds<Pixels>,
    origin: Point<Pixels>,
    cell: gpui::Size<Pixels>,
}

/// The user clicked into this terminal.
pub struct Activated;

pub struct TerminalView {
    id: Id,
    backend: Backend,
    focus: FocusHandle,
    term: Term<Proxy>,
    events: Receiver<Event>,
    parser: Processor,
    /// The size last asked of the daemon, or about to be.
    requested: Option<(u16, u16)>,
    /// A delayed resize; replacing it cancels it.
    resize: Option<Task<()>>,
    geometry: Option<Geometry>,
    /// A drag that is selecting text.
    selecting: bool,
    /// A button held while the program is receiving mouse events.
    reporting: Option<u8>,
    last_report: Option<(usize, usize)>,
    /// While the scrollbar thumb is dragged: how far below its top it was
    /// grabbed.
    grabbed: Option<f32>,
    /// The pointer is over the scrollbar.
    over_scrollbar: bool,
    /// Unconsumed scroll distance, in lines.
    scroll: f32,
    pan: Option<Pan>,
    /// Scrolls while the pointer is held away from where `pan` began.
    pan_ticker: Option<Task<()>>,
    /// Text being composed by an input method.
    marked: String,
}

impl EventEmitter<Activated> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn emulator(size: Size, scrollback: usize) -> (Term<Proxy>, Receiver<Event>) {
    let (tx, rx) = channel();
    let config = TermConfig {
        scrolling_history: scrollback,
        kitty_keyboard: false,
        ..Default::default()
    };
    (Term::new(config, &size, Proxy(tx)), rx)
}

/// A cell's colours and decorations, as painted.
#[derive(Clone, Copy, PartialEq)]
struct Style {
    fg: u32,
    bold: bool,
    italic: bool,
    underline: bool,
    undercurl: bool,
    strikeout: bool,
}

/// Text sharing a row, starting at `column`.
struct Segment {
    row: usize,
    column: usize,
    text: String,
    runs: Vec<(usize, Style)>,
}

struct Painted {
    backgrounds: Vec<(Bounds<Pixels>, Hsla)>,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    cursor: Option<(Bounds<Pixels>, CursorShape)>,
    /// The character under a block cursor, drawn over it.
    cursor_text: Option<(Point<Pixels>, ShapedLine)>,
    scrollbar: Option<(Bounds<Pixels>, Hsla)>,
    line_height: Pixels,
}

impl TerminalView {
    pub fn new(id: Id, backend: Backend, cx: &mut Context<Self>) -> Self {
        let scrollback = cx.global::<Settings>().scrollback_lines;
        let (term, events) = emulator(Size { cols: 80, rows: 24 }, scrollback);
        backend.send(Command::Attach { surface: id });
        Self {
            id,
            backend,
            focus: cx.focus_handle(),
            term,
            events,
            parser: Processor::new(),
            requested: None,
            resize: None,
            geometry: None,
            selecting: false,
            pan: None,
            pan_ticker: None,
            reporting: None,
            last_report: None,
            grabbed: None,
            over_scrollbar: false,
            scroll: 0.0,
            marked: String::new(),
        }
    }

    /// Forgets everything; the history is about to be replayed.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        let scrollback = cx.global::<Settings>().scrollback_lines;
        (self.term, self.events) = emulator(Size { cols: 80, rows: 24 }, scrollback);
        self.parser = Processor::new();
        self.requested = None;
        self.resize = None;
        cx.notify();
    }

    pub fn resized(&mut self, cols: u16, rows: u16, cx: &mut Context<Self>) {
        self.term.resize(Size {
            cols: cols.max(2) as usize,
            rows: rows.max(1) as usize,
        });
        cx.notify();
    }

    pub fn output(&mut self, data: &[u8], cx: &mut Context<Self>) {
        let was_syncing = self.parser.sync_timeout().sync_timeout().is_some();
        self.parser.advance(&mut self.term, data);
        // Don't leave the screen frozen if a synchronized update never ends.
        if !was_syncing && let Some(deadline) = self.parser.sync_timeout().sync_timeout() {
            let wait = deadline.saturating_duration_since(Instant::now());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                this.update(cx, |this, cx| {
                    if this
                        .parser
                        .sync_timeout()
                        .sync_timeout()
                        .is_some_and(|t| t <= Instant::now())
                    {
                        this.parser.stop_sync(&mut this.term);
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        // The daemon answers queries; only local effects are handled here.
        while let Ok(event) = self.events.try_recv() {
            if let Event::ClipboardStore(_, text) = event {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
        cx.notify();
    }

    /// Asks for a new grid size. The local grid follows when the daemon echoes
    /// it, keeping it in step with the output stream.
    fn request_size(&mut self, size: (u16, u16), cx: &mut Context<Self>) {
        // The first size goes at once so a new view fills immediately.
        let delay = self.requested.map(|_| RESIZE_DELAY);
        self.requested = Some(size);
        let (backend, surface) = (self.backend.clone(), self.id);
        let send = move || {
            backend.send(Command::Resize {
                surface,
                cols: size.0,
                rows: size.1,
            })
        };
        match delay {
            None => send(),
            Some(delay) => {
                self.resize = Some(cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(delay).await;
                    send();
                }));
            }
        }
    }

    fn write(&self, bytes: Vec<u8>) {
        self.backend.send(Command::Input {
            surface: self.id,
            data: encode_bytes(&bytes),
        });
    }

    /// Input from the user: return to the live screen.
    fn type_bytes(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        self.term.selection = None;
        self.term.scroll_display(Scroll::Bottom);
        self.write(bytes);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let m = key.modifiers;
        if m.platform {
            return;
        }
        let mods = Mods {
            ctrl: m.control,
            alt: m.alt,
            shift: m.shift,
        };
        let printable = key.key == "space" || key.key.chars().count() == 1;
        // Plain typing arrives through the input handler instead.
        if printable && !m.control && !m.alt {
            return;
        }
        let app_cursor = self.term.mode().contains(TermMode::APP_CURSOR);
        let bytes = match key.key_char.as_deref() {
            // Alt with Shift or a non-ASCII layout: prefix what would be typed.
            Some(typed) if printable && m.alt && !m.control => {
                Some([b"\x1b", typed.as_bytes()].concat())
            }
            _ => keys::encode(&key.key, mods, app_cursor),
        };
        if let Some(bytes) = bytes {
            self.type_bytes(bytes, cx);
            cx.stop_propagation();
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.term.selection_to_string().filter(|t| !t.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        self.paste_text(text, cx);
    }

    fn paste_text(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        if let Some(text) = text {
            let bracketed = self.term.mode().contains(TermMode::BRACKETED_PASTE);
            self.type_bytes(input::paste_bytes(&text, bracketed), cx);
        }
    }

    fn scroll_by(&mut self, scroll: Scroll, cx: &mut Context<Self>) {
        self.term.scroll_display(scroll);
        cx.notify();
    }

    /// The viewport cell under `position`, and which half of it.
    fn cell_at(&self, position: Point<Pixels>) -> Option<(usize, usize, Side)> {
        let g = self.geometry?;
        let x = f32::from(position.x - g.origin.x) / f32::from(g.cell.width);
        let y = f32::from(position.y - g.origin.y) / f32::from(g.cell.height);
        let column = (x.max(0.0) as usize).min(self.term.columns() - 1);
        let row = (y.max(0.0) as usize).min(self.term.screen_lines() - 1);
        let side = if x - column as f32 > 0.5 {
            Side::Right
        } else {
            Side::Left
        };
        Some((column, row, side))
    }

    fn grid_point(&self, column: usize, row: usize) -> GridPoint {
        viewport_to_point(
            self.term.grid().display_offset(),
            GridPoint::new(row, Column(column)),
        )
    }

    /// The thumb as (top, height), relative to the top of the element.
    fn thumb(&self) -> Option<(f32, f32)> {
        let track = f32::from(self.geometry?.bounds.size.height);
        let grid = self.term.grid();
        input::thumb(
            track,
            grid.screen_lines(),
            grid.history_size(),
            grid.display_offset(),
        )
    }

    /// Whether `position` is on a scrollbar that is showing.
    fn on_scrollbar(&self, position: Point<Pixels>) -> bool {
        self.thumb().is_some()
            && self.geometry.is_some_and(|g| {
                g.bounds.contains(&position) && position.x >= g.bounds.right() - px(SCROLLBAR)
            })
    }

    /// Scrolls so that the grabbed part of the thumb follows the pointer.
    fn drag_thumb(&mut self, position: Point<Pixels>, grabbed: f32, cx: &mut Context<Self>) {
        let (Some(g), Some((_, height))) = (self.geometry, self.thumb()) else {
            return;
        };
        let offset = input::offset_at(
            f32::from(position.y - g.bounds.top()) - grabbed,
            f32::from(g.bounds.size.height),
            height,
            self.term.grid().history_size(),
        );
        let delta = offset as i32 - self.term.grid().display_offset() as i32;
        self.scroll_by(Scroll::Delta(delta), cx);
    }

    /// Whether mouse events go to the program (Shift overrides).
    fn wants_mouse(&self, modifiers: Modifiers) -> bool {
        self.term.mode().intersects(TermMode::MOUSE_MODE) && !modifiers.shift
    }

    fn report(
        &self,
        button: u8,
        pressed: bool,
        motion: bool,
        m: Modifiers,
        column: usize,
        row: usize,
    ) {
        let report = MouseReport {
            button,
            pressed,
            motion,
            shift: m.shift,
            alt: m.alt,
            ctrl: m.control,
            column,
            row,
        };
        let sgr = self.term.mode().contains(TermMode::SGR_MOUSE);
        if let Some(bytes) = input::mouse_bytes(report, sgr) {
            self.write(bytes);
        }
    }

    fn link_at(&self, column: usize, row: usize) -> Option<String> {
        let point = self.grid_point(column, row);
        let grid = self.term.grid();
        let cell = &grid[point.line][point.column];
        if let Some(link) = cell.hyperlink() {
            return Some(link.uri().to_string());
        }
        // Rejoin the wrapped line around the click.
        let wraps = |line: Line| {
            grid[line][Column(grid.columns() - 1)]
                .flags
                .contains(Flags::WRAPLINE)
        };
        let top = -(grid.history_size() as i32);
        let mut first = point.line;
        while first.0 > top && wraps(first - 1) {
            first -= 1;
        }
        let mut last = point.line;
        while last.0 + 1 < grid.screen_lines() as i32 && wraps(last) {
            last += 1;
        }
        let mut chars = Vec::new();
        for line in first.0..=last.0 {
            chars.extend((0..grid.columns()).map(|c| grid[Line(line)][Column(c)].c));
        }
        let index = (point.line.0 - first.0) as usize * grid.columns() + column;
        input::url_at(&chars, index)
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        cx.emit(Activated);
        if self.on_scrollbar(event.position) {
            if event.button == MouseButton::Left
                && let (Some(g), Some((top, height))) = (self.geometry, self.thumb())
            {
                let y = f32::from(event.position.y - g.bounds.top());
                // Pressing beside the thumb brings its middle to the pointer.
                let grabbed = if (top..=top + height).contains(&y) {
                    y - top
                } else {
                    height / 2.0
                };
                self.grabbed = Some(grabbed);
                self.drag_thumb(event.position, grabbed, cx);
            }
            return;
        }
        let Some((column, row, side)) = self.cell_at(event.position) else {
            return;
        };
        let button = match event.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            _ => return,
        };
        if event.button == MouseButton::Left
            && event.modifiers.control
            && let Some(url) = self.link_at(column, row)
        {
            cx.open_url(&url);
            return;
        }
        if self.wants_mouse(event.modifiers) {
            self.reporting = Some(button);
            self.last_report = Some((column, row));
            self.report(button, true, false, event.modifiers, column, row);
            return;
        }
        match event.button {
            MouseButton::Left => {
                let kind = match event.click_count {
                    1 => SelectionType::Simple,
                    2 => SelectionType::Semantic,
                    _ => SelectionType::Lines,
                };
                let point = self.grid_point(column, row);
                self.term.selection = Some(Selection::new(kind, point, side));
                self.selecting = true;
                cx.notify();
            }
            // Released without moving it pastes.
            MouseButton::Middle => {
                self.pan = Some(Pan {
                    origin: event.position,
                    position: event.position,
                    modifiers: event.modifiers,
                    cell: (column, row),
                    moved: false,
                    pending: 0.0,
                });
            }
            _ => {}
        }
    }

    /// Follows the pointer while the middle button scrolls.
    fn pan_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(pan) = &mut self.pan else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Middle) {
            // Released where we could not see it.
            self.pan = None;
            self.pan_ticker = None;
            return;
        }
        pan.position = event.position;
        let away = f32::from((pan.position.y - pan.origin.y).abs());
        if !pan.moved && away > PAN_DEAD_ZONE {
            pan.moved = true;
            self.pan_ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(PAN_TICK).await;
                    if !this
                        .update(cx, |this, cx| this.pan_tick(cx))
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            }));
        }
    }

    /// Scrolls for the time passed; false once the middle button is up.
    fn pan_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let line = self.geometry.map_or(18.0, |g| f32::from(g.cell.height));
        let Some(pan) = &mut self.pan else {
            return false;
        };
        // Below the starting point scrolls towards the newest output.
        let offset = f32::from(pan.position.y - pan.origin.y);
        let beyond = (offset.abs() - PAN_DEAD_ZONE).max(0.0);
        let speed = (beyond / line * PAN_SPEED).min(PAN_MAX);
        pan.pending -= offset.signum() * speed * PAN_TICK.as_secs_f32();
        let lines = pan.pending.trunc() as i32;
        pan.pending -= lines as f32;
        let (modifiers, (column, row)) = (pan.modifiers, pan.cell);
        if lines != 0 {
            self.scroll_lines(lines, modifiers, column, row, cx);
        }
        true
    }

    /// Movement anywhere in the window, so that drags can leave the terminal.
    fn mouse_move(&mut self, event: &MouseMoveEvent, inside: bool, cx: &mut Context<Self>) {
        if self.pan.is_some() {
            self.pan_move(event, cx);
            return;
        }
        let over = self.on_scrollbar(event.position);
        if std::mem::replace(&mut self.over_scrollbar, over) != over {
            cx.notify();
        }
        if let Some(grabbed) = self.grabbed {
            if event.pressed_button == Some(MouseButton::Left) {
                self.drag_thumb(event.position, grabbed, cx);
                return;
            }
            // Released where we could not see it.
            self.grabbed = None;
            cx.notify();
        }
        // The program hears nothing of a pointer that is only on the scrollbar.
        if over && !self.selecting && self.reporting.is_none() {
            return;
        }
        let Some((column, row, side)) = self.cell_at(event.position) else {
            return;
        };
        if self.selecting && event.pressed_button == Some(MouseButton::Left) {
            // Dragging past an edge scrolls.
            if let Some(g) = self.geometry {
                let bottom = g.origin.y + g.cell.height * self.term.screen_lines() as f32;
                if event.position.y < g.origin.y {
                    self.term.scroll_display(Scroll::Delta(1));
                } else if event.position.y > bottom {
                    self.term.scroll_display(Scroll::Delta(-1));
                }
            }
            let point = self.grid_point(column, row);
            if let Some(selection) = &mut self.term.selection {
                selection.update(point, side);
            }
            cx.notify();
            return;
        }
        let mode = *self.term.mode();
        if self.last_report == Some((column, row)) || !self.wants_mouse(event.modifiers) {
            return;
        }
        let button = match self.reporting {
            Some(held) if mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) => held,
            None if inside && mode.contains(TermMode::MOUSE_MOTION) => 3,
            _ => return,
        };
        self.last_report = Some((column, row));
        self.report(button, true, true, event.modifiers, column, row);
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if event.button == MouseButton::Middle
            && let Some(pan) = self.pan.take()
        {
            self.pan_ticker = None;
            // The primary selection exists only on Linux.
            #[cfg(target_os = "linux")]
            if !pan.moved {
                let text = cx.read_from_primary().and_then(|item| item.text());
                self.paste_text(text, cx);
            }
            #[cfg(not(target_os = "linux"))]
            let _ = pan;
            return;
        }
        if event.button == MouseButton::Left && self.grabbed.take().is_some() {
            cx.notify();
            return;
        }
        if let Some(button) = self.reporting.take() {
            if let Some((column, row, _)) = self.cell_at(event.position) {
                self.report(button, false, false, event.modifiers, column, row);
            }
            return;
        }
        if std::mem::take(&mut self.selecting) {
            match self.term.selection_to_string().filter(|t| !t.is_empty()) {
                Some(_text) => {
                    #[cfg(target_os = "linux")]
                    cx.write_to_primary(ClipboardItem::new_string(_text));
                }
                None => self.term.selection = None,
            }
            cx.notify();
        }
    }

    fn scroll_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some((column, row, _)) = self.cell_at(event.position) else {
            return;
        };
        if event.modifiers.control {
            return;
        }
        self.scroll += match event.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) => {
                let height = self.geometry.map_or(18.0, |g| f32::from(g.cell.height));
                f32::from(delta.y) / height
            }
        };
        let lines = self.scroll.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll -= lines as f32;
        self.scroll_lines(lines, event.modifiers, column, row, cx);
        cx.stop_propagation();
    }

    /// Scrolls `lines` up (negative: down), or tells the program to, as the
    /// wheel does.
    fn scroll_lines(
        &mut self,
        lines: i32,
        modifiers: Modifiers,
        column: usize,
        row: usize,
        cx: &mut Context<Self>,
    ) {
        let mode = *self.term.mode();
        let count = lines.unsigned_abs().min(50);
        if self.wants_mouse(modifiers) {
            let button = if lines > 0 { 64 } else { 65 };
            for _ in 0..count {
                self.report(button, true, false, modifiers, column, row);
            }
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
            && !modifiers.shift
        {
            // Pagers get arrow keys.
            let key = if lines > 0 { "up" } else { "down" };
            let app_cursor = mode.contains(TermMode::APP_CURSOR);
            if let Some(bytes) = keys::encode(key, Mods::default(), app_cursor) {
                self.write(bytes.repeat(count as usize));
            }
        } else {
            self.scroll_by(Scroll::Delta(lines), cx);
        }
    }

    fn rgb_of(&self, colors: Theme, color: Color) -> u32 {
        let index = match color {
            Color::Spec(c) => return (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32,
            Color::Indexed(i) => i as usize,
            Color::Named(name) => name as usize,
        };
        match self.term.colors()[index] {
            Some(c) => (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32,
            None => colors.indexed(index),
        }
    }

    /// Foreground, and background if it differs from the terminal's.
    fn cell_colors(&self, colors: Theme, cell: &Cell) -> (u32, Option<u32>) {
        let mut fg = self.rgb_of(colors, cell.fg);
        if cell.flags.contains(Flags::DIM) {
            fg = lmux_core::theme::dim(fg);
        }
        let mut bg = self.rgb_of(colors, cell.bg);
        let plain = cell.bg == Color::Named(NamedColor::Background);
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
            return (fg, Some(bg));
        }
        (fg, (!plain).then_some(bg))
    }

    fn font(cx: &App) -> Font {
        let settings = cx.global::<Settings>();
        let mut font = font(settings.font_family.clone());
        font.fallbacks = settings
            .icon_font
            .clone()
            .map(|name| FontFallbacks::from_fonts(vec![name]));
        // Ligatures would break the cell grid.
        font.features = FontFeatures::disable_ligatures();
        font
    }

    /// Fits the grid to `bounds` and shapes everything to be drawn.
    fn layout(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Painted {
        let colors = cx.theme();
        let font_size = px(cx.global::<Settings>().font_size);
        let base = Self::font(cx);
        let text_system = window.text_system().clone();
        let font_id = text_system.resolve_font(&base);
        let cell_width = text_system
            .advance(font_id, font_size, 'm')
            .map(|a| a.width)
            .unwrap_or(font_size * 0.6)
            .max(px(1.));
        let line_height = px((f32::from(font_size) * 1.3).ceil());
        let origin = bounds.origin + point(px(PADDING), px(PADDING));
        let cell = size(cell_width, line_height);
        self.geometry = Some(Geometry {
            bounds,
            origin,
            cell,
        });

        let usable = |length: Pixels| (f32::from(length) - 2.0 * PADDING).max(0.0);
        let cols = (usable(bounds.size.width - px(SCROLLBAR)) / f32::from(cell_width)) as u16;
        let rows = (usable(bounds.size.height) / f32::from(line_height)) as u16;
        let wanted = (cols.clamp(2, 1000), rows.clamp(1, 500));
        if self.requested != Some(wanted) {
            self.request_size(wanted, cx);
        }

        let at = |column: usize, row: usize| {
            origin + point(cell_width * column as f32, line_height * row as f32)
        };
        let content = self.term.renderable_content();
        let offset = content.display_offset as i32;
        let selection = content.selection;
        let cursor_point = content.cursor.point;
        let cursor_shape = content.cursor.shape;
        let mut cursor_cell = None;
        // (row, start column, end column, colour)
        let mut backgrounds: Vec<(usize, usize, usize, u32)> = Vec::new();
        let mut segments: Vec<Segment> = Vec::new();
        // Whether the last segment can take the next column.
        let mut open = false;

        for indexed in content.display_iter {
            let (column, row) = (indexed.point.column.0, indexed.point.line.0 + offset);
            // The grid may briefly be larger than the element.
            let Ok(row) = usize::try_from(row) else {
                continue;
            };
            let cell = indexed.cell;
            if indexed.point == cursor_point {
                cursor_cell = Some((column, row, cell.clone()));
            }
            let (mut fg, mut bg) = self.cell_colors(colors, cell);
            if selection.is_some_and(|s| s.contains(indexed.point)) {
                bg = Some(colors.selection);
            }
            if let Some(bg) = bg {
                let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                    2
                } else {
                    1
                };
                match backgrounds.last_mut() {
                    Some((r, _, end, c)) if *r == row && *end == column && *c == bg => {
                        *end += width
                    }
                    // A wide character already covered this cell.
                    Some((r, _, end, _)) if *r == row && *end > column => {}
                    _ => backgrounds.push((row, column, column + width, bg)),
                }
            }
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                open = false;
                continue;
            }
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg.unwrap_or(colors.background);
            }
            let style = Style {
                fg,
                bold: cell.flags.contains(Flags::BOLD),
                italic: cell.flags.contains(Flags::ITALIC),
                underline: cell.flags.intersects(Flags::ALL_UNDERLINES)
                    || cell.hyperlink().is_some(),
                undercurl: cell.flags.contains(Flags::UNDERCURL),
                strikeout: cell.flags.contains(Flags::STRIKEOUT),
            };
            let character = if cell.c == '\t' { ' ' } else { cell.c };
            let zerowidth = cell.zerowidth();
            if character == ' ' && !style.underline && !style.strikeout && zerowidth.is_none() {
                open = false;
                continue;
            }
            // Only plain ASCII is reliably one glyph per cell; everything else
            // is positioned individually.
            let simple = character.is_ascii() && zerowidth.is_none();
            let continues = open
                && simple
                && segments
                    .last()
                    .is_some_and(|s| s.row == row && s.column + s.text.len() == column);
            if !continues {
                segments.push(Segment {
                    row,
                    column,
                    text: String::new(),
                    runs: Vec::new(),
                });
            }
            open = simple;
            let Some(segment) = segments.last_mut() else {
                continue;
            };
            let before = segment.text.len();
            segment.text.push(character);
            segment.text.extend(zerowidth.into_iter().flatten());
            let added = segment.text.len() - before;
            match segment.runs.last_mut() {
                Some((len, last)) if *last == style => *len += added,
                _ => segment.runs.push((added, style)),
            }
        }

        let shape = |text: String, runs: &[(usize, Style)]| {
            let runs: Vec<TextRun> = runs
                .iter()
                .map(|(len, style)| {
                    let mut font = base.clone();
                    if style.bold {
                        font.weight = FontWeight::BOLD;
                    }
                    if style.italic {
                        font.style = FontStyle::Italic;
                    }
                    let color = color(style.fg);
                    TextRun {
                        len: *len,
                        font,
                        color,
                        background_color: None,
                        underline: style.underline.then_some(UnderlineStyle {
                            thickness: px(1.),
                            color: Some(color),
                            wavy: style.undercurl,
                        }),
                        strikethrough: style.strikeout.then_some(StrikethroughStyle {
                            thickness: px(1.),
                            color: Some(color),
                        }),
                    }
                })
                .collect();
            text_system.shape_line(text.into(), font_size, &runs, Some(cell_width))
        };

        let mut cursor = None;
        let mut cursor_text = None;
        if cursor_shape != CursorShape::Hidden
            && let Some((column, row, under)) = cursor_cell
        {
            let wide = under.flags.contains(Flags::WIDE_CHAR);
            let width = if wide { cell_width * 2. } else { cell_width };
            let focused = self.focus.is_focused(window) && window.is_window_active();
            let shape_kind = if focused {
                cursor_shape
            } else {
                CursorShape::HollowBlock
            };
            cursor = Some((
                Bounds::new(at(column, row), size(width, line_height)),
                shape_kind,
            ));
            if shape_kind == CursorShape::Block && under.c != ' ' && under.c != '\t' {
                let style = Style {
                    fg: colors.background,
                    bold: under.flags.contains(Flags::BOLD),
                    italic: under.flags.contains(Flags::ITALIC),
                    underline: false,
                    undercurl: false,
                    strikeout: false,
                };
                let text = under.c.to_string();
                let len = text.len();
                cursor_text = Some((at(column, row), shape(text, &[(len, style)])));
            }
            // Composition preview.
            if !self.marked.is_empty() {
                let style = Style {
                    fg: colors.background,
                    bold: false,
                    italic: false,
                    underline: true,
                    undercurl: false,
                    strikeout: false,
                };
                let count = self.marked.chars().count();
                cursor = Some((
                    Bounds::new(
                        at(column, row),
                        size(cell_width * count as f32, line_height),
                    ),
                    CursorShape::Block,
                ));
                let len = self.marked.len();
                cursor_text = Some((at(column, row), shape(self.marked.clone(), &[(len, style)])));
            }
        }

        let scrollbar = self.thumb().map(|(top, height)| {
            let active = self.grabbed.is_some() || self.over_scrollbar;
            let thumb = Bounds::new(
                point(bounds.right() - px(SCROLLBAR - 2.0), bounds.top() + px(top)),
                size(px(SCROLLBAR - 4.0), px(height)),
            );
            let opacity = if active { 0.8 } else { 0.4 };
            (thumb, color(colors.muted).opacity(opacity))
        });

        Painted {
            scrollbar,
            backgrounds: backgrounds
                .into_iter()
                .map(|(row, start, end, tint)| {
                    let width = cell_width * (end - start) as f32;
                    (
                        Bounds::new(at(start, row), size(width, line_height)),
                        color(tint),
                    )
                })
                .collect(),
            lines: segments
                .into_iter()
                .map(|s| (at(s.column, s.row), shape(s.text, &s.runs)))
                .collect(),
            cursor,
            cursor_text,
            line_height,
        }
    }
}

fn paint(painted: Painted, window: &mut Window, cx: &mut App) {
    let colors = cx.theme();
    for (bounds, color) in painted.backgrounds {
        window.paint_quad(fill(bounds, color));
    }
    let draw = |origin, line: &ShapedLine, window: &mut Window, cx: &mut App| {
        if let Err(err) = line.paint(
            origin,
            painted.line_height,
            TextAlign::Left,
            None,
            window,
            cx,
        ) {
            eprintln!("lmux-app: painting text: {err}");
        }
    };
    let cursor_color = color(colors.cursor);
    for (origin, line) in &painted.lines {
        draw(*origin, line, window, cx);
    }
    match painted.cursor {
        Some((bounds, CursorShape::Block)) => {
            // Covers the original glyph, which is redrawn inverted below.
            window.paint_quad(fill(bounds, cursor_color));
        }
        Some((bounds, CursorShape::Beam)) => {
            let bar = Bounds::new(bounds.origin, size(px(2.), bounds.size.height));
            window.paint_quad(fill(bar, cursor_color));
        }
        Some((bounds, CursorShape::Underline)) => {
            let origin = bounds.origin + point(px(0.), bounds.size.height - px(2.));
            let bar = Bounds::new(origin, size(bounds.size.width, px(2.)));
            window.paint_quad(fill(bar, cursor_color));
        }
        Some((bounds, CursorShape::HollowBlock)) => {
            window.paint_quad(outline(bounds, cursor_color, BorderStyle::Solid));
        }
        Some((_, CursorShape::Hidden)) | None => {}
    }
    if let Some((origin, line)) = &painted.cursor_text {
        draw(*origin, line, window, cx);
    }
    if let Some((bounds, color)) = painted.scrollbar {
        window.paint_quad(fill(bounds, color).corner_radii(bounds.size.width / 2.));
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme();
        let view: Entity<Self> = cx.entity();
        let focus = self.focus.clone();
        let layout_view = view.clone();
        div()
            .size_full()
            .overflow_hidden()
            .bg(color(colors.background))
            .track_focus(&self.focus)
            .key_context("Terminal")
            .cursor_text()
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(
                cx.listener(|this, _: &ScrollPageUp, _, cx| this.scroll_by(Scroll::PageUp, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ScrollPageDown, _, cx| this.scroll_by(Scroll::PageDown, cx)),
            )
            .on_action(cx.listener(|this, _: &ScrollToTop, _, cx| this.scroll_by(Scroll::Top, cx)))
            .on_action(
                cx.listener(|this, _: &ScrollToBottom, _, cx| this.scroll_by(Scroll::Bottom, cx)),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_scroll(cx.listener(Self::scroll_wheel))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        layout_view.update(cx, |this, cx| this.layout(bounds, window, cx))
                    },
                    move |bounds, painted, window, cx| {
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, view.clone()),
                            cx,
                        );
                        paint(painted, window, cx);
                        let target = view.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase.bubble() {
                                let inside = bounds.contains(&event.position);
                                target.update(cx, |this, cx| this.mouse_move(event, inside, cx));
                            }
                        });
                        let target = view.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase.bubble() {
                                target.update(cx, |this, cx| this.mouse_up(event, cx));
                            }
                        });
                    },
                )
                .size_full(),
            )
            // An arrow rather than the text cursor over the scrollbar.
            .when(self.thumb().is_some(), |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .bottom_0()
                        .w(px(SCROLLBAR))
                        .cursor_default(),
                )
            })
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.marked.is_empty()).then(|| 0..self.marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked.clear();
        if !text.is_empty() {
            self.type_bytes(text.as_bytes().to_vec(), cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = text.to_string();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Place the input method's popup at the cursor.
        let g = self.geometry?;
        let cursor = self.term.grid().cursor.point;
        let origin = g.origin
            + point(
                g.cell.width * cursor.column.0 as f32,
                g.cell.height * cursor.line.0.max(0) as f32,
            );
        Some(Bounds::new(origin, g.cell))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
