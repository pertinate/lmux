//! What differs between operating systems.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use lmux_core::model::Id;
use portable_pty::CommandBuilder;

/// The user's shell.
#[cfg(unix)]
pub fn default_shell() -> String {
    let fallback = if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else {
        "/bin/sh"
    };
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.into())
}

/// PowerShell 7 if installed, else the one that ships with Windows.
#[cfg(windows)]
pub fn default_shell() -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    if std::env::split_paths(&path).any(|dir| dir.join("pwsh.exe").is_file()) {
        "pwsh.exe".into()
    } else {
        "powershell.exe".into()
    }
}

pub fn prepare_shell(cmd: &mut CommandBuilder) {
    // Apps started from the Finder get a bare environment; as in Terminal.app,
    // a login shell and a UTF-8 locale make it whole.
    if cfg!(target_os = "macos") {
        cmd.arg("-l");
        if std::env::var_os("LANG").is_none() {
            cmd.env("LANG", "en_US.UTF-8");
        }
    }
}

/// Signals asking the daemon to stop.
#[cfg(unix)]
pub struct Termination(signal_hook::iterator::Signals);

#[cfg(unix)]
impl Termination {
    pub fn register() -> std::io::Result<Self> {
        use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
        signal_hook::iterator::Signals::new([SIGTERM, SIGINT, SIGHUP]).map(Self)
    }

    pub fn on_signal(mut self, stop: impl FnOnce() + Send + 'static) {
        std::thread::spawn(move || {
            if self.0.forever().next().is_some() {
                stop();
            }
        });
    }
}

/// A detached Windows process receives no such request. Periodic saves cover it
/// being ended at logoff.
#[cfg(windows)]
pub struct Termination;

#[cfg(windows)]
impl Termination {
    pub fn register() -> std::io::Result<Self> {
        Ok(Self)
    }

    pub fn on_signal(self, _stop: impl FnOnce() + Send + 'static) {}
}

/// Anyone who can connect can type into your terminals.
pub fn restrict_socket(socket: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    }
    // On Windows the containing directory's access control applies.
    #[cfg(windows)]
    let _ = socket;
    Ok(())
}

/// Shows a desktop notification where the system offers a simple way to.
pub fn desktop_notification(title: &str, body: &str) {
    let mut command;
    if cfg!(target_os = "linux") {
        command = Command::new("notify-send");
        command.args(["--app-name=lmux", "--", title, body]);
    } else if cfg!(target_os = "macos") {
        command = Command::new("osascript");
        // Passed as arguments so that the text is never run as script.
        command.args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            "--",
            title,
            body,
        ]);
    } else {
        return;
    }
    // The helper is optional.
    if let Ok(mut child) = command.stdin(Stdio::null()).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

#[cfg(target_os = "linux")]
mod process {
    use super::*;

    /// The current directory of each terminal's process.
    pub fn working_directories(processes: &[(Id, u32)]) -> Vec<(Id, PathBuf)> {
        processes
            .iter()
            .filter_map(|&(id, pid)| {
                let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
                cwd.is_dir().then_some((id, cwd))
            })
            .collect()
    }

    /// Socket inode → port for every listening TCP socket.
    fn listening_sockets() -> HashMap<u64, u16> {
        ["/proc/net/tcp", "/proc/net/tcp6"]
            .iter()
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .flat_map(|table| {
                table
                    .lines()
                    .skip(1)
                    .filter_map(parse_listener)
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn parse_listener(line: &str) -> Option<(u64, u16)> {
        let mut fields = line.split_whitespace();
        let local = fields.nth(1)?;
        // State 0A is LISTEN.
        if fields.nth(1)? != "0A" {
            return None;
        }
        let inode = fields.nth(5)?.parse().ok()?;
        let port = u16::from_str_radix(local.rsplit_once(':')?.1, 16).ok()?;
        Some((inode, port))
    }

    /// Ports listened on by each terminal's process tree.
    pub fn listening_ports(shells: &[(Id, u32)]) -> HashMap<Id, Vec<u16>> {
        let sockets = listening_sockets();
        if sockets.is_empty() {
            return HashMap::new();
        }
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            // The parent follows the parenthesised command name and the state.
            let parent = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse().ok());
            if let Some(parent) = parent {
                children.entry(parent).or_default().push(pid);
            }
        }
        shells
            .iter()
            .map(|&(surface, shell)| {
                let mut ports = Vec::new();
                let mut queue = vec![shell];
                while let Some(pid) = queue.pop() {
                    queue.extend(children.get(&pid).into_iter().flatten());
                    for fd in std::fs::read_dir(format!("/proc/{pid}/fd"))
                        .into_iter()
                        .flatten()
                        .flatten()
                    {
                        let port = std::fs::read_link(fd.path()).ok().and_then(|target| {
                            let inode = target
                                .to_str()?
                                .strip_prefix("socket:[")?
                                .strip_suffix(']')?;
                            sockets.get(&inode.parse().ok()?).copied()
                        });
                        ports.extend(port);
                    }
                }
                (surface, ports)
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn finds_a_real_listener() {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            assert!(listening_sockets().values().any(|&p| p == port));
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod process {
    use super::*;
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    /// The current directory of each terminal's process. PowerShell does not
    /// update this when changing location, unlike other shells.
    pub fn working_directories(processes: &[(Id, u32)]) -> Vec<(Id, PathBuf)> {
        let pids: Vec<Pid> = processes.iter().map(|&(_, p)| Pid::from_u32(p)).collect();
        let Ok(mut system) = System::new() else {
            return Vec::new();
        };
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
        );
        processes
            .iter()
            .filter_map(|&(id, pid)| {
                let cwd = system.process(Pid::from_u32(pid))?.cwd()?;
                cwd.is_dir().then(|| (id, cwd.to_path_buf()))
            })
            .collect()
    }

    /// Port detection is only implemented for Linux.
    pub fn listening_ports(_shells: &[(Id, u32)]) -> HashMap<Id, Vec<u16>> {
        HashMap::new()
    }
}

pub use process::{listening_ports, working_directories};
