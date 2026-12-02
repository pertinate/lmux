//! `lmux`: control a running lmux session from the command line.

use std::io::Read;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use lmux_core::client::{Client, program_name};
use lmux_core::model::{Direction, GroupSettings, Id, MoveSource, MoveTarget, Node, State};
use lmux_core::protocol::{Command, Spawn};
use serde_json::{Value, json};

#[derive(Parser)]
#[command(
    name = "lmux",
    version = lmux_core::VERSION,
    about = "A terminal multiplexer. Run without a command to open the app.",
    after_help = "Inside an lmux terminal, commands act on that terminal and its workspace \
                  unless told otherwise. Elsewhere they act on whatever is focused."
)]
struct Cli {
    /// Print results as JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Args)]
struct SurfaceArg {
    /// Terminal id [default: this terminal, else the focused one]
    #[arg(short, long, value_name = "ID")]
    surface: Option<Id>,
}

impl SurfaceArg {
    fn get(&self) -> Option<Id> {
        self.surface.or_else(|| env_id("LMUX_SURFACE_ID"))
    }
}

#[derive(Args)]
struct WorkspaceArg {
    /// Workspace id or name [default: this workspace, else the active one]
    #[arg(short, long, value_name = "ID|NAME")]
    workspace: Option<String>,
}

impl WorkspaceArg {
    fn get(&self, client: &mut Client) -> Result<Option<Id>> {
        match &self.workspace {
            Some(spec) => Ok(Some(find_workspace(&client.state()?, spec)?)),
            // A terminal may have been moved since its shell started.
            None => Ok(match env_id("LMUX_SURFACE_ID") {
                Some(surface) => client.state()?.locate(surface).map(|at| at.workspace),
                None => env_id("LMUX_WORKSPACE_ID"),
            }),
        }
    }
}

#[derive(Args)]
struct SpawnArgs {
    /// Starting directory [default: the group's, else the current directory]
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Command to type into the new shell [default: the group's]
    #[arg(short, long)]
    command: Option<String>,
    /// Name to show for it
    #[arg(long)]
    name: Option<String>,
    /// Do not switch to the new terminal
    #[arg(short, long)]
    background: bool,
}

impl SpawnArgs {
    fn into_spawn(self) -> Result<Spawn> {
        Ok(Spawn {
            cwd: self.cwd.map(absolute).transpose()?,
            fallback_cwd: std::env::current_dir().ok(),
            command: self.command,
            name: self.name,
            background: self.background,
        })
    }
}

/// Resolves a path here, since the daemon has its own working directory.
fn absolute(path: PathBuf) -> Result<PathBuf> {
    let path = lmux_core::paths::expand_home(&path);
    std::path::absolute(&path).with_context(|| format!("resolving {}", path.display()))
}

#[derive(Args)]
struct GroupArgs {
    /// Where new terminals in the group start
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Command to type into new terminals in the group
    #[arg(short, long)]
    command: Option<String>,
    /// #rrggbb
    #[arg(long)]
    color: Option<String>,
}

impl GroupArgs {
    fn is_empty(&self) -> bool {
        self.cwd.is_none() && self.command.is_none() && self.color.is_none()
    }

    /// Overwrites the settings that were given.
    fn apply(self, settings: &mut GroupSettings) -> Result<()> {
        if let Some(cwd) = self.cwd {
            // An empty value clears it.
            settings.cwd = if cwd.as_os_str().is_empty() {
                None
            } else {
                Some(absolute(cwd)?)
            };
        }
        if let Some(command) = self.command {
            settings.command = Some(command);
        }
        if let Some(color) = self.color {
            settings.color = Some(color);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Side {
    Left,
    Right,
    Up,
    Down,
}

impl From<Side> for Direction {
    fn from(side: Side) -> Self {
        match side {
            Side::Left => Direction::Left,
            Side::Right => Direction::Right,
            Side::Up => Direction::Up,
            Side::Down => Direction::Down,
        }
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Open the app
    App,
    /// Show groups, workspaces, panes and terminals
    #[command(visible_alias = "ls")]
    Tree,

    /// Open a terminal with its own sidebar entry and print its id
    NewTerminal {
        /// Group id or name; created if no group has that name [default: ungrouped]
        #[arg(short, long)]
        group: Option<String>,
        #[command(flatten)]
        spawn: SpawnArgs,
    },
    /// Open a terminal as a tab in an existing workspace and print its id
    #[command(visible_alias = "new-surface")]
    NewTab {
        #[command(flatten)]
        workspace: WorkspaceArg,
        #[command(flatten)]
        spawn: SpawnArgs,
    },
    /// Split a pane and print the new terminal's id
    NewSplit {
        direction: Side,
        #[command(flatten)]
        surface: SurfaceArg,
        #[command(flatten)]
        spawn: SpawnArgs,
    },
    /// Type text into a terminal
    Send {
        /// Escapes \n, \r, \t, \e and \\ are interpreted. "-" reads stdin.
        #[arg(allow_hyphen_values = true)]
        text: String,
        #[command(flatten)]
        surface: SurfaceArg,
        /// Press Enter afterwards
        #[arg(short, long)]
        enter: bool,
        /// Send the text exactly as given
        #[arg(long)]
        raw: bool,
    },
    /// Press keys, e.g. `enter`, `ctrl+c`, `up`
    SendKey {
        #[arg(required = true)]
        keys: Vec<String>,
        #[command(flatten)]
        surface: SurfaceArg,
    },
    /// Print a terminal's contents
    ReadScreen {
        #[command(flatten)]
        surface: SurfaceArg,
        /// Include scrollback
        #[arg(long)]
        scrollback: bool,
        /// Only the last N lines
        #[arg(short = 'n', long)]
        lines: Option<usize>,
    },
    /// Move a terminal: beside another one, into its tabs, or out on its own
    MoveTerminal {
        #[command(flatten)]
        surface: SurfaceArg,
        /// The terminal to join
        #[arg(long, value_name = "ID", required_unless_present = "detach")]
        to: Option<Id>,
        /// Split on this side of it, instead of adding a tab
        #[arg(long, requires = "to")]
        side: Option<Side>,
        /// With --side, span all of that terminal's workspace
        #[arg(long, requires = "side")]
        full: bool,
        /// Give it a sidebar entry of its own
        #[arg(long, conflicts_with = "to")]
        detach: bool,
    },
    /// Switch to a terminal
    Focus {
        surface: Id,
    },
    /// Rename a terminal's tab; an empty name restores the automatic one
    Rename {
        name: String,
        #[command(flatten)]
        surface: SurfaceArg,
    },
    /// Close a terminal
    Close {
        #[command(flatten)]
        surface: SurfaceArg,
    },
    /// Forget a terminal's scrollback and saved history
    ClearHistory {
        #[command(flatten)]
        surface: SurfaceArg,
    },
    /// Set a command to run when this terminal is restored after a restart
    SetResume {
        #[arg(required_unless_present = "clear")]
        command: Option<String>,
        #[arg(long)]
        clear: bool,
        #[command(flatten)]
        surface: SurfaceArg,
    },

    /// Create a workspace
    NewWorkspace {
        title: Option<String>,
        /// Group id or name; created if no group has that name
        #[arg(short, long)]
        group: Option<String>,
        #[command(flatten)]
        spawn: SpawnArgs,
    },
    /// Switch to a workspace
    SelectWorkspace {
        workspace: String,
    },
    /// Rename a workspace; an empty name restores the automatic one
    RenameWorkspace {
        name: String,
        #[command(flatten)]
        workspace: WorkspaceArg,
    },
    /// Close a workspace and all its terminals
    CloseWorkspace {
        workspace: String,
    },
    /// Move a workspace into or out of a group
    MoveWorkspace {
        workspace: String,
        /// Group id or name; created if no group has that name
        #[arg(short, long, required_unless_present = "ungroup")]
        group: Option<String>,
        #[arg(long, conflicts_with = "group")]
        ungroup: bool,
    },

    /// Create a group of workspaces and print its id
    NewGroup {
        name: String,
        #[command(flatten)]
        settings: GroupArgs,
    },
    /// Show or change a group's settings; an empty value clears one
    SetGroup {
        group: String,
        #[command(flatten)]
        settings: GroupArgs,
    },
    RenameGroup {
        group: String,
        name: String,
    },
    /// Delete a group, keeping its workspaces
    DeleteGroup {
        group: String,
    },

    /// Raise a notification
    Notify {
        #[arg(short, long)]
        title: String,
        #[arg(long)]
        subtitle: Option<String>,
        #[arg(short, long, default_value = "")]
        body: String,
        /// Show a system notification even if you are viewing the terminal
        #[arg(long)]
        system: bool,
        #[command(flatten)]
        surface: SurfaceArg,
    },
    ListNotifications,
    ClearNotifications,

    /// Show a labelled value on a workspace in the sidebar
    SetStatus {
        key: String,
        value: String,
        /// #rrggbb
        #[arg(long)]
        color: Option<String>,
        #[command(flatten)]
        workspace: WorkspaceArg,
    },
    ClearStatus {
        key: String,
        #[command(flatten)]
        workspace: WorkspaceArg,
    },
    /// Show a progress bar (0.0 to 1.0) on a workspace
    SetProgress {
        value: f32,
        #[arg(long)]
        label: Option<String>,
        #[command(flatten)]
        workspace: WorkspaceArg,
    },
    ClearProgress {
        #[command(flatten)]
        workspace: WorkspaceArg,
    },
    /// Add a line to a workspace's log
    Log {
        message: String,
        #[arg(long, default_value = "info")]
        level: String,
        #[command(flatten)]
        workspace: WorkspaceArg,
    },
    ListLog {
        #[command(flatten)]
        workspace: WorkspaceArg,
    },
    ClearLog {
        #[command(flatten)]
        workspace: WorkspaceArg,
    },

    /// Show which terminal and workspace this is
    Identify,
    /// Check that the daemon is running
    Ping,
    /// Save everything and stop the daemon, ending all terminal processes
    Shutdown,
}

fn env_id(name: &str) -> Option<Id> {
    std::env::var(name).ok()?.parse().ok()
}

/// Matches an id, or else a unique name.
fn find<'a>(
    kind: &str,
    spec: &str,
    items: impl Iterator<Item = (Id, String)> + Clone + 'a,
) -> Result<Option<Id>> {
    if let Ok(id) = spec.parse::<Id>()
        && items.clone().any(|(i, _)| i == id)
    {
        return Ok(Some(id));
    }
    let mut named = items.filter(|(_, name)| name == spec);
    match (named.next(), named.next()) {
        (Some((id, _)), None) => Ok(Some(id)),
        (Some(_), Some(_)) => bail!("several {kind}s are named {spec:?}; use the id"),
        (None, _) => Ok(None),
    }
}

fn find_workspace(state: &State, spec: &str) -> Result<Id> {
    let items = state
        .workspaces
        .iter()
        .map(|w| (w.id, state.workspace_label(w)));
    find("workspace", spec, items)?.ok_or_else(|| anyhow!("no workspace {spec:?}"))
}

fn lookup_group(state: &State, spec: &str) -> Result<Option<Id>> {
    let items = state.groups.iter().map(|g| (g.id, g.name.clone()));
    find("group", spec, items)
}

fn find_group(client: &mut Client, spec: &str) -> Result<Id> {
    lookup_group(&client.state()?, spec)?.ok_or_else(|| anyhow!("no group {spec:?}"))
}

fn find_or_create_group(client: &mut Client, spec: &str) -> Result<Id> {
    if let Some(id) = lookup_group(&client.state()?, spec)? {
        return Ok(id);
    }
    let created = client.call(Command::NewGroup {
        name: spec.into(),
        settings: Default::default(),
    })?;
    created["group"]
        .as_u64()
        .ok_or_else(|| anyhow!("unexpected reply: {created}"))
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('e') => out.push('\x1b'),
            Some('\\') => out.push('\\'),
            Some(other) => out.extend(['\\', other]),
            None => out.push('\\'),
        }
    }
    out
}

fn print_tree(state: &State) {
    if state.workspaces.is_empty() && state.groups.is_empty() {
        println!("no workspaces");
        return;
    }
    let focused = state.focused_surface();
    let print_workspace = |id: Id, indent: &str| {
        let Some(ws) = state.workspace(id) else {
            return;
        };
        let active = if state.active().is_some_and(|a| a.id == id) {
            "*"
        } else {
            " "
        };
        let branch = ws
            .branch
            .as_ref()
            .map(|b| format!("  [{b}]"))
            .unwrap_or_default();
        println!(
            "{indent}{active} workspace {id}  {}{branch}",
            state.workspace_label(ws)
        );
        print_node(state, &ws.root, focused, &format!("{indent}    "));
    };
    for group in &state.groups {
        let cwd = group
            .settings
            .cwd
            .as_ref()
            .map(|c| format!("  {}", c.display()))
            .unwrap_or_default();
        println!("group {}  {}{cwd}", group.id, group.name);
        for ws in state
            .workspaces
            .iter()
            .filter(|w| w.group == Some(group.id))
        {
            print_workspace(ws.id, "  ");
        }
    }
    for ws in state
        .workspaces
        .iter()
        .filter(|w| w.group.is_none_or(|g| state.group(g).is_none()))
    {
        print_workspace(ws.id, "");
    }
}

fn print_node(state: &State, node: &Node, focused: Option<Id>, indent: &str) {
    for pane in node.panes() {
        println!("{indent}pane {}", pane.id);
        for s in &pane.surfaces {
            let mark = if focused == Some(s.id) { "*" } else { " " };
            let unread = state
                .notifications
                .iter()
                .filter(|n| n.unread && n.surface == s.id)
                .count();
            let unread = if unread > 0 {
                format!("  ({unread} unread)")
            } else {
                String::new()
            };
            println!(
                "{indent}  {mark} terminal {}  {}  {}{unread}",
                s.id,
                s.label(),
                s.cwd.display()
            );
        }
    }
}

fn open_app() -> Result<()> {
    let program = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(program_name("lmux-app"))))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("lmux-app"));
    let mut command = std::process::Command::new(&program);
    // Becoming the app keeps its exit status and signals with the caller.
    #[cfg(unix)]
    let result = Err::<(), _>(std::os::unix::process::CommandExt::exec(&mut command));
    #[cfg(windows)]
    let result = command.spawn().map(drop);
    result.with_context(|| format!("starting {}", program.display()))
}

fn run(cli: Cli) -> Result<()> {
    let json_output = cli.json;
    let Some(command) = cli.command else {
        return open_app();
    };
    // These must not start a daemon.
    let mut client = match command {
        Cmd::App => return open_app(),
        Cmd::Ping | Cmd::Shutdown => Client::connect()?,
        _ => Client::connect_or_start()?,
    };
    if !matches!(command, Cmd::Ping | Cmd::Shutdown) && client.mismatched()? {
        eprintln!(
            "lmux: warning: the running daemon is from a different build. Run \
             `lmux shutdown` to replace it; this interrupts running programs, as Ctrl+C does, and keeps scrollback."
        );
    }
    // Commands that print something other than a new id.
    let result: Value = match command {
        Cmd::App => unreachable!("handled above"),
        Cmd::Tree => {
            let state = client.state()?;
            if json_output {
                serde_json::to_value(state)?
            } else {
                print_tree(&state);
                return Ok(());
            }
        }
        Cmd::NewTerminal { group, spawn } => {
            let spawn = spawn.into_spawn()?;
            // One name for both the sidebar entry and its tab.
            let name = spawn.name.clone();
            let group = group
                .map(|g| find_or_create_group(&mut client, &g))
                .transpose()?;
            let result = client.call(Command::NewWorkspace { group, name, spawn })?;
            return print_new(&result, "surface", json_output);
        }
        Cmd::NewTab { workspace, spawn } => {
            let explicit = workspace.workspace.is_some();
            let workspace = workspace.get(&mut client)?;
            // Open beside the calling terminal.
            let pane = match env_id("LMUX_SURFACE_ID") {
                Some(id) if !explicit => client.state()?.locate(id).map(|at| at.pane),
                _ => None,
            };
            let result = client.call(Command::NewSurface {
                workspace: workspace.filter(|_| pane.is_none()),
                pane,
                spawn: spawn.into_spawn()?,
            })?;
            return print_new(&result, "surface", json_output);
        }
        Cmd::NewSplit {
            direction,
            surface,
            spawn,
        } => {
            let result = client.call(Command::Split {
                surface: surface.get(),
                direction: direction.into(),
                spawn: spawn.into_spawn()?,
            })?;
            return print_new(&result, "surface", json_output);
        }
        Cmd::NewWorkspace {
            title,
            group,
            spawn,
        } => {
            let spawn = spawn.into_spawn()?;
            let group = group
                .map(|g| find_or_create_group(&mut client, &g))
                .transpose()?;
            let result = client.call(Command::NewWorkspace {
                group,
                name: title,
                spawn,
            })?;
            return print_new(&result, "workspace", json_output);
        }
        Cmd::NewGroup { name, settings } => {
            let mut new = GroupSettings::default();
            settings.apply(&mut new)?;
            let result = client.call(Command::NewGroup {
                name,
                settings: new,
            })?;
            return print_new(&result, "group", json_output);
        }
        Cmd::Send {
            text,
            surface,
            enter,
            raw,
        } => {
            let mut text = if text == "-" {
                let mut input = String::new();
                std::io::stdin().read_to_string(&mut input)?;
                input
            } else if raw {
                text
            } else {
                unescape(&text)
            };
            if enter {
                text.push('\r');
            }
            client.call(Command::SendText {
                surface: surface.get(),
                text,
            })?
        }
        Cmd::SendKey { keys, surface } => {
            let mut last = Value::Null;
            for key in keys {
                last = client.call(Command::SendKey {
                    surface: surface.get(),
                    key,
                })?;
            }
            last
        }
        Cmd::ReadScreen {
            surface,
            scrollback,
            lines,
        } => {
            let result = client.call(Command::ReadScreen {
                surface: surface.get(),
                scrollback,
                lines,
            })?;
            if !json_output {
                println!("{}", result["text"].as_str().unwrap_or_default());
                return Ok(());
            }
            result
        }
        Cmd::MoveTerminal {
            surface,
            to,
            side,
            full,
            detach: _,
        } => {
            let state = client.state()?;
            let surface = surface
                .get()
                .or(state.focused_surface())
                .context("there are no terminals")?;
            let target = match to {
                Some(to) => {
                    let at = state
                        .locate(to)
                        .with_context(|| format!("no terminal with id {to}"))?;
                    match side.map(Direction::from) {
                        Some(direction) if full => MoveTarget::Edge {
                            workspace: at.workspace,
                            direction,
                        },
                        Some(direction) => MoveTarget::Split {
                            pane: at.pane,
                            direction,
                        },
                        None => MoveTarget::Tab { pane: at.pane },
                    }
                }
                // Stay in the same group.
                None => MoveTarget::NewWorkspace {
                    group: state
                        .locate(surface)
                        .and_then(|at| state.workspace(at.workspace)?.group),
                },
            };
            client.call(Command::Move {
                source: MoveSource::Surface(surface),
                target,
            })?
        }
        Cmd::Focus { surface } => client.call(Command::FocusSurface { surface })?,
        Cmd::Rename { name, surface } => {
            let surface = surface
                .get()
                .or(client.state()?.focused_surface())
                .context("there are no terminals")?;
            client.call(Command::RenameSurface {
                surface,
                name: Some(name),
            })?
        }
        Cmd::Close { surface } => {
            let surface = surface
                .get()
                .or(client.state()?.focused_surface())
                .context("there are no terminals")?;
            client.call(Command::CloseSurface { surface })?
        }
        Cmd::ClearHistory { surface } => {
            let surface = surface
                .get()
                .or(client.state()?.focused_surface())
                .context("there are no terminals")?;
            client.call(Command::ClearHistory { surface })?
        }
        Cmd::SetResume {
            command,
            clear,
            surface,
        } => client.call(Command::SetResume {
            surface: surface.get(),
            command: command.filter(|_| !clear),
        })?,
        Cmd::SelectWorkspace { workspace } => {
            let workspace = find_workspace(&client.state()?, &workspace)?;
            client.call(Command::SelectWorkspace { workspace })?
        }
        Cmd::RenameWorkspace { name, workspace } => {
            let workspace = workspace
                .get(&mut client)?
                .or(client.state()?.active().map(|w| w.id))
                .context("there are no workspaces")?;
            client.call(Command::RenameWorkspace {
                workspace,
                name: Some(name),
            })?
        }
        Cmd::CloseWorkspace { workspace } => {
            let workspace = find_workspace(&client.state()?, &workspace)?;
            client.call(Command::CloseWorkspace { workspace })?
        }
        Cmd::MoveWorkspace {
            workspace,
            group,
            ungroup: _,
        } => {
            let workspace = find_workspace(&client.state()?, &workspace)?;
            let group = group
                .map(|g| find_or_create_group(&mut client, &g))
                .transpose()?;
            client.call(Command::MoveWorkspace {
                workspace,
                group,
                before: None,
            })?
        }
        Cmd::SetGroup { group, settings } => {
            let state = client.state()?;
            let id = lookup_group(&state, &group)?.ok_or_else(|| anyhow!("no group {group:?}"))?;
            let mut current = state.group(id).context("no such group")?.settings.clone();
            if settings.is_empty() {
                if json_output {
                    println!("{}", serde_json::to_value(&current)?);
                } else {
                    let cwd = current.cwd.map(|c| c.display().to_string());
                    println!("cwd      {}", cwd.unwrap_or_default());
                    println!("command  {}", current.command.unwrap_or_default());
                    println!("color    {}", current.color.unwrap_or_default());
                }
                return Ok(());
            }
            settings.apply(&mut current)?;
            client.call(Command::SetGroupSettings {
                group: id,
                settings: current,
            })?
        }
        Cmd::RenameGroup { group, name } => {
            let group = find_group(&mut client, &group)?;
            client.call(Command::RenameGroup { group, name })?
        }
        Cmd::DeleteGroup { group } => {
            let group = find_group(&mut client, &group)?;
            client.call(Command::DeleteGroup { group })?
        }
        Cmd::Notify {
            title,
            subtitle,
            body,
            system,
            surface,
        } => client.call(Command::Notify {
            surface: surface.get(),
            title,
            subtitle,
            body,
            system,
        })?,
        Cmd::ListNotifications => {
            let state = client.state()?;
            if !json_output {
                for n in &state.notifications {
                    let mark = if n.unread { "*" } else { " " };
                    println!("{mark} terminal {}  {}  {}", n.surface, n.title, n.body);
                }
                return Ok(());
            }
            serde_json::to_value(state.notifications)?
        }
        Cmd::ClearNotifications => client.call(Command::ClearNotifications)?,
        Cmd::SetStatus {
            key,
            value,
            color,
            workspace,
        } => {
            let workspace = workspace.get(&mut client)?;
            client.call(Command::SetStatus {
                workspace,
                key,
                value: Some(value),
                color,
            })?
        }
        Cmd::ClearStatus { key, workspace } => {
            let workspace = workspace.get(&mut client)?;
            client.call(Command::SetStatus {
                workspace,
                key,
                value: None,
                color: None,
            })?
        }
        Cmd::SetProgress {
            value,
            label,
            workspace,
        } => {
            let workspace = workspace.get(&mut client)?;
            client.call(Command::SetProgress {
                workspace,
                value: Some(value),
                label,
            })?
        }
        Cmd::ClearProgress { workspace } => {
            let workspace = workspace.get(&mut client)?;
            client.call(Command::SetProgress {
                workspace,
                value: None,
                label: None,
            })?
        }
        Cmd::Log {
            message,
            level,
            workspace,
        } => {
            let workspace = workspace.get(&mut client)?;
            client.call(Command::Log {
                workspace,
                level,
                message,
            })?
        }
        Cmd::ListLog { workspace } => {
            let id = workspace.get(&mut client)?;
            let state = client.state()?;
            let ws = match id {
                Some(id) => state.workspace(id),
                None => state.active(),
            }
            .context("no such workspace")?;
            if !json_output {
                for entry in &ws.logs {
                    println!("{:<8} {}", entry.level, entry.message);
                }
                return Ok(());
            }
            serde_json::to_value(&ws.logs)?
        }
        Cmd::ClearLog { workspace } => {
            let workspace = workspace.get(&mut client)?;
            client.call(Command::ClearLog { workspace })?
        }
        Cmd::Identify => {
            let state = client.state()?;
            let surface = env_id("LMUX_SURFACE_ID").filter(|&id| state.surface(id).is_some());
            let at = surface
                .or(state.focused_surface())
                .and_then(|id| state.locate(id).map(|at| (id, at)));
            let value = match at {
                Some((id, at)) => json!({
                    "inside_lmux": surface.is_some(),
                    "surface": id,
                    "pane": at.pane,
                    "workspace": at.workspace,
                }),
                None => json!({ "inside_lmux": false }),
            };
            println!("{value}");
            return Ok(());
        }
        Cmd::Ping => {
            let result = client.call(Command::Ping)?;
            if !json_output {
                println!("pong (daemon pid {})", result["pid"]);
                return Ok(());
            }
            result
        }
        Cmd::Shutdown => client.call(Command::Shutdown)?,
    };
    if json_output {
        println!("{result}");
    }
    Ok(())
}

/// Prints the id of something just created, for use in scripts.
fn print_new(result: &Value, key: &str, json_output: bool) -> Result<()> {
    if json_output {
        println!("{result}");
    } else {
        println!("{}", result[key]);
    }
    Ok(())
}

fn main() {
    // Exit quietly when piped into something like `head`.
    // SAFETY: restoring the default signal disposition.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL)
    };
    if let Err(err) = run(Cli::parse()) {
        eprintln!("lmux: {err:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_is_well_formed() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn unescapes() {
        assert_eq!(unescape(r"a\n\tb\\n\q"), "a\n\tb\\n\\q");
    }

    #[test]
    fn finds_by_id_then_name() {
        let items = || [(1, "a".to_string()), (2, "1".to_string())].into_iter();
        assert_eq!(find("x", "1", items()).unwrap(), Some(1));
        assert_eq!(find("x", "a", items()).unwrap(), Some(1));
        assert_eq!(find("x", "z", items()).unwrap(), None);
    }
}
