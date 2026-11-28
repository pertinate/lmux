//! Background upkeep: broadcasting state, saving, and watching processes for
//! their working directory, git branch and listening ports.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lmux_core::model::Id;
use lmux_core::protocol::{Message, line};

use crate::daemon::Daemon;
use crate::platform;

/// Minimum spacing of state broadcasts.
const BROADCAST_INTERVAL: Duration = Duration::from_millis(30);
const TICK: Duration = Duration::from_millis(500);

/// Sends the state to subscribers whenever it changes.
pub fn broadcast(daemon: Arc<Daemon>) {
    loop {
        let mut inner = daemon.lock();
        while !inner.state_changed {
            inner = daemon
                .changed
                .wait(inner)
                .unwrap_or_else(|e| e.into_inner());
        }
        inner.state_changed = false;
        let subscribers: Vec<_> = inner.clients.values().filter(|c| c.subscribed).collect();
        if !subscribers.is_empty() {
            let message = Arc::new(line(&Message::State {
                state: Box::new(inner.state.clone()),
            }));
            for client in subscribers {
                // A client this far behind is not reading at all.
                if client.backlog() > 64 << 20 {
                    client.close();
                } else {
                    client.send(message.clone());
                }
            }
        }
        drop(inner);
        std::thread::sleep(BROADCAST_INTERVAL);
    }
}

pub fn upkeep(daemon: Arc<Daemon>) {
    let mut last_slow = Instant::now() - Duration::from_secs(60);
    let mut tick = 0u64;
    loop {
        std::thread::sleep(TICK);
        tick += 1;

        let (foreground, shells) = {
            let mut inner = daemon.lock();
            let ids: Vec<Id> = inner.terminals.keys().copied().collect();
            for id in ids {
                let Some(t) = inner.terminals.get_mut(&id) else {
                    continue;
                };
                let effects = t.expire_sync();
                daemon.apply(&mut inner, id, effects);
            }
            if tick.is_multiple_of(2) {
                daemon.save(&mut inner);
            }
            let foreground: Vec<(Id, u32)> = inner
                .terminals
                .iter()
                .filter_map(|(id, t)| Some((*id, t.foreground_pid()?)))
                .collect();
            let shells: Vec<(Id, u32)> = inner
                .terminals
                .iter()
                .filter_map(|(id, t)| Some((*id, t.pid?)))
                .collect();
            (foreground, shells)
        };

        // Filesystem inspection happens without the lock.
        let cwds = platform::working_directories(&foreground);

        let slow = last_slow.elapsed() >= Duration::from_secs(3);
        let ports = slow.then(|| platform::listening_ports(&shells));

        let mut inner = daemon.lock();
        let mut changed = false;
        for (id, cwd) in cwds {
            if let Some(s) = inner.state.surface_mut(id)
                && s.cwd != cwd
            {
                s.cwd = cwd;
                changed = true;
            }
        }
        if slow {
            last_slow = Instant::now();
        }
        let dirs: Vec<(Id, PathBuf, Vec<Id>)> = inner
            .state
            .workspaces
            .iter()
            .filter_map(|w| {
                let cwd = w.root.pane(w.focused_pane)?.active_surface()?.cwd.clone();
                let surfaces = w
                    .root
                    .panes()
                    .iter()
                    .flat_map(|p| p.surfaces.iter().map(|s| s.id))
                    .collect();
                Some((w.id, cwd, surfaces))
            })
            .collect();
        drop(inner);

        let branches: Vec<(Id, Option<String>)> = dirs
            .iter()
            .map(|(id, cwd, _)| (*id, git_branch(cwd)))
            .collect();

        let mut inner = daemon.lock();
        for (id, branch) in branches {
            if let Some(w) = inner.state.workspace_mut(id)
                && w.branch != branch
            {
                w.branch = branch;
                changed = true;
            }
        }
        if let Some(ports) = ports {
            for (id, _, surfaces) in &dirs {
                let found: BTreeSet<u16> = surfaces
                    .iter()
                    .filter_map(|s| ports.get(s))
                    .flatten()
                    .copied()
                    .collect();
                let found: Vec<u16> = found.into_iter().collect();
                if let Some(w) = inner.state.workspace_mut(*id)
                    && w.ports != found
                {
                    w.ports = found;
                    changed = true;
                }
            }
        }
        if changed {
            inner.touch();
            drop(inner);
            daemon.changed.notify_all();
        }
    }
}

/// The checked-out branch (or short commit) of the repository containing `dir`.
fn git_branch(dir: &Path) -> Option<String> {
    for ancestor in dir.ancestors() {
        let dot_git = ancestor.join(".git");
        let git_dir = if dot_git.is_dir() {
            dot_git
        } else if let Ok(link) = std::fs::read_to_string(&dot_git) {
            // Worktrees and submodules point elsewhere.
            ancestor.join(link.strip_prefix("gitdir:")?.trim())
        } else {
            continue;
        };
        let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
        return parse_head(head.trim());
    }
    None
}

fn parse_head(head: &str) -> Option<String> {
    match head.strip_prefix("ref: ") {
        Some(reference) => Some(
            reference
                .strip_prefix("refs/heads/")
                .unwrap_or(reference)
                .to_string(),
        ),
        None => head.get(..8).map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_heads() {
        assert_eq!(
            parse_head("ref: refs/heads/feature/x").unwrap(),
            "feature/x"
        );
        assert_eq!(parse_head("0123456789abcdef").unwrap(), "01234567");
    }
}
