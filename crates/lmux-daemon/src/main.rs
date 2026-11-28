//! `lmuxd`: owns every terminal so they outlive the windows showing them.

mod daemon;
mod history;
mod monitor;
mod osc;
mod platform;
mod server;
mod terminal;

use anyhow::{Context, Result, bail};
use lmux_core::ipc::{UnixListener, UnixStream};

/// Held for the daemon's lifetime so only one runs per data directory.
fn lock_data_dir() -> Result<Option<std::fs::File>> {
    let dir = lmux_core::paths::data_dir();
    lmux_core::paths::ensure_private_dir(&dir)?;
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lmuxd.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => Err(err).context("locking the data directory"),
    }
}

fn main() -> Result<()> {
    let Some(_lock) = lock_data_dir()? else {
        eprintln!("lmuxd: already running");
        return Ok(());
    };
    let socket = lmux_core::paths::socket_path();
    let parent = socket.parent().context("socket path has no directory")?;
    if !parent.exists() || std::env::var_os("LMUX_SOCKET_PATH").is_none() {
        lmux_core::paths::ensure_private_dir(parent)?;
    }
    if UnixStream::connect(&socket).is_ok() {
        bail!("another daemon is listening on {}", socket.display());
    }
    if let Err(err) = std::fs::remove_file(&socket)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        return Err(err).context("removing a stale socket");
    }

    // Register before spawning shells so no signal slips through.
    let signals = platform::Termination::register()?;
    let listener = UnixListener::bind(&socket)
        .with_context(|| format!("listening on {}", socket.display()))?;
    platform::restrict_socket(&socket)?;

    let daemon = daemon::Daemon::start(lmux_core::config::Config::load())?;
    {
        let daemon = daemon.clone();
        signals.on_signal(move || daemon.shutdown());
    }
    {
        let daemon = daemon.clone();
        std::thread::spawn(move || monitor::broadcast(daemon));
    }
    {
        let daemon = daemon.clone();
        std::thread::spawn(move || monitor::upkeep(daemon));
    }
    server::run(daemon, listener);
    Ok(())
}
