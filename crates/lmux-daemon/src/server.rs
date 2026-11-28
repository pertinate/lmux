//! The Unix socket server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use lmux_core::ipc::{UnixListener, UnixStream};
use lmux_core::protocol::{Message, Request, line};
use serde_json::Value;

use crate::daemon::Daemon;

pub type ClientId = u64;

/// Longest accepted request line.
const MAX_REQUEST: u64 = 16 << 20;

/// The daemon's end of a connection. Messages are queued so that nothing
/// holding the state lock ever blocks on a socket.
#[derive(Clone)]
pub struct ClientHandle {
    queue: Sender<Arc<Vec<u8>>>,
    backlog: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
    stream: Arc<UnixStream>,
    pub subscribed: bool,
    pub focused: bool,
}

impl ClientHandle {
    pub fn send(&self, message: Arc<Vec<u8>>) {
        self.backlog.fetch_add(message.len(), Ordering::Relaxed);
        // Fails only once the writer has stopped, when nothing matters.
        let _ = self.queue.send(message);
    }

    /// Bytes queued but not yet written.
    pub fn backlog(&self) -> usize {
        self.backlog.load(Ordering::Relaxed)
    }

    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

fn write_loop(mut stream: UnixStream, queue: Receiver<Arc<Vec<u8>>>, handle: ClientHandle) {
    for message in queue.iter() {
        // An empty message marks the end of the connection.
        if message.is_empty() || stream.write_all(&message).is_err() {
            break;
        }
        handle.backlog.fetch_sub(message.len(), Ordering::Relaxed);
    }
    handle.close();
}

fn serve(daemon: Arc<Daemon>, id: ClientId, stream: UnixStream) -> std::io::Result<()> {
    let (queue, pending) = channel();
    let handle = ClientHandle {
        queue,
        backlog: Default::default(),
        closed: Default::default(),
        stream: Arc::new(stream.try_clone()?),
        subscribed: false,
        focused: false,
    };
    let writer_handle = handle.clone();
    let writer_stream = stream.try_clone()?;
    std::thread::spawn(move || write_loop(writer_stream, pending, writer_handle));
    daemon.lock().clients.insert(id, handle.clone());

    let mut reader = BufReader::new(stream);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        let n = (&mut reader)
            .take(MAX_REQUEST)
            .read_until(b'\n', &mut buffer)
            .unwrap_or(0);
        if n == 0 || (n as u64 == MAX_REQUEST && buffer.last() != Some(&b'\n')) {
            break;
        }
        if buffer.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let response = match serde_json::from_slice::<Request>(&buffer) {
            Ok(request) => match daemon.handle(id, request.command) {
                Ok(result) => Message::Response {
                    id: request.id,
                    result,
                    error: None,
                },
                Err(err) => Message::Response {
                    id: request.id,
                    result: Value::Null,
                    error: Some(format!("{err:#}")),
                },
            },
            Err(err) => Message::Response {
                // Echo the id if the line was at least JSON.
                id: serde_json::from_slice::<Value>(&buffer)
                    .ok()
                    .and_then(|v| v.get("id")?.as_u64())
                    .unwrap_or(0),
                result: Value::Null,
                error: Some(format!("invalid request: {err}")),
            },
        };
        handle.send(Arc::new(line(&response)));
    }
    daemon.disconnect(id);
    // Queued after any pending responses, so a half-closed client gets them.
    handle.send(Arc::new(Vec::new()));
    Ok(())
}

pub fn run(daemon: Arc<Daemon>, listener: UnixListener) {
    for (id, stream) in (1..).zip(listener.incoming()) {
        match stream {
            Ok(stream) => {
                let daemon = daemon.clone();
                std::thread::spawn(move || {
                    if let Err(err) = serve(daemon, id, stream) {
                        eprintln!("lmuxd: client {id}: {err}");
                    }
                });
            }
            Err(err) => {
                eprintln!("lmuxd: accept: {err}");
                // Typically out of file descriptors; do not spin.
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
}
