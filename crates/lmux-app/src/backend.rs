//! The connection to the daemon, with its blocking socket on two threads.

use std::io::{BufRead, Write};
use std::sync::mpsc::{Sender, channel};

use anyhow::Result;
use lmux_core::client::Client;
use lmux_core::protocol::{Command, Message, Request, line};

/// Messages buffered for the UI. When full the socket stops being read, which
/// in turn slows the terminals producing output.
const QUEUE: usize = 256;

#[derive(Clone)]
pub struct Backend {
    commands: Sender<Command>,
}

impl Backend {
    pub fn send(&self, command: Command) {
        // Fails only after disconnection, which the receiver reports.
        let _ = self.commands.send(command);
    }
}

pub struct Connection {
    pub backend: Backend,
    /// The daemon is from a different build.
    pub outdated: bool,
    /// Closes when the daemon goes away.
    pub messages: async_channel::Receiver<Message>,
}

/// Connects (starting the daemon if needed) and subscribes to state changes.
pub fn connect() -> Result<Connection> {
    let mut client = Client::connect_or_start()?;
    let outdated = client.mismatched()?;
    let subscribed = client.send(Command::Subscribe)?;
    let (mut reader, mut writer) = client.split();
    let (commands, pending) = channel::<Command>();
    std::thread::spawn(move || {
        for (id, command) in (subscribed + 1..).zip(pending) {
            if writer.write_all(&line(&Request { id, command })).is_err() {
                break;
            }
        }
        let _ = writer.shutdown(std::net::Shutdown::Both);
    });
    let (sender, messages) = async_channel::bounded(QUEUE);
    std::thread::spawn(move || {
        let mut text = String::new();
        loop {
            text.clear();
            match reader.read_line(&mut text) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            match serde_json::from_str::<Message>(&text) {
                Ok(message) => {
                    if sender.send_blocking(message).is_err() {
                        break;
                    }
                }
                // Most likely a daemon from a different version.
                Err(err) => eprintln!("lmux-app: unreadable message: {err}"),
            }
        }
    });
    Ok(Connection {
        backend: Backend { commands },
        outdated,
        messages,
    })
}
