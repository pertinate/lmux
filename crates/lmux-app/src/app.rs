//! The window's root view: connection, state and commands.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, Bounds, Context, DragMoveEvent, Entity, FocusHandle, Focusable, KeyBinding, Pixels,
    Subscription, Task, Window, actions, div, prelude::*, px,
};
use lmux_core::model::{Direction, Id, MoveSource, State};
use lmux_core::protocol::{Command, Message, Spawn, decode_bytes};

use crate::backend::{self, Backend, Connection};
use crate::drag::{DraggedTab, DraggedWorkspace, Drop, Zones};
use crate::overlay::{Menu, Prompt};
use crate::settings_ui::{Section, SettingsDialog};
use crate::terminal_view::{self, Activated, TerminalView};
use crate::theme::{Settings, ThemeAccess, color};
use crate::toasts::Toasts;
use crate::updates_ui::UpdateStatus;

actions!(
    lmux,
    [
        NewWorkspace,
        NewGroup,
        RenameWorkspace,
        CloseWorkspace,
        NewTab,
        CloseTab,
        RenameTab,
        SplitRight,
        SplitDown,
        FocusLeft,
        FocusRight,
        FocusUp,
        FocusDown,
        NextTab,
        PreviousTab,
        NextWorkspace,
        PreviousWorkspace,
        ToggleSidebar,
        ToggleNotifications,
        JumpToUnread,
        ClearScrollback,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        OpenSettings,
    ]
);

/// Switch to the nth workspace in the sidebar, counting from zero.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = lmux, no_json)]
pub struct SelectWorkspace(pub usize);

pub fn bind_keys(cx: &mut App) {
    const APP: Option<&str> = Some("Lmux");
    const TERM: Option<&str> = Some("Terminal");
    use terminal_view::*;
    cx.bind_keys([
        KeyBinding::new("ctrl-shift-n", NewWorkspace, APP),
        KeyBinding::new("ctrl-shift-g", NewGroup, APP),
        KeyBinding::new("ctrl-shift-r", RenameWorkspace, APP),
        KeyBinding::new("ctrl-shift-q", CloseWorkspace, APP),
        KeyBinding::new("ctrl-shift-t", NewTab, APP),
        KeyBinding::new("ctrl-shift-w", CloseTab, APP),
        KeyBinding::new("f2", RenameTab, APP),
        KeyBinding::new("ctrl-shift-d", SplitRight, APP),
        KeyBinding::new("ctrl-shift-e", SplitDown, APP),
        KeyBinding::new("ctrl-alt-left", FocusLeft, APP),
        KeyBinding::new("ctrl-alt-right", FocusRight, APP),
        KeyBinding::new("ctrl-alt-up", FocusUp, APP),
        KeyBinding::new("ctrl-alt-down", FocusDown, APP),
        KeyBinding::new("ctrl-tab", NextTab, APP),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, APP),
        KeyBinding::new("ctrl-pagedown", NextWorkspace, APP),
        KeyBinding::new("ctrl-pageup", PreviousWorkspace, APP),
        KeyBinding::new("ctrl-shift-b", ToggleSidebar, APP),
        KeyBinding::new("ctrl-shift-i", ToggleNotifications, APP),
        KeyBinding::new("ctrl-shift-u", JumpToUnread, APP),
        KeyBinding::new("ctrl-shift-k", ClearScrollback, APP),
        KeyBinding::new("ctrl-=", ZoomIn, APP),
        KeyBinding::new("ctrl-+", ZoomIn, APP),
        KeyBinding::new("ctrl--", ZoomOut, APP),
        KeyBinding::new("ctrl-0", ZoomReset, APP),
        KeyBinding::new("ctrl-,", OpenSettings, APP),
        KeyBinding::new("ctrl-shift-c", Copy, TERM),
        KeyBinding::new("ctrl-shift-v", Paste, TERM),
        KeyBinding::new("shift-insert", Paste, TERM),
        KeyBinding::new("shift-pageup", ScrollPageUp, TERM),
        KeyBinding::new("shift-pagedown", ScrollPageDown, TERM),
        KeyBinding::new("shift-home", ScrollToTop, TERM),
        KeyBinding::new("shift-end", ScrollToBottom, TERM),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("cmd-c", Copy, TERM),
            KeyBinding::new("cmd-v", Paste, TERM),
            KeyBinding::new("cmd-n", NewWorkspace, APP),
            KeyBinding::new("cmd-t", NewTab, APP),
            KeyBinding::new("cmd-w", CloseTab, APP),
            KeyBinding::new("cmd-d", SplitRight, APP),
            KeyBinding::new("cmd-shift-d", SplitDown, APP),
            KeyBinding::new("cmd-=", ZoomIn, APP),
            KeyBinding::new("cmd--", ZoomOut, APP),
            KeyBinding::new("cmd-0", ZoomReset, APP),
            KeyBinding::new("cmd-,", OpenSettings, APP),
        ]);
    }
    let numbered = [
        "ctrl-alt-1",
        "ctrl-alt-2",
        "ctrl-alt-3",
        "ctrl-alt-4",
        "ctrl-alt-5",
        "ctrl-alt-6",
        "ctrl-alt-7",
        "ctrl-alt-8",
        "ctrl-alt-9",
    ];
    cx.bind_keys(
        numbered
            .into_iter()
            .enumerate()
            .map(|(n, keys)| KeyBinding::new(keys, SelectWorkspace(n), APP)),
    );
}

/// A divider being dragged.
pub struct SplitDrag {
    pub split: Id,
}

struct TerminalHandle {
    view: Entity<TerminalView>,
    _activated: Subscription,
}

pub struct LmuxApp {
    /// `None` while disconnected.
    backend: Option<Backend>,
    pub state: State,
    /// A state has arrived on this connection.
    synced: bool,
    terminals: HashMap<Id, TerminalHandle>,
    pub focus: FocusHandle,
    pub sidebar_visible: bool,
    pub notifications_open: bool,
    pub prompt: Option<Prompt>,
    pub menu: Option<Menu>,
    pub drag: Option<SplitDrag>,
    /// Where each split was last drawn, for converting drags into ratios.
    pub split_bounds: Rc<RefCell<HashMap<Id, Bounds<Pixels>>>>,
    /// Drop zones, as last drawn.
    pub zones: Rc<RefCell<Zones>>,
    /// Where what is being dragged would land.
    pub drop: Option<Drop>,
    pub error: Option<String>,
    /// The daemon is from a different build.
    pub outdated: bool,
    /// Reconnect, starting a new daemon, once this one has gone.
    pub restarting: bool,
    pub update: UpdateStatus,
    pub toasts: Toasts,
    pub settings: Option<SettingsDialog>,
    /// A workspace to move into the named group once it exists.
    pub pending_group: Option<(String, Id)>,
    receiver: Option<Task<()>>,
    _activation: Subscription,
}

impl Focusable for LmuxApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl LmuxApp {
    pub fn new(connection: Connection, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            this.send(Command::WindowFocus {
                focused: window.is_window_active(),
            });
            this.time_toasts(window, cx);
            cx.notify();
        });
        let mut app = Self {
            backend: None,
            state: State::default(),
            synced: false,
            terminals: HashMap::new(),
            focus: cx.focus_handle(),
            sidebar_visible: true,
            notifications_open: false,
            prompt: None,
            menu: None,
            drag: None,
            split_bounds: Default::default(),
            zones: Default::default(),
            drop: None,
            error: None,
            outdated: false,
            restarting: false,
            update: Default::default(),
            toasts: Default::default(),
            settings: None,
            pending_group: None,
            receiver: None,
            _activation: activation,
        };
        app.attach(connection, window, cx);
        app.watch_for_updates(cx);
        window.focus(&app.focus, cx);
        app
    }

    fn attach(&mut self, connection: Connection, window: &mut Window, cx: &mut Context<Self>) {
        let Connection {
            backend,
            messages,
            outdated,
        } = connection;
        self.outdated = outdated;
        self.restarting = false;
        backend.send(Command::WindowFocus {
            focused: window.is_window_active(),
        });
        self.backend = Some(backend);
        self.synced = false;
        self.terminals.clear();
        self.error = None;
        self.receiver = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = messages.recv().await {
                // Handle whatever else is waiting before repainting.
                let mut batch = vec![first];
                while batch.len() < 128
                    && let Ok(next) = messages.try_recv()
                {
                    batch.push(next);
                }
                let handled = this.update_in(cx, |this, window, cx| {
                    for message in batch {
                        this.message(message, window, cx);
                    }
                });
                if handled.is_err() {
                    return;
                }
            }
            let restart = this.update(cx, |this, cx| {
                this.backend = None;
                cx.notify();
                this.restarting
            });
            if restart.unwrap_or(false) {
                // Give the old daemon a moment to finish exiting.
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
                this.update_in(cx, |this, window, cx| this.reconnect(window, cx))
                    .ok();
            }
        }));
        cx.notify();
    }

    pub fn connected(&self) -> bool {
        self.backend.is_some()
    }

    pub fn reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match backend::connect() {
            Ok(connection) => self.attach(connection, window, cx),
            Err(err) => {
                self.error = Some(format!("{err:#}"));
                cx.notify();
            }
        }
    }

    pub fn send(&self, command: Command) {
        if let Some(backend) = &self.backend {
            backend.send(command);
        }
    }

    fn message(&mut self, message: Message, window: &mut Window, cx: &mut Context<Self>) {
        match message {
            Message::State { state } => {
                let first = !std::mem::replace(&mut self.synced, true);
                self.state = *state;
                if first && self.state.workspaces.is_empty() {
                    self.new_workspace(None);
                }
                self.move_into_pending_group();
                self.announce(first, window, cx);
                self.sync(window, cx);
            }
            Message::Reset { surface } => {
                self.with_terminal(surface, cx, |t, cx| t.reset(cx));
            }
            Message::Resized {
                surface,
                cols,
                rows,
            } => {
                self.with_terminal(surface, cx, |t, cx| t.resized(cols, rows, cx));
            }
            Message::Output { surface, data } => match decode_bytes(&data) {
                Ok(data) => self.with_terminal(surface, cx, |t, cx| t.output(&data, cx)),
                Err(err) => eprintln!("lmux-app: bad output: {err}"),
            },
            Message::Response { error, .. } => {
                if let Some(error) = error {
                    self.error = Some(error);
                    cx.notify();
                }
            }
        }
    }

    fn move_into_pending_group(&mut self) {
        let Some((name, workspace)) = &self.pending_group else {
            return;
        };
        // The newest group of that name.
        let group = self.state.groups.iter().rev().find(|g| &g.name == name);
        if let Some(group) = group.map(|g| g.id) {
            self.send(Command::MoveWorkspace {
                workspace: *workspace,
                group: Some(group),
                before: None,
            });
            self.pending_group = None;
        }
    }

    fn with_terminal(
        &mut self,
        surface: Id,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut TerminalView, &mut Context<TerminalView>),
    ) {
        if let Some(handle) = self.terminals.get(&surface) {
            handle.view.update(cx, f);
        }
    }

    pub fn terminal(&self, surface: Id) -> Option<Entity<TerminalView>> {
        self.terminals.get(&surface).map(|t| t.view.clone())
    }

    /// Brings views and focus in line with the state.
    pub fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let alive: HashSet<Id> = self.state.surfaces().map(|s| s.id).collect();
        self.terminals.retain(|id, _| alive.contains(id));
        // Terminals are attached when first shown.
        let visible: Vec<Id> = self
            .state
            .active()
            .into_iter()
            .flat_map(|w| w.root.panes())
            .filter_map(|p| p.active_surface().map(|s| s.id))
            .collect();
        if let Some(backend) = self.backend.clone() {
            for id in visible {
                self.terminals.entry(id).or_insert_with(|| {
                    let backend = backend.clone();
                    let view = cx.new(|cx| TerminalView::new(id, backend, cx));
                    let activated = cx.subscribe_in(
                        &view,
                        window,
                        move |this, _, _: &Activated, window, cx| {
                            this.focus_surface(id, window, cx)
                        },
                    );
                    TerminalHandle {
                        view,
                        _activated: activated,
                    }
                });
            }
        }
        self.restore_focus(window, cx);
        let mut title = match self.state.active() {
            Some(ws) => format!("{} \u{2014} lmux", self.state.workspace_label(ws)),
            None => "lmux".into(),
        };
        // Visible in the task bar while the window is in the background.
        let unread = self.state.notifications.iter().filter(|n| n.unread).count();
        if unread > 0 {
            title = format!("({unread}) {title}");
        }
        window.set_window_title(&title);
        cx.notify();
    }

    /// Gives the keyboard to the focused terminal unless a dialog has it.
    pub fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt.is_some() || self.settings.is_some() {
            return;
        }
        let target = self
            .state
            .focused_surface()
            .and_then(|id| self.terminals.get(&id))
            .map(|t| t.view.focus_handle(cx))
            .unwrap_or_else(|| self.focus.clone());
        if !target.is_focused(window) {
            window.focus(&target, cx);
        }
    }

    /// Focuses a terminal without waiting for the daemon to confirm.
    pub fn focus_surface(&mut self, surface: Id, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.focus_surface(surface) {
            self.send(Command::FocusSurface { surface });
            self.sync(window, cx);
        }
    }

    pub fn select_workspace(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.workspace(id).is_some() {
            self.state.active_workspace = Some(id);
            self.send(Command::SelectWorkspace { workspace: id });
            // Seeing it reads its visible terminal's notifications.
            if let Some(surface) = self.state.focused_surface() {
                self.send(Command::FocusSurface { surface });
            }
            self.sync(window, cx);
        }
    }

    pub fn new_workspace(&self, group: Option<Id>) {
        self.send(Command::NewWorkspace {
            group,
            name: None,
            spawn: Spawn::default(),
        });
    }

    pub fn split(&self, surface: Option<Id>, direction: Direction) {
        self.send(Command::Split {
            surface,
            direction,
            spawn: Spawn::default(),
        });
    }

    fn cycle_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.state.active().and_then(|ws| {
            let pane = ws.root.pane(ws.focused_pane)?;
            let count = pane.surfaces.len() as isize;
            let index = (pane.active as isize + step).rem_euclid(count.max(1));
            pane.surfaces.get(index as usize).map(|s| s.id)
        });
        if let Some(id) = next {
            self.focus_surface(id, window, cx);
        }
    }

    fn cycle_workspace(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.state.sidebar_order();
        let Some(current) = self.state.active().map(|w| w.id) else {
            return;
        };
        if let Some(index) = order.iter().position(|&id| id == current) {
            let next = (index as isize + step).rem_euclid(order.len() as isize);
            self.select_workspace(order[next as usize], window, cx);
        }
    }

    fn jump_to_unread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let latest = self.state.notifications.iter().rev().find(|n| n.unread);
        if let Some(surface) = latest.map(|n| n.surface) {
            self.focus_surface(surface, window, cx);
        }
    }

    fn zoom(&mut self, size: Option<f32>, cx: &mut Context<Self>) {
        let settings = cx.global_mut::<Settings>();
        settings.font_size = match size {
            Some(delta) => (settings.font_size + delta).clamp(6.0, 72.0),
            None => settings.default_font_size,
        };
        cx.refresh_windows();
    }

    fn register_actions(&self, root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        macro_rules! on {
            ($root:expr, $action:ty, |$this:ident, $window:ident, $cx:ident| $body:expr) => {
                $root.on_action(cx.listener(|$this, _: &$action, $window, $cx| {
                    let _ = (&$window, &$cx);
                    $body
                }))
            };
        }
        let root = on!(root, NewWorkspace, |this, window, cx| {
            this.new_workspace(this.state.active().and_then(|w| w.group))
        });
        let root = on!(root, NewGroup, |this, window, cx| this
            .prompt_new_group(None, window, cx));
        let root = on!(root, RenameWorkspace, |this, window, cx| {
            if let Some(id) = this.state.active().map(|w| w.id) {
                this.prompt_rename_workspace(id, window, cx)
            }
        });
        let root = on!(root, CloseWorkspace, |this, window, cx| {
            if let Some(id) = this.state.active().map(|w| w.id) {
                this.confirm_close_workspace(id, window, cx)
            }
        });
        let root = on!(root, NewTab, |this, window, cx| this.send(
            Command::NewSurface {
                workspace: this.state.active().map(|w| w.id),
                pane: None,
                spawn: Spawn::default(),
            }
        ));
        let root = on!(root, CloseTab, |this, window, cx| {
            if let Some(surface) = this.state.focused_surface() {
                this.send(Command::CloseSurface { surface })
            }
        });
        let root = on!(root, RenameTab, |this, window, cx| {
            if let Some(surface) = this.state.focused_surface() {
                this.prompt_rename_surface(surface, window, cx)
            }
        });
        let root = on!(root, SplitRight, |this, window, cx| this
            .split(this.state.focused_surface(), Direction::Right));
        let root = on!(root, SplitDown, |this, window, cx| this
            .split(this.state.focused_surface(), Direction::Down));
        let root = on!(root, FocusLeft, |this, window, cx| this.send(
            Command::FocusDirection {
                direction: Direction::Left
            }
        ));
        let root = on!(root, FocusRight, |this, window, cx| this.send(
            Command::FocusDirection {
                direction: Direction::Right
            }
        ));
        let root = on!(root, FocusUp, |this, window, cx| this.send(
            Command::FocusDirection {
                direction: Direction::Up
            }
        ));
        let root = on!(root, FocusDown, |this, window, cx| this.send(
            Command::FocusDirection {
                direction: Direction::Down
            }
        ));
        let root = on!(root, NextTab, |this, window, cx| this
            .cycle_tab(1, window, cx));
        let root = on!(root, PreviousTab, |this, window, cx| this
            .cycle_tab(-1, window, cx));
        let root = on!(root, NextWorkspace, |this, window, cx| this
            .cycle_workspace(1, window, cx));
        let root = on!(root, PreviousWorkspace, |this, window, cx| this
            .cycle_workspace(-1, window, cx));
        let root = on!(root, ToggleSidebar, |this, window, cx| {
            this.sidebar_visible = !this.sidebar_visible;
            cx.notify()
        });
        let root = on!(root, ToggleNotifications, |this, window, cx| {
            this.notifications_open = !this.notifications_open;
            cx.notify()
        });
        let root = on!(root, JumpToUnread, |this, window, cx| this
            .jump_to_unread(window, cx));
        let root = on!(root, ClearScrollback, |this, window, cx| {
            if let Some(surface) = this.state.focused_surface() {
                this.send(Command::ClearHistory { surface })
            }
        });
        let root = on!(root, ZoomIn, |this, window, cx| this.zoom(Some(1.0), cx));
        let root = on!(root, ZoomOut, |this, window, cx| this.zoom(Some(-1.0), cx));
        let root = on!(root, ZoomReset, |this, window, cx| this.zoom(None, cx));
        let root = on!(root, OpenSettings, |this, window, cx| this.open_settings(
            Section::Appearance,
            window,
            cx
        ));
        root.on_action(cx.listener(|this, action: &SelectWorkspace, window, cx| {
            if let Some(&id) = this.state.sidebar_order().get(action.0) {
                this.select_workspace(id, window, cx);
            }
        }))
    }
}

impl Render for LmuxApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme();
        let root = div()
            .size_full()
            .flex()
            .bg(color(colors.chrome))
            .text_color(color(colors.text))
            .text_size(px(13.))
            .on_mouse_move(cx.listener(Self::drag_split))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.drag.take().is_some() {
                        cx.notify();
                    }
                }),
            );
        let root = root
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DraggedTab>, _, cx| {
                    let source = MoveSource::Surface(event.drag(cx).surface);
                    this.drag_over_panes(source, event.event.position, cx)
                }),
            )
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DraggedWorkspace>, _, cx| {
                    let source = MoveSource::Workspace(event.drag(cx).id);
                    this.drag_over_panes(source, event.event.position, cx)
                }),
            );
        let root = self.register_actions(root, cx);
        root.key_context("Lmux")
            .track_focus(&self.focus)
            .when(self.sidebar_visible, |root| {
                root.child(self.render_sidebar(cx))
            })
            .child(self.render_main(window, cx))
            .when(self.notifications_open, |root| {
                root.child(self.render_notifications(cx))
            })
            .children(
                // The notification panel already shows them.
                (!self.notifications_open)
                    .then(|| self.render_toasts(cx))
                    .flatten(),
            )
            .children(self.render_menu(cx))
            .children(self.render_settings(cx))
            .children(self.render_prompt(cx))
    }
}
