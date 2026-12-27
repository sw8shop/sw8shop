//! Lets a client use the sw8shop of another computer over SSH, as if it were on this one.
//!
//! SSH proves the computer and the account and encrypts everything. `Link` keeps one SSH connection
//! for each saved computer. `Connector::connect` opens a channel in it without another login. At its other
//! end `serve` passes the client protocol of `sw8_protocol` on to the daemon there, except for the
//! requests that `passes` refuses.
//!
//! Each channel starts as `sw8_protocol::peer` says. The daemon of the owner does all the work and keeps all the data.
//! Nobody here sends anything twice.

mod link;
mod missing;
mod serve;
mod ssh;

pub use link::{Connector, Link, LinkState, meet};
pub use missing::public_key;
pub use serve::serve;
pub use ssh::SshTarget;

use std::io::{self, Write};
use sw8_protocol::frame::{self, Frame, Kind};

fn heartbeat(to: &mut impl Write) -> io::Result<()> {
    frame::write(to, &Frame { kind: Kind::Bytes, payload: vec![] })
}
