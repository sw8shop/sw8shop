//! The daemon's terminals, and the attach client.

mod attach;
mod filter;
#[cfg_attr(windows, path = "conpty.rs")]
mod pty;
mod screen;
mod terminal;
#[cfg_attr(windows, path = "console.rs")]
mod tty;

pub use attach::attach;
pub use terminal::{Order, Output, Spawn, Terminal, spawn};

use sw8_protocol::Exit;

#[derive(Debug, PartialEq, Eq)]
pub enum AttachEnd {
    Detached,
    Exited(Exit),
    /// The daemon went away. The terminal itself can still be alive.
    Disconnected,
}
