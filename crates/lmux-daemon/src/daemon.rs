//! Daemon state and command handling.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use lmux_core::config::Config;
use lmux_core::keys;
use lmux_core::model::*;
use lmux_core::protocol::{Command, Message, Spawn, decode_bytes, encode_bytes, line};
use serde_json::{Value, json};

use crate::history::{Frame, History, replace_file};
use crate::osc::{Notice, Phase, Status};
use crate::server::{ClientHandle, ClientId};
use crate::terminal::{Effects, Io, Launch, Terminal};

/// Output queued for a client beyond this pauses the terminals feeding it.
const BACKLOG_LIMIT: usize = 8 << 20;
/// A client that stays backed up this long is disconnected.
const BACKLOG_PATIENCE: Duration = Duration::from_secs(10);

pub struct Daemon {
    inner: Mutex<Inner>,
    /// Signalled when `Inner::state_changed` is set.
    pub changed: Condvar,
    sessions: PathBuf,
    state_file: PathBuf,
}

pub struct Inner {
    pub state: State,
    pub terminals: HashMap<Id, Terminal>,
    pub clients: HashMap<ClientId, ClientHandle>,
    /// Clients receiving each terminal's output.
    pub attached: HashMap<Id, HashSet<ClientId>>,
    /// Subscribers have not seen the latest state.
    pub state_changed: bool,
    /// The state on disk is stale.
    pub unsaved: bool,
    pub shutting_down: bool,
    /// Reread when a client changes it.
    pub config: Config,
    /// Colours for the terminals opened under `config`.
    pub theme: lmux_core::theme::Theme,
}

impl Inner {
    pub fn touch(&mut self) {
        self.state_changed = true;
        self.unsaved = true;
    }

    fn send_attached(&self, surface: Id, message: &Message) {
        let Some(ids) = self.attached.get(&surface) else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        let bytes = Arc::new(line(message));
        for id in ids {
            if let Some(client) = self.clients.get(id) {
                client.send(bytes.clone());
            }
        }
    }

    /// Whether somebody is looking at this terminal right now.
    fn watched(&self, surface: Id) -> bool {
        self.state.focused_surface() == Some(surface) && self.clients.values().any(|c| c.focused)
    }

    /// Notifications of the terminal in view count as read.
    fn read_watched(&mut self) {
        if let Some(surface) = self.state.focused_surface()
            && self.watched(surface)
        {
            self.state.mark_read(surface);
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn clip(mut text: String, max: usize) -> String {
    if let Some((end, _)) = text.char_indices().nth(max) {
        text.truncate(end);
    }
    text
}

impl Daemon {
    /// Loads saved state and restarts a shell for every saved terminal.
    pub fn start(config: Config) -> Result<Arc<Self>> {
        let data = lmux_core::paths::data_dir();
        let sessions = data.join("sessions");
        lmux_core::paths::ensure_private_dir(&data)?;
        lmux_core::paths::ensure_private_dir(&sessions)?;
        let state_file = data.join("state.json");
        let state = match std::fs::read(&state_file) {
            Ok(bytes) => match serde_json::from_slice::<State>(&bytes) {
                Ok(state) => state,
                Err(err) => {
                    let backup = data.join(format!("state.corrupt-{}.json", now()));
                    eprintln!(
                        "lmuxd: unreadable state ({err}); moved to {}",
                        backup.display()
                    );
                    std::fs::rename(&state_file, backup)?;
                    State::default()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(err) => return Err(err).context("reading saved state"),
        };
        let daemon = Arc::new(Self {
            inner: Mutex::new(Inner {
                state,
                terminals: HashMap::new(),
                clients: HashMap::new(),
                attached: HashMap::new(),
                state_changed: false,
                unsaved: false,
                shutting_down: false,
                theme: lmux_core::theme::resolve(&config.theme),
                config,
            }),
            changed: Condvar::new(),
            sessions,
            state_file,
        });
        daemon.restore();
        Ok(daemon)
    }

    fn restore(self: &Arc<Self>) {
        let mut inner = self.lock();
        let mut saved = Vec::new();
        for ws in &mut inner.state.workspaces {
            // These described processes that no longer exist.
            ws.status.clear();
            ws.progress = None;
            ws.ports.clear();
            for pane in ws.root.panes() {
                for s in &pane.surfaces {
                    saved.push((ws.id, s.clone()));
                }
            }
        }
        let cap = inner.config.history_megabytes.saturating_mul(1 << 20);
        for (workspace, surface) in saved {
            let history = History::load(&self.history_path(surface.id), cap);
            let launch = Launch {
                surface: surface.id,
                workspace,
                cwd: &surface.cwd,
            };
            match self.start_terminal(&mut inner, launch, history) {
                Ok(()) => {
                    if let Some(command) = &surface.resume_command
                        && let Some(t) = inner.terminals.get(&surface.id)
                    {
                        t.write(format!("{command}\r").into_bytes());
                    }
                }
                // Its history stays on disk for the next attempt.
                Err(err) => eprintln!("lmuxd: restoring terminal {}: {err:#}", surface.id),
            }
        }
        inner.touch();
    }

    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic in one handler must not take down every terminal.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn history_path(&self, surface: Id) -> PathBuf {
        self.sessions.join(format!("{surface}.log"))
    }

    /// Releases the lock and wakes the broadcaster if the state changed.
    fn publish(&self, inner: MutexGuard<'_, Inner>) {
        let changed = inner.state_changed;
        drop(inner);
        if changed {
            self.changed.notify_all();
        }
    }

    fn start_terminal(
        self: &Arc<Self>,
        inner: &mut Inner,
        launch: Launch,
        history: Option<History>,
    ) -> Result<()> {
        let surface = launch.surface;
        let (terminal, io) = Terminal::spawn(&inner.config, inner.theme, launch, history)?;
        inner.terminals.insert(surface, terminal);
        let Io { reader, mut child } = io;
        let daemon = self.clone();
        std::thread::spawn(move || daemon.pump(surface, reader));
        let daemon = self.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            let signalled = status.as_ref().is_ok_and(|s| s.signal().is_some());
            // Let remaining output arrive. If the whole session is being killed
            // (logout, reboot) the daemon's own signal is on its way: wait for
            // it so the layout is not dismantled first.
            std::thread::sleep(Duration::from_millis(if signalled { 3000 } else { 100 }));
            daemon.exited(surface);
        });
        Ok(())
    }

    /// Forwards a terminal's output until it closes.
    fn pump(&self, surface: Id, mut reader: Box<dyn Read + Send>) {
        let mut buffer = vec![0; 32 * 1024];
        loop {
            let n = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                // EIO: every process on the terminal has gone.
                Err(_) => break,
            };
            let mut inner = self.lock();
            if inner.shutting_down {
                break;
            }
            let Some(terminal) = inner.terminals.get_mut(&surface) else {
                break;
            };
            let effects = terminal.output(&buffer[..n]);
            inner.send_attached(
                surface,
                &Message::Output {
                    surface,
                    data: encode_bytes(&buffer[..n]),
                },
            );
            self.apply(&mut inner, surface, effects);
            let watchers: Vec<_> = inner
                .attached
                .get(&surface)
                .into_iter()
                .flatten()
                .filter_map(|id| inner.clients.get(id).cloned())
                .collect();
            self.publish(inner);
            // Flow control, outside the lock.
            for client in watchers {
                let since = Instant::now();
                while client.backlog() > BACKLOG_LIMIT && !client.closed() {
                    if since.elapsed() > BACKLOG_PATIENCE {
                        client.close();
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
    }

    pub fn apply(&self, inner: &mut Inner, surface: Id, effects: Effects) {
        if let Some(title) = effects.title {
            let title = clip(title, 200);
            if let Some(s) = inner.state.surface_mut(surface)
                && s.title != title
            {
                s.title = title;
                inner.touch();
            }
        }
        let config = &inner.config;
        let (cwd, progress, notices) = (
            config.osc_cwd,
            config.osc_progress,
            config.osc_notifications,
        );
        if let Some(dir) = effects.cwd.filter(|d| cwd && d.is_dir())
            && let Some(s) = inner.state.surface_mut(surface)
            && s.cwd != dir
        {
            s.cwd = dir;
            inner.touch();
        }
        if let Some(progress) = effects.progress.filter(|_| progress)
            && let Some(at) = inner.state.locate(surface)
            && let Some(ws) = inner.state.workspace_mut(at.workspace)
        {
            ws.progress = progress.map(|value| Progress { value, label: None });
        }
        if inner.config.program_status {
            if effects.status_query
                && let Some(t) = inner.terminals.get(&surface)
            {
                t.write(crate::osc::QUERY_REPLY.to_vec());
            }
            for status in effects.statuses {
                Self::report_status(inner, surface, status);
            }
            for notice in effects.status_notices {
                self.notify(inner, surface, notice, false);
            }
        }
        for notice in effects.notices.into_iter().filter(|_| notices) {
            self.notify(inner, surface, notice, false);
        }
    }

    /// Shows a program's OSC 7501 status in its workspace's status list and
    /// progress bar.
    fn report_status(inner: &mut Inner, surface: Id, status: Status) {
        let Some(at) = inner.state.locate(surface) else {
            return;
        };
        // Colour entries from the theme, so they suit it.
        let theme = inner.theme;
        let Some(ws) = inner.state.workspace_mut(at.workspace) else {
            return;
        };
        let key = clip(format!("7501:{}", status.key), 64);
        let (color, show) = match status.state {
            Phase::Clear => (None, false),
            Phase::Idle => (None, true),
            Phase::Working => (Some(theme.accent), true),
            Phase::Blocked => (Some(theme.warning), true),
            Phase::Done => (Some(theme.ok), true),
            Phase::Error => (Some(theme.danger), true),
        };
        let label = if status.msg.is_empty() {
            status.title.clone()
        } else {
            status.msg.clone()
        };
        if !show {
            ws.status.remove(&key);
        } else if ws.status.len() < 32 || ws.status.contains_key(&key) {
            let value = match (status.state, label.is_empty()) {
                (_, false) => format!("{}: {label}", status.state.name()),
                (_, true) => status.state.name().to_string(),
            };
            ws.status.insert(
                key,
                StatusEntry {
                    value: clip(value, 200),
                    color: color.map(|c| format!("#{c:06x}")),
                },
            );
        }
        match (status.state, status.progress) {
            (Phase::Working | Phase::Blocked, Some(p)) => {
                ws.progress = Some(Progress {
                    value: f32::from(p) / 100.0,
                    label: (!label.is_empty()).then(|| clip(label, 100)),
                });
            }
            (Phase::Working | Phase::Blocked, None) => {}
            _ => ws.progress = None,
        }
    }

    /// Records a notification. The system is told of it if nobody is looking at
    /// the terminal, or regardless when `system` is set.
    fn notify(&self, inner: &mut Inner, surface: Id, notice: Notice, system: bool) {
        let Notice {
            title,
            subtitle,
            body,
        } = notice;
        let Some(at) = inner.state.locate(surface) else {
            return;
        };
        let title = if title.is_empty() {
            inner
                .state
                .surface(surface)
                .map(Surface::label)
                .unwrap_or_default()
        } else {
            title
        };
        let (title, body) = (clip(title, 200), clip(body, 1000));
        let unread = !inner.watched(surface);
        if system || (unread && inner.config.desktop_notifications) {
            crate::platform::desktop_notification(&title, &body);
        }
        let id = inner.state.alloc_id();
        let notifications = &mut inner.state.notifications;
        notifications.push(Notification {
            id,
            workspace: at.workspace,
            surface,
            title,
            subtitle: subtitle.map(|s| clip(s, 200)),
            body,
            unread,
            time: now(),
        });
        let excess = notifications.len().saturating_sub(MAX_NOTIFICATIONS);
        notifications.drain(..excess);
        inner.touch();
    }

    /// The program in a terminal finished by itself.
    fn exited(&self, surface: Id) {
        let mut inner = self.lock();
        if inner.shutting_down || !inner.terminals.contains_key(&surface) {
            return;
        }
        self.discard(&mut inner, surface);
        inner.state.remove_surface(surface);
        inner.read_watched();
        inner.touch();
        self.publish(inner);
    }

    /// Drops a terminal and its saved history. Dropping the PTY hangs up the
    /// processes in it.
    fn discard(&self, inner: &mut Inner, surface: Id) {
        if let Some(terminal) = inner.terminals.remove(&surface) {
            terminal.hang_up();
        }
        inner.attached.remove(&surface);
        let path = self.history_path(surface);
        if let Err(err) = std::fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("lmuxd: removing {}: {err}", path.display());
        }
    }

    /// Writes histories and, if changed, the state.
    pub fn save(&self, inner: &mut Inner) {
        for (id, terminal) in &mut inner.terminals {
            if let Err(err) = terminal.history.flush(&self.history_path(*id)) {
                eprintln!("lmuxd: saving history of terminal {id}: {err}");
            }
        }
        if inner.unsaved {
            let result = serde_json::to_vec_pretty(&inner.state)
                .map_err(std::io::Error::from)
                .and_then(|data| replace_file(&self.state_file, &data, true));
            match result {
                Ok(()) => inner.unsaved = false,
                Err(err) => eprintln!("lmuxd: saving state: {err}"),
            }
        }
    }

    /// Presses Ctrl+C in each terminal that is running a program, as a person
    /// closing it would, so programs can say goodbye (Claude Code prints how to
    /// resume the session) before the output is saved. Waits a few seconds.
    fn interrupt_programs(&self) {
        const INTERRUPT: u8 = 0x03;
        // Some programs, Claude Code among them, exit on the second in quick
        // succession.
        const GAP: Duration = Duration::from_millis(300);
        const LIMIT: Duration = Duration::from_secs(5);
        let busy = |sent: &mut dyn FnMut(&Terminal)| {
            let inner = self.lock();
            let mut any = false;
            for terminal in inner.terminals.values().filter(|t| t.busy()) {
                any = true;
                sent(terminal);
            }
            any
        };
        let start = Instant::now();
        for _ in 0..2 {
            if !busy(&mut |t| t.write(vec![INTERRUPT])) {
                return;
            }
            std::thread::sleep(GAP);
        }
        while start.elapsed() < LIMIT && busy(&mut |_| {}) {
            std::thread::sleep(Duration::from_millis(100));
        }
        // Let the last output arrive.
        std::thread::sleep(Duration::from_millis(300));
    }

    /// Stops the daemon, giving the programs in terminals a moment to finish.
    pub fn shutdown(&self) -> ! {
        self.interrupt_programs();
        let mut inner = self.lock();
        inner.shutting_down = true;
        inner.unsaved = true;
        self.save(&mut inner);
        let _ = std::fs::remove_file(lmux_core::paths::socket_path());
        // Exiting closes every PTY, which hangs up the shells.
        std::process::exit(0);
    }

    /// Creates a terminal and returns the surface to put in the tree.
    fn new_surface(
        self: &Arc<Self>,
        inner: &mut Inner,
        workspace: Id,
        group: Option<Id>,
        spawn: &Spawn,
        inherit_from: Option<Id>,
    ) -> Result<Surface> {
        let settings = group
            .and_then(|id| inner.state.group(id))
            .map(|g| g.settings.clone())
            .unwrap_or_default();
        // A directory that has since disappeared is passed over.
        let cwd = spawn
            .cwd
            .clone()
            .or_else(|| settings.cwd.filter(|d| d.is_dir()))
            .or_else(|| spawn.fallback_cwd.clone().filter(|d| d.is_dir()))
            .or_else(|| {
                inherit_from
                    .and_then(|id| inner.state.surface(id))
                    .map(|s| s.cwd.clone())
            })
            .unwrap_or_else(lmux_core::paths::home);
        if spawn.cwd.is_some() && !cwd.is_dir() {
            bail!("no such directory: {}", cwd.display());
        }
        let id = inner.state.alloc_id();
        // Never resurrect history left behind by an earlier terminal.
        let _ = std::fs::remove_file(self.history_path(id));
        let launch = Launch {
            surface: id,
            workspace,
            cwd: &cwd,
        };
        self.start_terminal(inner, launch, None)?;
        if let Some(command) = spawn.command.as_ref().or(settings.command.as_ref())
            && let Some(t) = inner.terminals.get(&id)
        {
            t.write(format!("{}\r", command.replace('\n', "\r")).into_bytes());
        }
        Ok(Surface {
            id,
            name: spawn.name.clone(),
            title: String::new(),
            cwd,
            resume_command: None,
        })
    }

    fn surface_or_focused(inner: &Inner, surface: Option<Id>) -> Result<Id> {
        let id = surface
            .or_else(|| inner.state.focused_surface())
            .ok_or_else(|| anyhow!("there are no terminals"))?;
        if inner.state.surface(id).is_none() {
            bail!("no terminal with id {id}");
        }
        Ok(id)
    }

    fn workspace_or_active(inner: &mut Inner, workspace: Option<Id>) -> Result<&mut Workspace> {
        let id = workspace
            .or_else(|| inner.state.active().map(|w| w.id))
            .ok_or_else(|| anyhow!("there are no workspaces"))?;
        inner
            .state
            .workspace_mut(id)
            .ok_or_else(|| anyhow!("no workspace with id {id}"))
    }

    fn terminal(inner: &mut Inner, surface: Id) -> Result<&mut Terminal> {
        inner
            .terminals
            .get_mut(&surface)
            .ok_or_else(|| anyhow!("no running terminal with id {surface}"))
    }

    fn check_group(inner: &Inner, group: Option<Id>) -> Result<()> {
        match group {
            Some(id) if inner.state.group(id).is_none() => bail!("no group with id {id}"),
            _ => Ok(()),
        }
    }

    fn new_workspace(
        self: &Arc<Self>,
        inner: &mut Inner,
        group: Option<Id>,
        name: Option<String>,
        spawn: Spawn,
    ) -> Result<Value> {
        Self::check_group(inner, group)?;
        let from = inner.state.focused_surface();
        let id = inner.state.alloc_id();
        let surface = self.new_surface(inner, id, group, &spawn, from)?;
        let surface_id = surface.id;
        let pane = inner.state.alloc_id();
        inner.state.workspaces.push(Workspace {
            id,
            name,
            group,
            root: Node::Pane(Pane {
                id: pane,
                surfaces: vec![surface],
                active: 0,
            }),
            focused_pane: pane,
            status: Default::default(),
            progress: None,
            logs: Vec::new(),
            branch: None,
            ports: Vec::new(),
        });
        if !spawn.background || inner.state.active_workspace.is_none() {
            inner.state.active_workspace = Some(id);
        }
        Ok(json!({ "workspace": id, "pane": pane, "surface": surface_id }))
    }

    pub fn handle(self: &Arc<Self>, client: ClientId, command: Command) -> Result<Value> {
        if matches!(command, Command::Shutdown) {
            // Let the response reach the client first.
            let daemon = self.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                daemon.shutdown();
            });
            return Ok(Value::Null);
        }
        let mut guard = self.lock();
        let inner = &mut *guard;
        if inner.shutting_down {
            bail!("the daemon is shutting down");
        }
        let mut changed = true;
        let result = match command {
            Command::Ping => {
                changed = false;
                json!({
                    "pong": true,
                    "pid": std::process::id(),
                    "version": lmux_core::VERSION,
                    "protocol": lmux_core::protocol::VERSION,
                })
            }
            Command::GetState => {
                changed = false;
                serde_json::to_value(&inner.state)?
            }
            Command::Subscribe => {
                changed = false;
                let message = line(&Message::State {
                    state: Box::new(inner.state.clone()),
                });
                if let Some(c) = inner.clients.get_mut(&client) {
                    c.subscribed = true;
                    c.send(Arc::new(message));
                }
                Value::Null
            }
            Command::Attach { surface } => {
                changed = false;
                Self::terminal(inner, surface)?;
                let handle = inner
                    .clients
                    .get(&client)
                    .ok_or_else(|| anyhow!("disconnected"))?;
                handle.send(Arc::new(line(&Message::Reset { surface })));
                for frame in inner.terminals[&surface].history.frames() {
                    let message = match frame {
                        Frame::Output(data) => Message::Output {
                            surface,
                            data: encode_bytes(data),
                        },
                        &Frame::Resize { cols, rows } => Message::Resized {
                            surface,
                            cols,
                            rows,
                        },
                    };
                    handle.send(Arc::new(line(&message)));
                }
                inner.attached.entry(surface).or_default().insert(client);
                Value::Null
            }
            Command::NewGroup { name, settings } => {
                let settings = settings.validated().map_err(|e| anyhow!(e))?;
                let id = inner.state.alloc_id();
                inner.state.groups.push(Group {
                    id,
                    name: clip(name, 100),
                    collapsed: false,
                    settings,
                });
                json!({ "group": id })
            }
            Command::SetGroupSettings { group, settings } => {
                let settings = settings.validated().map_err(|e| anyhow!(e))?;
                let g = inner.state.groups.iter_mut().find(|g| g.id == group);
                g.ok_or_else(|| anyhow!("no group with id {group}"))?
                    .settings = settings;
                Value::Null
            }
            Command::RenameGroup { group, name } => {
                let g = inner.state.groups.iter_mut().find(|g| g.id == group);
                g.ok_or_else(|| anyhow!("no group with id {group}"))?.name = clip(name, 100);
                Value::Null
            }
            Command::DeleteGroup { group } => {
                Self::check_group(inner, Some(group))?;
                inner.state.groups.retain(|g| g.id != group);
                for ws in &mut inner.state.workspaces {
                    if ws.group == Some(group) {
                        ws.group = None;
                    }
                }
                Value::Null
            }
            Command::SetGroupCollapsed { group, collapsed } => {
                let g = inner.state.groups.iter_mut().find(|g| g.id == group);
                g.ok_or_else(|| anyhow!("no group with id {group}"))?
                    .collapsed = collapsed;
                Value::Null
            }
            Command::NewWorkspace { group, name, spawn } => {
                self.new_workspace(inner, group, name, spawn)?
            }
            Command::RenameWorkspace { workspace, name } => {
                Self::workspace_or_active(inner, Some(workspace))?.name =
                    name.filter(|n| !n.is_empty()).map(|n| clip(n, 100));
                Value::Null
            }
            Command::CloseWorkspace { workspace } => {
                let surfaces: Vec<Id> = Self::workspace_or_active(inner, Some(workspace))?
                    .root
                    .panes()
                    .iter()
                    .flat_map(|p| p.surfaces.iter().map(|s| s.id))
                    .collect();
                for id in surfaces {
                    self.discard(inner, id);
                }
                inner.state.remove_workspace(workspace);
                Value::Null
            }
            Command::SelectWorkspace { workspace } => {
                Self::workspace_or_active(inner, Some(workspace))?;
                inner.state.active_workspace = Some(workspace);
                Value::Null
            }
            Command::MoveWorkspace {
                workspace,
                group,
                before,
            } => {
                Self::check_group(inner, group)?;
                let list = &mut inner.state.workspaces;
                let from = list
                    .iter()
                    .position(|w| w.id == workspace)
                    .ok_or_else(|| anyhow!("no workspace with id {workspace}"))?;
                if before != Some(workspace) {
                    let mut moved = list.remove(from);
                    moved.group = group;
                    let to = before
                        .and_then(|b| list.iter().position(|w| w.id == b))
                        .unwrap_or(list.len());
                    list.insert(to, moved);
                }
                Value::Null
            }
            Command::Move { source, target } => {
                inner
                    .state
                    .move_item(source, target)
                    .map_err(|e| anyhow!(e))?;
                Value::Null
            }
            Command::NewSurface {
                workspace,
                pane,
                spawn,
            } => {
                if inner.state.workspaces.is_empty() && workspace.is_none() && pane.is_none() {
                    self.new_workspace(inner, None, None, spawn)?
                } else {
                    let workspace = match pane {
                        Some(pane) => inner
                            .state
                            .workspaces
                            .iter()
                            .find(|w| w.root.pane(pane).is_some())
                            .map(|w| w.id)
                            .ok_or_else(|| anyhow!("no pane with id {pane}"))?,
                        None => Self::workspace_or_active(inner, workspace)?.id,
                    };
                    let ws = Self::workspace_or_active(inner, Some(workspace))?;
                    let pane = pane.unwrap_or(ws.focused_pane);
                    let from = ws
                        .root
                        .pane(pane)
                        .and_then(Pane::active_surface)
                        .map(|s| s.id);
                    let group = ws.group;
                    let surface = self.new_surface(inner, workspace, group, &spawn, from)?;
                    let id = surface.id;
                    let target = Self::workspace_or_active(inner, Some(workspace))?
                        .root
                        .pane_mut(pane)
                        .ok_or_else(|| anyhow!("no pane with id {pane}"))?;
                    let at = (target.active + 1).min(target.surfaces.len());
                    target.surfaces.insert(at, surface);
                    if !spawn.background {
                        inner.state.focus_surface(id);
                    }
                    json!({ "workspace": workspace, "pane": pane, "surface": id })
                }
            }
            Command::Split {
                surface,
                direction,
                spawn,
            } => {
                let from = Self::surface_or_focused(inner, surface)?;
                let at = inner.state.locate(from).context("terminal vanished")?;
                let group = inner.state.workspace(at.workspace).and_then(|w| w.group);
                let new = self.new_surface(inner, at.workspace, group, &spawn, Some(from))?;
                let id = new.id;
                let pane = inner.state.alloc_id();
                let split = inner.state.alloc_id();
                let ws = Self::workspace_or_active(inner, Some(at.workspace))?;
                ws.root.split(
                    at.pane,
                    direction,
                    split,
                    Node::Pane(Pane {
                        id: pane,
                        surfaces: vec![new],
                        active: 0,
                    }),
                );
                if !spawn.background {
                    inner.state.focus_surface(id);
                }
                json!({ "workspace": at.workspace, "pane": pane, "surface": id })
            }
            Command::CloseSurface { surface } => {
                Self::surface_or_focused(inner, Some(surface))?;
                self.discard(inner, surface);
                inner.state.remove_surface(surface);
                Value::Null
            }
            Command::RenameSurface { surface, name } => {
                let s = inner
                    .state
                    .surface_mut(surface)
                    .ok_or_else(|| anyhow!("no terminal with id {surface}"))?;
                s.name = name.filter(|n| !n.is_empty()).map(|n| clip(n, 100));
                Value::Null
            }
            Command::FocusSurface { surface } => {
                if !inner.state.focus_surface(surface) {
                    bail!("no terminal with id {surface}");
                }
                Value::Null
            }
            Command::FocusDirection { direction } => {
                let ws = Self::workspace_or_active(inner, None)?;
                if let Some(pane) = ws.root.neighbor(ws.focused_pane, direction) {
                    ws.focused_pane = pane;
                }
                Value::Null
            }
            Command::SetRatio { split, ratio } => {
                if !ratio.is_finite()
                    || !inner
                        .state
                        .workspaces
                        .iter_mut()
                        .any(|w| w.root.set_ratio(split, ratio))
                {
                    bail!("no split with id {split}");
                }
                Value::Null
            }
            Command::Input { surface, data } => {
                changed = false;
                let bytes = decode_bytes(&data)?;
                Self::terminal(inner, surface)?.write(bytes);
                Value::Null
            }
            Command::SendText { surface, text } => {
                changed = false;
                let id = Self::surface_or_focused(inner, surface)?;
                let bytes = text.replace("\r\n", "\r").replace('\n', "\r").into_bytes();
                Self::terminal(inner, id)?.write(bytes);
                json!({ "surface": id })
            }
            Command::SendKey { surface, key } => {
                changed = false;
                let id = Self::surface_or_focused(inner, surface)?;
                let terminal = Self::terminal(inner, id)?;
                let bytes = keys::parse(&key)
                    .and_then(|(k, mods)| keys::encode(&k, mods, terminal.app_cursor()))
                    .ok_or_else(|| anyhow!("unknown key: {key}"))?;
                terminal.write(bytes);
                json!({ "surface": id })
            }
            Command::Resize {
                surface,
                cols,
                rows,
            } => {
                changed = false;
                let (cols, rows) = (cols.clamp(2, 1000), rows.clamp(1, 500));
                if Self::terminal(inner, surface)?.resize(cols, rows) {
                    inner.send_attached(
                        surface,
                        &Message::Resized {
                            surface,
                            cols,
                            rows,
                        },
                    );
                }
                Value::Null
            }
            Command::ReadScreen {
                surface,
                scrollback,
                lines,
            } => {
                changed = false;
                let id = Self::surface_or_focused(inner, surface)?;
                let mut text = Self::terminal(inner, id)?.text(scrollback);
                if let Some(n) = lines {
                    text.drain(..text.len().saturating_sub(n));
                }
                json!({ "surface": id, "text": text.join("\n") })
            }
            Command::ClearHistory { surface } => {
                changed = false;
                let clear = Self::terminal(inner, surface)?.clear_history();
                inner.send_attached(
                    surface,
                    &Message::Output {
                        surface,
                        data: encode_bytes(clear),
                    },
                );
                Value::Null
            }
            Command::SetResume { surface, command } => {
                let id = Self::surface_or_focused(inner, surface)?;
                if let Some(s) = inner.state.surface_mut(id) {
                    s.resume_command = command.filter(|c| !c.trim().is_empty());
                }
                json!({ "surface": id })
            }
            Command::Notify {
                surface,
                title,
                subtitle,
                body,
                system,
            } => {
                let id = Self::surface_or_focused(inner, surface)?;
                let notice = Notice {
                    title,
                    subtitle,
                    body,
                };
                self.notify(inner, id, notice, system);
                json!({ "surface": id })
            }
            Command::MarkRead { surface } => {
                inner.state.mark_read(surface);
                Value::Null
            }
            Command::ReloadConfig => {
                inner.config = Config::load();
                inner.theme = lmux_core::theme::resolve(&inner.config.theme);
                Value::Null
            }
            Command::ClearNotifications => {
                inner.state.notifications.clear();
                Value::Null
            }
            Command::WindowFocus { focused } => {
                if let Some(c) = inner.clients.get_mut(&client) {
                    c.focused = focused;
                }
                Value::Null
            }
            Command::SetStatus {
                workspace,
                key,
                value,
                color,
            } => {
                let ws = Self::workspace_or_active(inner, workspace)?;
                match value {
                    Some(value) => {
                        if ws.status.len() >= 32 && !ws.status.contains_key(&key) {
                            bail!("too many status entries");
                        }
                        ws.status.insert(
                            clip(key, 64),
                            StatusEntry {
                                value: clip(value, 200),
                                color,
                            },
                        );
                    }
                    None => {
                        ws.status.remove(&key);
                    }
                }
                Value::Null
            }
            Command::SetProgress {
                workspace,
                value,
                label,
            } => {
                if value.is_some_and(|v| !v.is_finite()) {
                    bail!("progress must be a number");
                }
                Self::workspace_or_active(inner, workspace)?.progress = value.map(|v| Progress {
                    value: v.clamp(0.0, 1.0),
                    label: label.map(|l| clip(l, 100)),
                });
                Value::Null
            }
            Command::Log {
                workspace,
                level,
                message,
            } => {
                let ws = Self::workspace_or_active(inner, workspace)?;
                ws.logs.push(LogEntry {
                    level: clip(level, 16),
                    message: clip(message, 1000),
                    time: now(),
                });
                let excess = ws.logs.len().saturating_sub(MAX_LOGS);
                ws.logs.drain(..excess);
                Value::Null
            }
            Command::ClearLog { workspace } => {
                Self::workspace_or_active(inner, workspace)?.logs.clear();
                Value::Null
            }
            Command::Shutdown => unreachable!("handled above"),
        };
        if changed {
            inner.read_watched();
            inner.touch();
        }
        self.publish(guard);
        Ok(result)
    }

    /// Removes a departed client.
    pub fn disconnect(&self, client: ClientId) {
        let mut inner = self.lock();
        inner.clients.remove(&client);
        for watchers in inner.attached.values_mut() {
            watchers.remove(&client);
        }
    }
}
