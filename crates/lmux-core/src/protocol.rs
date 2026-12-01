//! Wire protocol: newline-delimited JSON over a Unix socket.
//!
//! A request is `{"id":1,"method":"send_text","params":{...}}`. The daemon
//! answers with a `response` message carrying the same id. Connections that
//! have subscribed or attached also receive unsolicited event messages.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::{Direction, GroupSettings, Id, MoveSource, MoveTarget, State};

/// Raised whenever commands or their meaning change. The daemon outlives
/// upgrades, so clients check they are talking to a matching one.
pub const VERSION: u64 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub id: u64,
    #[serde(flatten)]
    pub command: Command,
}

/// Where and how to start a new terminal.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Spawn {
    /// Where to start, overriding everything else.
    pub cwd: Option<PathBuf>,
    /// Used when neither `cwd` nor the group names a directory. Without it the
    /// cwd of the terminal this one is opened from applies.
    pub fallback_cwd: Option<PathBuf>,
    /// Typed into the new shell, so the shell stays open when it finishes.
    /// Defaults to the group's command.
    pub command: Option<String>,
    pub name: Option<String>,
    /// Leave the user's focus where it is.
    pub background: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Command {
    Ping,
    GetState,
    /// Receive `state` events from now on (and one immediately).
    Subscribe,
    /// Receive a terminal's history followed by its live output.
    Attach {
        surface: Id,
    },

    NewGroup {
        name: String,
        #[serde(default)]
        settings: GroupSettings,
    },
    /// Replaces all of a group's settings.
    SetGroupSettings {
        group: Id,
        settings: GroupSettings,
    },
    RenameGroup {
        group: Id,
        name: String,
    },
    /// Its workspaces become ungrouped.
    DeleteGroup {
        group: Id,
    },
    SetGroupCollapsed {
        group: Id,
        collapsed: bool,
    },

    NewWorkspace {
        group: Option<Id>,
        #[serde(default)]
        spawn: Spawn,
        name: Option<String>,
    },
    RenameWorkspace {
        workspace: Id,
        name: Option<String>,
    },
    CloseWorkspace {
        workspace: Id,
    },
    SelectWorkspace {
        workspace: Id,
    },
    /// Changes a workspace's group and, optionally, places it before another.
    MoveWorkspace {
        workspace: Id,
        group: Option<Id>,
        before: Option<Id>,
    },

    /// Rearranges running terminals: into tabs, splits or workspaces.
    Move {
        source: MoveSource,
        target: MoveTarget,
    },

    /// Opens a new tab. The target pane is `pane`, else the focused pane of
    /// `workspace`, else the focused pane of the active workspace.
    NewSurface {
        workspace: Option<Id>,
        pane: Option<Id>,
        #[serde(default)]
        spawn: Spawn,
    },
    Split {
        surface: Option<Id>,
        direction: Direction,
        #[serde(default)]
        spawn: Spawn,
    },
    CloseSurface {
        surface: Id,
    },
    RenameSurface {
        surface: Id,
        name: Option<String>,
    },
    FocusSurface {
        surface: Id,
    },
    FocusDirection {
        direction: Direction,
    },
    SetRatio {
        split: Id,
        ratio: f32,
    },

    /// Raw bytes for the terminal, base64 encoded.
    Input {
        surface: Id,
        data: String,
    },
    /// Text as if typed: newlines become carriage returns.
    SendText {
        surface: Option<Id>,
        text: String,
    },
    /// A named key such as `enter`, `ctrl+c` or `up`.
    SendKey {
        surface: Option<Id>,
        key: String,
    },
    Resize {
        surface: Id,
        cols: u16,
        rows: u16,
    },
    ReadScreen {
        surface: Option<Id>,
        /// Include scrollback, not just the visible screen.
        #[serde(default)]
        scrollback: bool,
        /// Keep only the last N lines.
        lines: Option<usize>,
    },
    ClearHistory {
        surface: Id,
    },
    SetResume {
        surface: Option<Id>,
        command: Option<String>,
    },

    Notify {
        surface: Option<Id>,
        title: String,
        subtitle: Option<String>,
        body: String,
        /// Raise a system notification even if the terminal is in view.
        #[serde(default)]
        system: bool,
    },
    MarkRead {
        surface: Id,
    },
    ClearNotifications,
    /// Rereads the config file. Applies to terminals started from now on.
    ReloadConfig,
    /// Lets the daemon suppress notifications for the terminal being watched.
    WindowFocus {
        focused: bool,
    },

    SetStatus {
        workspace: Option<Id>,
        key: String,
        /// `None` removes the entry.
        value: Option<String>,
        color: Option<String>,
    },
    SetProgress {
        workspace: Option<Id>,
        /// `None` clears the bar.
        value: Option<f32>,
        label: Option<String>,
    },
    Log {
        workspace: Option<Id>,
        level: String,
        message: String,
    },
    ClearLog {
        workspace: Option<Id>,
    },

    /// Saves everything and stops the daemon, ending all terminal processes.
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Response {
        id: u64,
        #[serde(default)]
        result: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    State {
        state: Box<State>,
    },
    /// Discard the local copy of a terminal; its history follows.
    Reset {
        surface: Id,
    },
    Output {
        surface: Id,
        /// base64
        data: String,
    },
    Resized {
        surface: Id,
        cols: u16,
        rows: u16,
    },
}

pub fn encode_bytes(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub fn decode_bytes(text: &str) -> anyhow::Result<Vec<u8>> {
    use base64::Engine;
    Ok(base64::engine::general_purpose::STANDARD.decode(text)?)
}

/// Serializes a message as one protocol line.
pub fn line<T: Serialize>(value: &T) -> Vec<u8> {
    // Serializing these types cannot fail: no maps with non-string keys.
    let mut out = serde_json::to_vec(value).expect("protocol types serialize");
    out.push(b'\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_and_struct_commands_parse_from_hand_written_json() {
        let ping: Request = serde_json::from_str(r#"{"id":1,"method":"ping"}"#).unwrap();
        assert!(matches!(ping.command, Command::Ping));
        let send: Request =
            serde_json::from_str(r#"{"id":2,"method":"send_text","params":{"text":"ls\n"}}"#)
                .unwrap();
        assert!(matches!(
            send.command,
            Command::SendText { surface: None, .. }
        ));
    }
}
