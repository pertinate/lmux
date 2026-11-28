//! Blocking client for the daemon socket.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::ipc::UnixStream;
use crate::model::State;
use crate::protocol::{Command, Message, Request, line};

pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
}

impl Client {
    /// Connects to a running daemon.
    pub fn connect() -> Result<Self> {
        Self::connect_to(&crate::paths::socket_path())
    }

    pub fn connect_to(path: &std::path::Path) -> Result<Self> {
        let stream = UnixStream::connect(path)
            .with_context(|| format!("no lmux daemon at {}", path.display()))?;
        // Never type into a daemon somebody else put there. On Windows the
        // socket is out of other users' reach, in the profile directory.
        #[cfg(unix)]
        {
            let owner = peer_uid(&stream).context("identifying the daemon")?;
            // SAFETY: getuid has no preconditions.
            if owner != unsafe { libc::getuid() } {
                bail!("{} belongs to another user", path.display());
            }
        }
        Self::new(stream)
    }

    /// Connects to the daemon, starting it first if necessary.
    pub fn connect_or_start() -> Result<Self> {
        if let Ok(client) = Self::connect() {
            return Ok(client);
        }
        start_daemon()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match Self::connect() {
                Ok(client) => return Ok(client),
                Err(err) if Instant::now() > deadline => {
                    return Err(err.context(format!(
                        "daemon did not start; see {}",
                        crate::paths::data_dir().join("lmuxd.log").display()
                    )));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    }

    fn new(stream: UnixStream) -> Result<Self> {
        Ok(Self {
            writer: stream.try_clone()?,
            reader: BufReader::new(stream),
            next_id: 0,
        })
    }

    /// Sends a command without waiting; returns its request id.
    pub fn send(&mut self, command: Command) -> Result<u64> {
        self.next_id += 1;
        let request = Request {
            id: self.next_id,
            command,
        };
        self.writer.write_all(&line(&request))?;
        Ok(self.next_id)
    }

    /// Reads the next message, or `None` once the daemon has gone away.
    pub fn recv(&mut self) -> Result<Option<Message>> {
        let mut text = String::new();
        if self.reader.read_line(&mut text)? == 0 {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(&text)?))
    }

    /// Sends a command and waits for its result, discarding events.
    pub fn call(&mut self, command: Command) -> Result<Value> {
        let want = self.send(command)?;
        loop {
            match self.recv()?.ok_or_else(|| anyhow!("daemon disconnected"))? {
                Message::Response { id, result, error } if id == want => match error {
                    Some(error) => bail!(error),
                    None => return Ok(result),
                },
                _ => {}
            }
        }
    }

    pub fn state(&mut self) -> Result<State> {
        Ok(serde_json::from_value(self.call(Command::GetState)?)?)
    }

    /// Whether the daemon is from a different build of the protocol.
    pub fn mismatched(&mut self) -> Result<bool> {
        let pong = self.call(Command::Ping)?;
        Ok(pong["protocol"].as_u64() != Some(crate::protocol::VERSION))
    }

    /// Separate handles for a reading thread and a writing thread.
    pub fn split(self) -> (BufReader<UnixStream>, UnixStream) {
        (self.reader, self.writer)
    }
}

/// The user running the process at the other end.
#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> std::io::Result<u32> {
    use std::os::fd::AsRawFd;

    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for writes of the sizes given.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(cred.uid)
}

/// The user running the process at the other end.
#[cfg(all(unix, not(target_os = "linux")))]
fn peer_uid(stream: &UnixStream) -> std::io::Result<u32> {
    use std::os::fd::AsRawFd;

    let (mut uid, mut gid) = (0, 0);
    // SAFETY: both pointers are valid for writes.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(uid)
}

/// The file name of one of lmux's programs.
pub fn program_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// `lmuxd` next to the running executable, else whatever is on `PATH`.
fn daemon_program() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(program_name("lmuxd"))))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("lmuxd"))
}

fn inside_appimage(program: &Path) -> bool {
    std::env::var_os("APPDIR")
        .is_some_and(|dir| !dir.is_empty() && program.starts_with(PathBuf::from(dir)))
}

/// Copies the daemon, and the CLI for use in its terminals, out of an AppImage.
/// The image is unmounted when the app exits, but the daemon carries on.
fn stage(daemon: &Path, into: &Path) -> Result<PathBuf> {
    crate::paths::ensure_private_dir(into)?;
    for name in ["lmux", "lmuxd"] {
        let source = daemon.with_file_name(name);
        let target = into.join(name);
        // Renaming over the old copy leaves a daemon still running it unharmed.
        let temporary = into.join(format!(".{name}.{}", std::process::id()));
        std::fs::copy(&source, &temporary)
            .and_then(|_| std::fs::rename(&temporary, &target))
            .with_context(|| format!("copying {} to {}", source.display(), target.display()))?;
    }
    Ok(into.join("lmuxd"))
}

/// Keeps the daemon alive when the launching terminal closes.
#[cfg(unix)]
fn detach(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;

    // SAFETY: setsid is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
}

/// Keeps the daemon alive when the launching console closes.
#[cfg(windows)]
fn detach(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;

    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    // A hidden console rather than none, which the pseudoconsoles rely on.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

fn start_daemon() -> Result<()> {
    let data = crate::paths::data_dir();
    crate::paths::ensure_private_dir(&data)?;
    let log = std::fs::File::options()
        .create(true)
        .append(true)
        .open(data.join("lmuxd.log"))?;
    let mut program = daemon_program();
    if inside_appimage(&program) {
        program = stage(&program, &data.join("bin"))?;
    }
    let mut command = std::process::Command::new(&program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .current_dir(crate::paths::home());
    // These describe an AppImage run, and must not reach the user's terminals.
    for name in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
        command.env_remove(name);
    }
    detach(&mut command);
    let mut child = command
        .spawn()
        .with_context(|| format!("starting {}", program.display()))?;
    // Reap it if it exits early (e.g. another daemon won the race).
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_copies_the_binaries_and_can_repeat() {
        let root = std::env::temp_dir().join(format!("lmux-stage-{}", std::process::id()));
        let (from, into) = (root.join("image"), root.join("bin"));
        std::fs::create_dir_all(&from).unwrap();
        for name in ["lmux", "lmuxd"] {
            std::fs::write(from.join(name), name).unwrap();
        }
        stage(&from.join("lmuxd"), &into).unwrap();
        std::fs::write(from.join("lmuxd"), "newer").unwrap();
        let daemon = stage(&from.join("lmuxd"), &into).unwrap();
        assert_eq!(std::fs::read(daemon).unwrap(), b"newer");
        assert_eq!(std::fs::read_dir(&into).unwrap().count(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }
}
