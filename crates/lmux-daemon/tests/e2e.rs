//! Drives a real daemon, with real shells, over its socket.
//!
//! The scripts typed into the shells are POSIX, so Windows is not covered.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, Instant};

use lmux_core::client::Client;
use lmux_core::model::{Direction, GroupSettings, Id, State};
use lmux_core::protocol::{Command, Message, Spawn, decode_bytes};

struct Daemon {
    root: PathBuf,
    child: Option<Child>,
}

impl Daemon {
    fn new(name: &str) -> Self {
        Self::with_config(name, "", &[])
    }

    /// A daemon with `extra` appended to its config file and `themes` written
    /// into its themes directory.
    fn with_config(name: &str, extra: &str, themes: &[(&str, &str)]) -> Self {
        // Short, as socket paths must be, and free of symlinks (macOS links
        // /tmp), so that directories compare equal to the ones reported back.
        let root = PathBuf::from(format!("/tmp/lmux-e2e-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("work")).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(
            root.join("config.toml"),
            format!("shell = \"/bin/sh\"\ndesktop_notifications = false\n{extra}"),
        )
        .unwrap();
        for (name, contents) in themes {
            std::fs::create_dir_all(root.join("themes")).unwrap();
            std::fs::write(root.join("themes").join(format!("{name}.toml")), contents).unwrap();
        }
        let mut daemon = Self { root, child: None };
        daemon.start();
        daemon
    }

    fn start(&mut self) {
        let child = Process::new(env!("CARGO_BIN_EXE_lmuxd"))
            .env("LMUX_SOCKET_PATH", self.root.join("s.sock"))
            .env("LMUX_DATA_DIR", self.root.join("data"))
            .env("LMUX_CONFIG", self.root.join("config.toml"))
            .env("PS1", "$ ")
            .env_remove("ENV")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        self.child = Some(child);
        wait("the socket", || self.try_client());
    }

    fn try_client(&self) -> Option<Client> {
        Client::connect_to(&self.root.join("s.sock")).ok()
    }

    fn client(&self) -> Client {
        self.try_client().expect("daemon is running")
    }

    /// Stops it the way a logout would.
    fn terminate(&mut self) {
        let mut child = self.child.take().unwrap();
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        assert!(child.wait().unwrap().success());
    }

    fn workspace(&self, command: Option<&str>) -> (Id, Id) {
        let result = self
            .client()
            .call(Command::NewWorkspace {
                group: None,
                name: None,
                spawn: Spawn {
                    cwd: Some(self.root.join("work")),
                    command: command.map(Into::into),
                    ..Default::default()
                },
            })
            .unwrap();
        (
            result["workspace"].as_u64().unwrap(),
            result["surface"].as_u64().unwrap(),
        )
    }

    fn state(&self) -> State {
        self.client().state().unwrap()
    }

    fn screen(&self, surface: Id) -> String {
        let result = self
            .client()
            .call(Command::ReadScreen {
                surface: Some(surface),
                scrollback: true,
                lines: None,
            })
            .unwrap();
        result["text"].as_str().unwrap().to_string()
    }

    /// Waits for a whole output line, which an echoed command is not.
    fn wait_line(&self, surface: Id, line: &str) {
        wait(line, || {
            self.screen(surface)
                .lines()
                // Shells without line editing (dash) print the prompt for
                // typed-ahead input on the same line as its output.
                .any(|l| l.trim_start_matches("$ ") == line)
                .then_some(())
        });
    }

    fn send(&self, surface: Id, text: &str) {
        self.client()
            .call(Command::SendText {
                surface: Some(surface),
                text: text.into(),
            })
            .unwrap();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn wait<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn runs_commands_and_sets_the_environment() {
    let daemon = Daemon::new("env");
    let (workspace, surface) = daemon.workspace(Some("echo $LMUX_SURFACE_ID:$LMUX_WORKSPACE_ID"));
    daemon.wait_line(surface, &format!("{surface}:{workspace}"));
    daemon.send(surface, "sleep 30\n");
    std::thread::sleep(Duration::from_millis(300));
    daemon
        .client()
        .call(Command::SendKey {
            surface: Some(surface),
            key: "ctrl+c".into(),
        })
        .unwrap();
    daemon.send(surface, "echo interrupted\n");
    daemon.wait_line(surface, "interrupted");
}

#[test]
fn history_and_layout_survive_a_restart() {
    let mut daemon = Daemon::new("restore");
    let (workspace, first) = daemon.workspace(Some("echo marker-$((40+2))"));
    daemon.wait_line(first, "marker-42");
    let mut client = daemon.client();
    let group = client
        .call(Command::NewGroup {
            name: "api".into(),
            settings: Default::default(),
        })
        .unwrap()["group"]
        .as_u64()
        .unwrap();
    client
        .call(Command::MoveWorkspace {
            workspace,
            group: Some(group),
            before: None,
        })
        .unwrap();
    let second = client
        .call(Command::Split {
            surface: Some(first),
            direction: Direction::Right,
            spawn: Spawn::default(),
        })
        .unwrap()["surface"]
        .as_u64()
        .unwrap();
    client
        .call(Command::SetResume {
            surface: Some(second),
            command: Some("echo resumed-$((1+1))".into()),
        })
        .unwrap();
    // Leave a full-screen program's modes on.
    daemon.send(
        first,
        "printf '\\033[?1049h\\033[?1000hFULLSCREEN'; sleep 30\n",
    );
    wait("the alternate screen", || {
        daemon.screen(first).contains("FULLSCREEN").then_some(())
    });

    daemon.terminate();
    daemon.start();

    let state = daemon.state();
    assert_eq!(state.groups[0].name, "api");
    let ws = state.workspace(workspace).unwrap();
    assert_eq!(ws.group, Some(group));
    assert_eq!(ws.root.panes().len(), 2);
    assert_eq!(state.surface(first).unwrap().cwd, daemon.root.join("work"));
    let screen = daemon.screen(first);
    assert!(screen.contains("marker-42"), "{screen}");
    assert!(screen.contains("session restored"), "{screen}");
    assert!(!screen.contains("FULLSCREEN\n──"), "{screen}");
    daemon.wait_line(second, "resumed-2");
    daemon.send(first, "echo alive\n");
    daemon.wait_line(first, "alive");
}

#[test]
fn stopping_lets_programs_say_goodbye() {
    let mut daemon = Daemon::new("goodbye");
    let (_, surface) = daemon.workspace(None);
    // Like Claude Code, it prints how to resume as it quits.
    daemon.send(
        surface,
        "sh -c 'trap \"echo goodbye-$((6*7)); exit\" INT; echo ready; while :; do sleep 1; done'\n",
    );
    daemon.wait_line(surface, "ready");
    daemon.terminate();
    daemon.start();
    let screen = daemon.screen(surface);
    assert!(screen.contains("goodbye-42"), "{screen}");
}

#[test]
fn survives_being_killed_outright() {
    let mut daemon = Daemon::new("kill");
    let (_, surface) = daemon.workspace(Some("echo durable-$((3*3))"));
    daemon.wait_line(surface, "durable-9");
    // Longer than the save interval.
    std::thread::sleep(Duration::from_millis(1600));
    let mut child = daemon.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    daemon.start();
    assert!(daemon.screen(surface).contains("durable-9"));
}

#[test]
fn attaching_replays_history_then_streams() {
    let daemon = Daemon::new("attach");
    let (_, surface) = daemon.workspace(Some("echo before-$((1+0))"));
    daemon.wait_line(surface, "before-1");
    let mut client = daemon.client();
    client.send(Command::Attach { surface }).unwrap();
    client
        .send(Command::Resize {
            surface,
            cols: 100,
            rows: 30,
        })
        .unwrap();
    client
        .send(Command::SendText {
            surface: Some(surface),
            text: "echo after-$((1+1))\n".into(),
        })
        .unwrap();
    let mut seen = Vec::new();
    let (mut reset, mut resized) = (false, false);
    wait("live output", || {
        match client.recv().unwrap().unwrap() {
            Message::Reset { .. } => reset = true,
            Message::Output { data, .. } => seen.extend(decode_bytes(&data).unwrap()),
            Message::Resized { cols: 100, .. } => resized = true,
            _ => {}
        }
        let text = String::from_utf8_lossy(&seen);
        (text.contains("before-1") && text.contains("after-2")).then_some(())
    });
    assert!(reset && resized);
}

#[test]
fn exiting_the_shell_closes_the_terminal() {
    let daemon = Daemon::new("exit");
    let (_, surface) = daemon.workspace(None);
    daemon.send(surface, "exit\n");
    wait("the workspace to close", || {
        daemon.state().workspaces.is_empty().then_some(())
    });
}

#[test]
fn terminals_inherit_group_settings() {
    let daemon = Daemon::new("group");
    let home = daemon.root.join("project");
    let other = daemon.root.join("other");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let mut client = daemon.client();
    let settings = GroupSettings {
        cwd: Some(home.clone()),
        command: Some("echo from-$((2+3))".into()),
        color: None,
    };
    let group = client
        .call(Command::NewGroup {
            name: "g".into(),
            settings: settings.clone(),
        })
        .unwrap()["group"]
        .as_u64()
        .unwrap();
    // As the CLI sends it: its own directory is only a fallback.
    let spawn = Spawn {
        fallback_cwd: Some(other.clone()),
        ..Default::default()
    };
    let created = client
        .call(Command::NewWorkspace {
            group: Some(group),
            name: None,
            spawn: spawn.clone(),
        })
        .unwrap();
    let first = created["surface"].as_u64().unwrap();
    let id = |value: serde_json::Value| value["surface"].as_u64().unwrap();
    let tab = id(client
        .call(Command::NewSurface {
            workspace: created["workspace"].as_u64(),
            pane: None,
            spawn: spawn.clone(),
        })
        .unwrap());
    let split = id(client
        .call(Command::Split {
            surface: Some(first),
            direction: Direction::Down,
            spawn: Spawn::default(),
        })
        .unwrap());
    for surface in [first, tab, split] {
        assert_eq!(daemon.state().surface(surface).unwrap().cwd, home);
        daemon.wait_line(surface, "from-5");
    }

    // Explicit choices win.
    let explicit = id(client
        .call(Command::NewWorkspace {
            group: Some(group),
            name: None,
            spawn: Spawn {
                cwd: Some(other.clone()),
                command: Some("echo own-$((1+1))".into()),
                ..Default::default()
            },
        })
        .unwrap());
    daemon.wait_line(explicit, "own-2");
    assert_eq!(daemon.state().surface(explicit).unwrap().cwd, other);
    assert!(!daemon.screen(explicit).contains("from-5"));

    // Outside the group the fallback applies.
    let loose = id(client
        .call(Command::NewWorkspace {
            group: None,
            name: None,
            spawn,
        })
        .unwrap());
    assert_eq!(daemon.state().surface(loose).unwrap().cwd, other);

    let error = client
        .call(Command::SetGroupSettings {
            group,
            settings: GroupSettings {
                cwd: Some(daemon.root.join("missing")),
                ..settings
            },
        })
        .unwrap_err();
    assert!(error.to_string().contains("no such directory"));
}

#[test]
fn notifications_status_and_errors() {
    let daemon = Daemon::new("notify");
    let (workspace, surface) = daemon.workspace(Some("printf '\\033]777;notify;Build;ok\\007'"));
    wait("the notification", || {
        daemon
            .state()
            .notifications
            .iter()
            .any(|n| n.title == "Build" && n.body == "ok" && n.unread)
            .then_some(())
    });
    let mut client = daemon.client();
    client
        .call(Command::SetStatus {
            workspace: None,
            key: "tests".into(),
            value: Some("passing".into()),
            color: None,
        })
        .unwrap();
    client.call(Command::MarkRead { surface }).unwrap();
    let state = client.state().unwrap();
    assert_eq!(
        state.workspace(workspace).unwrap().status["tests"].value,
        "passing"
    );
    assert!(state.notifications.iter().all(|n| !n.unread));
    let error = client
        .call(Command::CloseSurface { surface: 999 })
        .unwrap_err();
    assert!(error.to_string().contains("999"));
}

#[test]
fn terminals_answer_colour_queries_with_their_theme() {
    let daemon = Daemon::with_config(
        "theme",
        "theme = \"night\"\n",
        &[("night", "background = \"#101010\"\n")],
    );
    let (workspace, surface) = daemon.workspace(None);
    // Asks the daemon what the background colour is, then prints the reply
    // with everything but its text stripped away.
    daemon.send(
        surface,
        "stty -icanon min 0 time 2 -echo; printf '\\033]11;?\\033\\\\'; \
         dd bs=64 count=1 2>/dev/null | tr -cd '0-9a-z/:'; echo; \
         stty echo icanon\n",
    );
    wait("the answer to the query", || {
        daemon
            .screen(surface)
            .contains("rgb:1010/1010/1010")
            .then_some(())
    });
    daemon
        .client()
        .call(Command::CloseWorkspace { workspace })
        .unwrap();
}
