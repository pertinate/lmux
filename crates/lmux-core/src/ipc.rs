//! The local socket type. Windows has Unix domain sockets too, but not yet in
//! the standard library.

#[cfg(unix)]
pub use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
pub use uds_windows::{UnixListener, UnixStream};
