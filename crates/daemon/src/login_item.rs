//! The start of the daemon when the user logs in to this computer.

use crate::{Caller, Daemon, Result, internal};
use std::path::PathBuf;
use sw8_protocol::client::{Error, ErrorCode};

impl Daemon {
    /// The program that the system starts: the installed one, whose place stays over updates. `None` for
    /// every other home, so that a test or a second instance never registers itself.
    fn login_program(&self) -> Option<PathBuf> {
        let user = std::env::home_dir().filter(|_| self.home.is_usual())?;
        ["sw8shop", "sw8shop.exe"]
            .iter()
            .find_map(|name| sw8_platform::program(&user.join(".local").join("bin").join(name)))
    }

    /// See `client::Daemon`.
    pub fn start_at_login(&self) -> Option<bool> {
        self.login_program().and_then(|_| sw8_platform::at_login())
    }

    /// See `Request::StartAtLogin`.
    pub fn set_start_at_login(&self, on: bool, caller: &Caller) -> Result<()> {
        if let (true, Caller::Agent { .. }) = (on, caller) {
            let message = "Only the user can turn this on. Ask the user to run this in a terminal of their own: \
                           sw8shop settings start-at-login on";
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        let program = self.login_program().filter(|_| sw8_platform::at_login().is_some());
        let Some(program) = program else {
            let message = "only the installed sw8shop of the user can start at login, on macOS and Windows";
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        };
        if sw8_platform::set_at_login(on.then_some(&*program)).map_err(internal)? == on {
            return Ok(());
        }
        let message = match cfg!(windows) {
            true => "Windows does not allow it. Turn sw8shop on in Settings > Apps > Startup.",
            false => "macOS does not allow it. Turn sw8shop on in System Settings > General > Login Items.",
        };
        Err(Error::new(ErrorCode::Blocked, message))
    }

    /// An entry of an earlier version, or of a home folder that moved, starts this program from now on.
    pub fn renew_start_at_login(&self) {
        if let (Some(true), Some(program)) = (self.start_at_login(), self.login_program())
            && let Err(e) = sw8_platform::set_at_login(Some(&program))
        {
            eprintln!("start at login: {e}");
        }
    }
}
