//! The contract between sw8shop processes.
//!
//! Clients and the daemon exchange frames. This crate does no IO of its own beyond `Read`/`Write` helpers
//! and the file of `local_id`.

pub mod client;
pub mod frame;
mod id;
pub mod peer;
pub mod sound;

pub use id::local_id;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
pub use sw8_contract::{AgentId, ProjectId, TerminalId};
use uuid::Uuid;

/// The newest version of the messages between a client and a daemon that this build speaks. Both use the newest
/// that they have in common, and computers and phones are updated one by one, so a change is an addition:
/// - A new field has a default. An older side does not see it, so what must not get lost is a new request.
/// - A new request is refused alone by an older daemon, see `client::not_understood`.
/// - A new value of an enum is `Unknown` to a client since 16. Send none to a client with 15: it loses the
///   whole reply.
///
/// Raise it when a side must know if the other one is older. Only a change that is no addition raises
/// `OLDEST_PROTOCOL`, some releases later.
pub const CLIENT_PROTOCOL: u32 = 16;
/// The oldest version that this build still speaks.
///
/// To help an old computer always works: a `Hello` with 15 gets the `Daemon` with its `version`, and
/// `UpdateStatus`, `UpdateCheck`, `UpdateInstall` and `UpdateCancel` keep their form, also when this is raised.
pub const OLDEST_PROTOCOL: u32 = 15;

/// Why a `Hello` without a common version is refused. The user reads it on the device that called, also in
/// an app of an older version. `caller` and `own`: the versions of the two sides.
pub fn other_version(caller: u32, own: u32) -> &'static str {
    match caller < own {
        true => "sw8shop on this device is older than on the computer. Update it here.",
        false => "sw8shop on the computer is older than on this device. Update it there.",
    }
}

/// Only scripts/release.sh and release.ps1 set `SW8SHOP_OFFICIAL_BUILD`. Every other build is somebody's own:
/// it says so and does not update itself. A debug build can count as official, for the tests of updates.
pub fn own_build() -> bool {
    option_env!("SW8SHOP_OFFICIAL_BUILD").is_none()
        && !(cfg!(debug_assertions) && std::env::var_os("SW8SHOP_TEST_OFFICIAL").is_some())
}

/// Of a draft for a new project. The client makes it.
pub type DraftId = Uuid;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

/// The latest OSC 7501 root record, in the program's own words.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ProgramStatus {
    /// `idle`, `working`, `done`, `blocked` or `error`.
    pub state: String,
    /// `permission`, `question` or `auth`, when the program said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// Where one sw8shop instance keeps its state: `$SW8SHOP_HOME`, else `~/.sw8shop`.
#[derive(Clone, Debug)]
pub struct Home(pub PathBuf);

impl Home {
    pub fn from_env() -> Option<Home> {
        std::env::var_os("SW8SHOP_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|h| h.join(".sw8shop")))
            .map(Home)
    }
    /// `~/.sw8shop`, the user's own sw8shop, and not a test or a second instance.
    pub fn is_usual(&self) -> bool {
        std::env::home_dir().is_some_and(|user| self.0 == user.join(".sw8shop"))
    }
    /// Where new projects go while the user chose no other folder on this computer: `~/sw8shop`.
    /// Another instance than the usual one has its own.
    pub fn projects(&self) -> PathBuf {
        match std::env::home_dir() {
            Some(user) if self.is_usual() => user.join("sw8shop"),
            _ => self.0.join("projects"),
        }
    }
    /// Empty folders for the pages that addons have for this computer, while they are open.
    pub fn setups(&self) -> PathBuf {
        self.0.join("run/setup")
    }
    pub fn database(&self) -> PathBuf {
        self.0.join("state.db")
    }
    /// For `local_id`.
    pub fn instance_id(&self) -> PathBuf {
        self.0.join("instance-id")
    }
    /// The index of machines.
    pub fn machines(&self) -> PathBuf {
        self.0.join("machines.json")
    }
    pub fn daemon_lock(&self) -> PathBuf {
        self.0.join("run/daemon.lock")
    }
    pub fn daemon_socket(&self) -> PathBuf {
        self.0.join("run/daemon.sock")
    }
    pub fn launches(&self) -> PathBuf {
        self.0.join("run/launch")
    }
    /// Changes when a login over SSH was taken away, so that each `peer serve` ends.
    pub fn login_removed(&self) -> PathBuf {
        self.0.join("run/login-removed")
    }
    /// Empty folders for planners while they work.
    pub fn plans(&self) -> PathBuf {
        self.0.join("run/plan")
    }
    /// The drafts of new projects, one file each. Only on this computer.
    pub fn drafts(&self) -> PathBuf {
        self.0.join("drafts")
    }
    /// The private folder of one start of an agent. A late hook of an earlier start must not speak
    /// for this one.
    pub fn launch(&self, id: TerminalId) -> PathBuf {
        self.launches().join(id.to_string())
    }
    /// The provider appends here what happens. It does not need a daemon.
    pub fn agent_events(&self, id: TerminalId) -> PathBuf {
        self.launch(id).join("events")
    }
    /// One folder for each installed release of an addon, named by its content. It never changes.
    pub fn packages(&self) -> PathBuf {
        self.0.join("packages")
    }
    /// The signed lists of official addons that this computer has seen, in a folder for each.
    pub fn official(&self) -> PathBuf {
        self.0.join("official")
    }
    /// The message box of each agent, with its recordings.
    pub fn messages(&self) -> PathBuf {
        self.0.join("messages")
    }
    /// What an addon keeps on this computer for all projects.
    pub fn addon_data(&self, addon: &str) -> PathBuf {
        self.0.join("addon-data").join(addon)
    }
    /// The notices that no client has yet, and their pictures.
    pub fn notices(&self) -> PathBuf {
        self.0.join("notices")
    }
    pub fn logs(&self) -> PathBuf {
        self.0.join("logs")
    }
}
