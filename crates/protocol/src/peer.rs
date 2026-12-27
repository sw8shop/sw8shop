//! The start of each channel to the sw8shop of another computer over SSH. `Hello` and
//! `Answer::Welcome` come first, in frames, then the client protocol follows.

use serde::{Deserialize, Serialize};
use std::time::Duration;
use uuid::Uuid;

/// Both sides must have the same one. It stays: what changes belongs into the client protocol.
pub const PEER_PROTOCOL: u32 = 2;
/// A client that is there says something at least this often: an empty `Bytes` frame.
pub const HEARTBEAT: Duration = Duration::from_secs(4);
/// After this time without a frame the other side is gone. Until then its terminals stay under its
/// control, because SSH alone can need hours to notice that a network is gone.
pub const SILENCE: Duration = Duration::from_secs(12);
/// What ssh runs on the other computer for `sw8shop` with these arguments. The shell of an ssh command often
/// has only the folders of the system in its PATH. The shell of the account can be any, so `sh` reads the
/// second part, and the first one is only a text to every shell but Windows' `cmd`, which runs it and stops at
/// `rem`. Without sw8shop there, both end with 127.
pub fn over_ssh(arguments: &str) -> String {
    const EXE: &str = r#""%USERPROFILE%\.local\bin\sw8shop.exe""#;
    const PATH: &str = r#""$HOME/.local/bin:$PATH:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin""#;
    format!(
        "echo ' >nul & if exist {EXE} ({EXE} {arguments}) else exit 127 & rem '>/dev/null; \
         exec sh -c 'PATH={PATH}; exec sw8shop {arguments}'"
    )
}

#[derive(Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    /// The instance that the caller wants. `None`: whoever answers.
    pub to: Option<Uuid>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Welcome {
        id: Uuid,
    },
    /// `Hello` was for another instance.
    WrongPeer,
    Refused(String),
}
