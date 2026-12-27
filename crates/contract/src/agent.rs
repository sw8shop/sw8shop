//! The program of an addon that knows one kind of agent. One `Ask` goes to its stdin for `launch`,
//! `control` and `answer`, and one answer comes back on stdout. What happens later comes as `Event` lines
//! in the events file of the launch. `plan check` gets a `CheckAsk` and answers a `Check`, and `forget`
//! gets a `Forget` and answers `{}`. With `history` in the manifest, `history` gets a `History` and answers
//! `Kept`, and `import` gets an `Import` and answers `Imported`. With `read` in the manifest, `read` gets a
//! `Read` and answers `Items`.

use crate::{AgentId, ProjectId};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Ask {
    /// 1.
    pub contract: u32,
    pub project: Project,
    pub agent: Agent,
    /// From version 8. Where the agent's CLI starts: the project's root, or the agent's own folder inside
    /// it. sw8shop starts the CLI of a terminal there, and the program of `chat` starts its CLI there.
    pub folder: PathBuf,
    /// The CLI's own id of the conversation, after its first start.
    pub session: Option<String>,
    /// `session` is of a copy of the project, so this start continues it under a new id.
    pub fork: bool,
    /// The conversation has content.
    pub used: bool,
    /// The addon's own, see `Controlled::options`, and `permission`: the permission level that the user
    /// chose in the chat, see `chat::ChatIn::Set`.
    pub options: BTreeMap<String, String>,
    /// The agent's folder for the addon, in the project.
    pub data: PathBuf,
    /// From version 12. The folder in the project with the copies of files that the user sent. It exists,
    /// and the agent must read everything below it without a question, in its chat and in its terminal.
    pub files: PathBuf,
    /// From version 13. The first words after `sw8shop` of each command that the agent runs without a question
    /// in every permission level, see `free::free_line`. All others ask as any command does.
    pub free: Vec<Vec<String>>,
    /// From version 16. The program of this sw8shop, for `free::free_line`.
    pub program: PathBuf,
    /// `None` for a control of an agent that does not run.
    pub runtime: Option<PathBuf>,
    pub events: Option<PathBuf>,
    /// For `control`: the tone of each signal now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signals: Option<BTreeMap<String, Tone>>,
    /// For `answer`: the question, and an answer for each of its parts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<BTreeMap<String, Answer>>,
    /// Only for the setup agent of a draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<DraftLaunch>,
    /// sw8shop made the project's folder itself and nothing else wrote into it: at the first start after the
    /// user approved the project, or while a folder that `project create` made in the default folder holds
    /// only sw8shop's own files.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_folder: bool,
    /// From version 3.
    pub prompts: Prompts,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Project {
    pub id: ProjectId,
    /// From version 2.
    pub name: String,
    pub root: PathBuf,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Agent {
    pub id: AgentId,
    pub name: String,
    /// `None`: the CLI's own default.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// From version 17, with `auto_compact = true` in the manifest: the CLI compacts the conversation by itself
    /// once its context has this many tokens. `None`: the CLI's own default.
    #[serde(default)]
    pub auto_compact: Option<u64>,
}

/// What sw8shop tells every agent, each ready to use.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Prompts {
    /// Who the agent is and how it works with sw8shop, for the CLI's system prompt.
    pub identity: String,
    /// Skills by name, `sw8shop` and `sw8shop-draft`: the text that `sw8shop --skill` prints.
    pub skills: BTreeMap<String, String>,
}

/// What a setup agent gets at its start, besides what every agent gets.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DraftLaunch {
    pub title: String,
    /// Those that a proposal can name.
    pub addons: Vec<DraftAddon>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DraftAddon {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

/// The answer to `launch`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Launch {
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The conversation that this start must open.
    pub session: String,
    /// What the CLI asks before it opens the conversation.
    #[serde(default)]
    pub setup: Option<String>,
}

/// The answer to `control`.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Controlled {
    pub options: BTreeMap<String, Option<String>>,
    pub input: Option<String>,
    pub terminal: Option<Plain>,
    /// Stop the agent and start it again, if it runs.
    pub restart: bool,
}

/// A terminal that is not the agent's.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Plain {
    pub argv: Vec<String>,
}

/// A line of the events file.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// From version 9: the turn ended because a limit of the provider's plan is reached. `text` is for the
    /// user, such as "Stopped at a limit of Claude. It resets at 14:30.", without the second sentence if the
    /// CLI does not say the time. Once for each such turn. sw8shop shows it as a notification.
    ///
    /// From version 17 the agent's status is `limit` until its next turn or until `resets`, seconds
    /// since 1970, where the CLI tells it.
    Limit {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resets: Option<u64>,
    },
    /// Work of the CLI is open beside its turns, as `chat::Status::background`, at each change. For a CLI
    /// whose chat nobody may read. A sw8shop before 0.1.29 ignores it.
    Background {
        open: bool,
    },
    /// From version 10, at each start: the version of the CLI that this agent runs, in the form of
    /// `CliVersion::installed`.
    Version {
        version: String,
    },
    /// The CLI opened a conversation, at its start or later.
    Session {
        id: String,
        /// It continues this one under its own id.
        from: Option<String>,
    },
    /// Those of the manifest that fit now, in this order.
    Controls {
        ids: Vec<String>,
    },
    Turn {
        state: String,
    },
    Signal {
        id: String,
        #[serde(default)]
        label: String,
        /// `None` removes it.
        text: Option<String>,
        #[serde(default = "unknown")]
        tone: Tone,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        switch: Option<Switch>,
    },
    /// A `Question` of the client protocol. One that does not fit stays in the terminal.
    Question(serde_json::Value),
    QuestionEnd {
        id: String,
    },
    /// Before a launch fails: the stored conversation is not on this computer.
    ConversationMissing,
    /// A line of a later version.
    #[serde(other)]
    Other,
}

fn unknown() -> Tone {
    Tone::Unknown
}

/// The stdin of `plan check`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CheckAsk {
    /// 2.
    pub contract: u32,
}

/// The stdin of `forget`: the provider deletes the conversation of a draft's setup agent.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Forget {
    /// 1.
    pub contract: u32,
    pub session: String,
}

/// The stdin of `history`, from version 9: which conversations does the CLI keep outside sw8shop?
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct History {
    /// 1.
    pub contract: u32,
    /// Those that began here or in a folder inside it. It may have no project.
    pub folder: PathBuf,
}

/// The answer to `history`: newest first, without empty ones, those of subagents, and those that are in a
/// sw8shop project already. It may take 10 s and 1 MiB, so a large file is read only in part.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Kept {
    pub conversations: Vec<Conversation>,
}

/// The stdin of `read`, from version 11: what does the chat of an agent show that does not run? It works
/// without a login, and it starts and changes nothing. An error is a text for the user.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Read {
    /// 1.
    pub contract: u32,
    /// Where the agent's CLI starts, as in `Ask`. It can be gone.
    pub folder: PathBuf,
    /// As in `Ask`.
    pub data: PathBuf,
    /// As in `Ask`: with a fork that did not start yet, the conversation that it continues.
    pub session: String,
    /// Only the items before this one, and an error if there is no such item. `None`: the newest.
    pub before: Option<String>,
    pub count: u32,
    /// From version 18, as in `ChatIn::History`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub around: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// The answer to `read`, as `ChatOut::History` has it after a start of the CLI, oldest first. It may take
/// 10 s and 1 MiB: when `count` items are larger, it has fewer of them and `more`, and an item that alone
/// is too large has its text cut. No items: nothing was said yet. A conversation that is gone is an error.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Items {
    pub items: Vec<crate::chat::Item>,
    pub more: bool,
    /// With `around` or `after`: there are items after these.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub later: bool,
}

/// The stdin of `usage`, from version 18 with `usage = true`: how much of the account's limits is used? It
/// runs without a project, in an empty folder, with 10 s, and starts no turn of a model.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct UsageAsk {
    /// 1.
    pub contract: u32,
}

/// The answer to `usage`, as `ChatOut::Usage`. An error where the CLI cannot tell it now.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct UsageAnswer {
    #[serde(default)]
    pub account: Option<String>,
    pub windows: Vec<crate::chat::UsageWindow>,
}

/// The stdin of `import`, from version 9: copy a conversation with all that belongs to it into the project.
/// A `launch` with this `session`, `used` and `fork` must find it there. The original is only read, and a
/// login is never copied. A copy that is there is replaced, because a launch never writes into it. Of a
/// conversation that is open, the copy has all whole lines. An error is a text for the user.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Import {
    /// 1.
    pub contract: u32,
    /// Of the project.
    pub folder: PathBuf,
    pub session: String,
    /// See `Ask::data`.
    pub data: PathBuf,
}

/// The answer to `import`, within 120 s.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Imported {
    pub conversation: Conversation,
}

/// The stdin of `update`, from version 10. It runs without a project, in an empty folder.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Update {
    /// Changes nothing and prints one `CliVersion` within 10 s. A question to the network asks only for the
    /// version number: it names no user, computer, project or sw8shop. When the user turned the CLI's own
    /// updates or its traffic off, it asks nobody.
    Check,
    /// Prints `InstallLine`s, the last one `Installed`, within 15 minutes. Its process group is killed when
    /// it takes longer or sw8shop ends, and the old version must work also after that. No agent of this
    /// provider starts during it.
    Install,
}

/// The answer to `update` with `check`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CliVersion {
    /// The CLI for the user, such as "Claude".
    pub title: String,
    /// `None`: not known.
    pub installed: Option<String>,
    /// The newest one that the user's install can get. `None`: not known.
    pub newest: Option<String>,
    /// Only when sw8shop cannot update this install: what the user runs. sw8shop only shows it.
    pub command: Option<String>,
    /// It cannot be updated while its agents run, so sw8shop stops them first.
    #[serde(default)]
    pub stops: bool,
    /// One sentence when the update touches the user's own sessions outside sw8shop. It then starts only after
    /// the user confirmed it.
    pub outside: Option<String>,
}

/// A line that `update` with `install` prints.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(untagged)]
pub enum InstallLine {
    /// What it does now, for the user, such as "Downloading".
    Step { step: String },
    /// `problem`: why it failed, for the user. The old version still works then.
    Installed { installed: Option<String>, problem: Option<String> },
}

/// The answer to `plan check`.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Check {
    /// Why it cannot plan now.
    pub problem: Option<String>,
    /// Its page for this computer can fix that.
    pub setup: bool,
    pub models: Vec<Model>,
    /// Those of the CLI's default model.
    pub efforts: Vec<Choice>,
}

/// The answer to one part of a `Question`.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// The id of one of its options.
    Option(String),
    /// Only where `other` is true.
    Text(String),
}

/// The text can be a secret.
impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Answer::Option(id) => write!(f, "Option({id:?})"),
            Answer::Text(_) => write!(f, "Text(..)"),
        }
    }
}

/// A signal shown as a switch.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Switch {
    pub on: bool,
    /// The agent control that a click runs.
    pub control: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Ok,
    Busy,
    Attention,
    Off,
    #[serde(other)]
    Unknown,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Model {
    pub id: String,
    pub name: String,
    /// What this model takes.
    #[serde(default)]
    pub efforts: Vec<Choice>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: String,
    pub name: String,
}

/// A conversation of a provider's CLI outside sw8shop. It stays as it is: an agent continues a copy.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Conversation {
    pub id: String,
    /// The CLI's own title, else its first message, in one line.
    pub title: String,
    /// The last ones that it used.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// Where it began.
    pub folder: PathBuf,
    /// The last use, in seconds since 1970.
    pub updated: u64,
    pub bytes: u64,
    /// A program has it open now. A copy and the original go apart. `None`: the CLI cannot say.
    #[serde(default)]
    pub running: Option<bool>,
}
