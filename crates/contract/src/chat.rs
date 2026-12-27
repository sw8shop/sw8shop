//! The chat of an agent. sw8shop runs `<program> chat` while the agent is on: the first stdin line is the
//! agent's `Ask`, as for `launch`, then `ChatIn` lines follow. The program writes `ChatOut` lines on
//! stdout. It keeps nothing of the conversation: the CLI's own store holds it, and `History` reads it
//! from there. The manifest says how the terminal relates to the chat. `[agent] chat = "alone"`: the chat
//! runs the CLI itself, and the terminal runs only after `AgentTake`, while the chat is stopped.
//! `chat = "beside"`: the terminal always runs, and the chat joins its CLI.
//! Questions take one path in both: `Question` lines in the ask's events file, and the `answer` verb.
//! sw8shop keeps only the newest items, in memory, for its clients.

pub use crate::agent::{Choice, Model};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatIn {
    /// A message of the user. The CLI takes it into the running turn where it can, otherwise as the
    /// next turn. `id` is a UUID from the client: the user item of this message has it, so a message
    /// sent twice is sent once and the client finds its own message. From version 8 the first item with
    /// this id says what the CLI did: the user item, it took the message, and a `notice`, it did not, with
    /// the reason as its text. sw8shop answers `agent prompt` from it.
    /// `paths`: files and folders that go with it, and then the text can be empty. A picture goes as a picture
    /// where the CLI takes one, all others as a path that the agent reads. From version 12 the user item has
    /// them in `paths` and not in its text, also from the CLI's store. sw8shop finds the copies of a project
    /// that moved, so the item gives each path as the store has it.
    Send {
        id: String,
        text: String,
        #[serde(default)]
        paths: Vec<PathBuf>,
    },
    /// Stop the running turn. From version 8 the program answers with `Interrupted`. `keep`, from version 18
    /// with `send_now`: end the running step only, and let the next turn start at once with all messages that
    /// wait, in their order, none lost and none twice. `Interrupted` then withdraws none. With none waiting it
    /// does nothing.
    Interrupt {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        keep: bool,
    },
    /// `None` keeps the value. An id must be one of `Settings`. sw8shop keeps them for the next start:
    /// the model and effort as the agent's, the permission as `Ask::options["permission"]`. From version 9 an
    /// empty value is the CLI's default, and the program answers each `Set` with one `ChatOut::Set`, in order.
    /// From version 17, `auto_compact` is a number of tokens, see `agent::Agent::auto_compact`.
    Set {
        model: Option<String>,
        effort: Option<String>,
        permission: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_compact: Option<String>,
    },
    /// From version 17, with `compact = true` in the manifest: the CLI's own compaction, with `instructions`
    /// about what to keep and what to drop, never as a message of the chat. sw8shop sends it only while the
    /// agent is idle. The program answers with `Compacted`. The history then has a `notice` item at that place,
    /// with the numbers, with `by` if it was given: the name of the agent that asked, or `None` for the
    /// user, and with the `instructions`, so that the user sees whose words went into the summary. The
    /// program keeps `by` and `instructions` for the history itself.
    Compact {
        #[serde(default)]
        instructions: Option<String>,
        #[serde(default)]
        by: Option<String>,
    },
    /// From version 10, with `calls` in the manifest: the user calls the agent. `id` is a UUID from the client.
    /// `offer`: the client's SDP with all its ICE candidates. The program answers with `CallAnswer`. A new
    /// `id` comes after the `CallEnd` of the last one, also when that one had no answer yet, and lines about
    /// an old `id` change nothing. The same `id` with another offer: the client lost the sound, so the old
    /// connection ends and the call goes on with this one. The offer and the answer hold network addresses and
    /// keys, so they never go into a log, a file or a text for the user.
    CallStart { id: Uuid, offer: String },
    /// Hang up. The end comes as `ChatOut::Call`. The end of stdin and of the CLI end a call too.
    CallEnd { id: Uuid },
    /// The items before `before`, or the newest ones, at most `count`. From version 18 with `search`, at most
    /// one of `before`, `around` and `after`: `around` gives `count` items in all with that one in the middle,
    /// and `after` the next ones. An id that is in no item is an error, as with `before`.
    History {
        before: Option<String>,
        count: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        around: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatOut {
    /// The CLI's id of the conversation, at the start and when it changes.
    Session {
        id: String,
    },
    /// New, or again whole with the same id when it changed.
    Item(Item),
    /// More text at the end of an item already sent, as the CLI streams it. Sending the whole item for
    /// each piece would grow the traffic with the square of its length.
    Append {
        id: String,
        text: String,
    },
    /// At each change, and `idle` at its start once the CLI takes a message. sw8shop sends a message of its
    /// own, such as `agent prompt`, like the user's: at any time after `Session`, also in a turn.
    Status(Status),
    Settings(Settings),
    /// The answer to `ChatIn::History`, oldest first.
    History {
        items: Vec<Item>,
        more: bool,
        /// With `around` or `after`: there are items after these.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        later: bool,
    },
    /// From version 8, the answer to `ChatIn::Interrupt`, once the CLI has confirmed the stop. `withdrawn`:
    /// each `Send` that the CLI had not taken and dropped with the stop, oldest first, before version 12 only
    /// its text. Only a new `Send` brings one back, so sw8shop tells who stopped the turn.
    Interrupted {
        withdrawn: Vec<Withdrawn>,
    },
    /// From version 9, the answer to `ChatIn::Set`, once the CLI took or refused it. `problem`: why it did
    /// not, and then no value changed. `later`: the CLI cannot change it while it runs, and has it at its next
    /// start.
    Set {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
        #[serde(default)]
        later: bool,
    },
    /// From version 10, the answer to `ChatIn::CallStart`, within 10 s: the SDP, or a problem for the user.
    CallAnswer {
        id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
    },
    /// From version 10, at each change of a call, also when the provider ends it.
    Call(Call),
    /// From version 10, at the start and at each change: how much is left of the plan.
    Limit(PlanLimit),
    /// From version 17, at the start if the CLI knows it, and after each answer of its model.
    Context(Context),
    /// From version 17, the answer to `ChatIn::Compact`, once the compaction ended. `before` and `after`: the
    /// tokens of the context, `None` where the CLI does not tell. `problem`: why it did not happen, and then
    /// nothing changed.
    Compacted {
        #[serde(default)]
        before: Option<u64>,
        #[serde(default)]
        after: Option<u64>,
        #[serde(default)]
        problem: Option<String>,
    },
    /// Why the chat cannot go on. The program ends after it.
    Problem(Problem),
    /// From version 17, at the start if the CLI knows it, and at each change: how much of each limit window of
    /// the account is used, from the CLI's own interface or events. It never costs a call of the model, and no
    /// login is read for it. It takes the place of `Limit` for the computer's page.
    Usage {
        /// The CLI's name for the account, if it tells several apart.
        #[serde(default)]
        account: Option<String>,
        windows: Vec<UsageWindow>,
    },
    /// A line of a later version.
    #[serde(other)]
    Other,
}

/// One entry of the conversation. A client shows a kind that it does not know as `text`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Item {
    /// Unique in the conversation. A user item has the id of its `ChatIn::Send`.
    pub id: String,
    /// `user`, `agent` (Markdown), `tool`, `plan`, `notice` or `turn`. A `turn` is the last item of a turn that
    /// ended, and `at` is its end. It is there only with `took`.
    pub kind: String,
    /// For a tool, one line such as "Run cargo test".
    pub text: String,
    /// user: `queued` or `sent`. tool: `running`, `done` or `failed`. turn: `stopped` when the user stopped it,
    /// else `done`, also after a failure.
    pub state: Option<String>,
    pub paths: Vec<PathBuf>,
    /// The user said it in a call.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub spoken: bool,
    /// A tool's output or diff. At most 64 KiB, because a page of items must stay far below one frame.
    pub detail: Option<String>,
    /// The full size of the detail, when it was cut.
    pub size: Option<u64>,
    pub steps: Vec<Step>,
    /// Unix seconds.
    pub at: u64,
    /// For a tool and a turn: the seconds of work, for a turn from its start and without the time in which the
    /// agent waited for the user. `None`: not known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub took: Option<u64>,
    /// For a turn: the seconds of `took` in which the model thought. `None`: not known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thought: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Step {
    pub text: String,
    /// `pending`, `running` or `done`.
    pub state: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Status {
    /// `idle`, `working`, `thinking` or `waiting` (a question is open).
    pub state: String,
    /// Unix seconds, when this state began.
    pub since: u64,
    /// Unix seconds: the start of the running turn plus the time in which it waited for the user until now. So
    /// the time since then is the work so far, except while `waiting`. `None`: no turn runs, or not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    /// No turn runs, but work of the CLI is open that a restart would end, such as a background terminal
    /// or a subagent. sw8shop does not restart it by itself then. A sw8shop before 0.1.29 ignores it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
}

/// The values now and the CLI's own choices, under the CLI's own names.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<String>,
    pub models: Vec<Model>,
    /// Those of the CLI's default model.
    pub efforts: Vec<Choice>,
    /// The addon's names for the CLI's permission settings.
    pub permissions: Vec<Choice>,
    /// The ids of those with which the agent does everything without a question, so a client asks the user once
    /// before it sets one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unasked: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Problem {
    pub text: String,
    /// The stored conversation is not on this computer.
    pub missing: bool,
    /// The CLI must ask something in its terminal first, such as whether it may trust the folder.
    pub terminal: bool,
}

/// What the CLI tells about the conversation. `None`: it does not tell, and nothing is guessed.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Context {
    /// In the context now.
    pub tokens: Option<u64>,
    /// The model of the last answer, under the CLI's own name.
    pub model: Option<String>,
    /// Unix seconds: the last call of the model.
    pub at: Option<u64>,
}

/// One limit window of the account, such as its 5 hours or its week.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct UsageWindow {
    /// In the CLI's own words.
    pub name: String,
    /// Percent. `None`: the CLI does not tell, and nothing is guessed.
    pub used: Option<u8>,
    /// Unix seconds.
    pub resets: Option<u64>,
}

/// What is left of the user's plan at the provider.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PlanLimit {
    /// Percent.
    pub left: u8,
    /// For the user, such as "week".
    pub window: String,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets: Option<u64>,
}

/// A message that a stop withdrew.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(from = "Taken")]
pub struct Withdrawn {
    pub text: String,
    /// They are still there, so a client can bring them back into the message box.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<PathBuf>,
}

/// An addon before version 12 of the contract gives only the text.
#[derive(Deserialize)]
#[serde(untagged)]
enum Taken {
    Text(String),
    Whole {
        text: String,
        #[serde(default)]
        paths: Vec<PathBuf>,
    },
}

impl From<Taken> for Withdrawn {
    fn from(taken: Taken) -> Withdrawn {
        match taken {
            Taken::Text(text) => Withdrawn { text, paths: vec![] },
            Taken::Whole { text, paths } => Withdrawn { text, paths },
        }
    }
}

/// A call of the user with an agent.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Call {
    pub id: Uuid,
    pub state: CallState,
    /// Unix seconds.
    pub since: u64,
    /// The provider ends it at this time at the latest, in Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// Why it ended, for the user. `None` when somebody hung up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// It ended because the user started another call.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replaced: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CallState {
    On,
    Ended,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}
