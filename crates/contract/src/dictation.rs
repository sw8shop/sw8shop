//! An addon with `[dictation]` turns speech into text, on this computer. `command` gets one more argument.
//!
//! `check` has no stdin and prints a `Check` at once: it looks only if the model is there.
//!
//! `run` reads one `Recorded` for each line of its stdin and answers each with one line, a `Done`, before it
//! gets the next one. sw8shop runs one such program for the whole computer. It starts it when a user begins to
//! speak, so the program loads its model at once, and ends it some time after its last use, see
//! `Done::keep`.
//!
//! `$SW8SHOP_ADDON_DATA` names a folder for what the addon keeps on this computer for all projects, such as
//! a model. It stays over an update of the addon and goes with `sw8shop addon uninstall`. Every program of
//! an addon has the variable, and makes the folder itself.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Recorded {
    pub id: Uuid,
    /// A WAV file: 16 kHz, mono, 16 bits.
    pub path: PathBuf,
    /// The last messages of the agent's chat, at most 20, the newest last, so that the model knows the names
    /// and terms of the work. Empty when no chat is open.
    #[serde(default)]
    pub chat: Vec<Said>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Said {
    pub from: Writer,
    /// All of it. An agent's is Markdown.
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Writer {
    /// Also another agent that wrote through sw8shop.
    User,
    Agent,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Done {
    pub id: Uuid,
    /// Empty: nobody spoke.
    pub text: Option<String>,
    /// Why there is no text, for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// From now on the program ends this many seconds after its last use, at least 30, because a client that
    /// records says so only every 20 seconds. Without it, what the last one said stays, at first 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<u64>,
}

/// If the addon can work.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Check {
    /// The id of the addon. The daemon fills it in, not the addon's program.
    #[serde(default)]
    pub addon: String,
    pub state: State,
    /// What is missing, for the user, such as "a download of 574 MB". Empty when it is ready.
    #[serde(default)]
    pub text: String,
    /// The same for calls, which need more. `None`: the addon gives agents no voice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<Voice>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Voice {
    pub state: State,
    #[serde(default)]
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Ready,
    Downloading,
    /// The addon's page for this computer gets it.
    Missing,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}
