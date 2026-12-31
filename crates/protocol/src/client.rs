//! Client <-> daemon, on `Home::daemon_socket()`.
//!
//! The client sends `Hello`, then one `Request` at a time and reads one `Reply`
//! each. After a successful `Attach` the connection becomes a terminal stream
//! and takes no more requests. Closing it detaches.

use crate::{
    AgentId, CLIENT_PROTOCOL, DraftId, Exit, OLDEST_PROTOCOL, ProgramStatus, ProjectId, Size, TerminalId,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};
/// The types that go through the daemon as an addon gives them.
pub use sw8_contract::{
    action::Attention,
    agent::{Answer, Choice, Conversation, Model, Switch, Tone},
    chat::{
        Call, CallState, Context, Item as ChatItem, PlanLimit, Problem as ChatProblem,
        Settings as ChatSettings, Status as ChatStatus, Step as ChatStep, UsageWindow, Withdrawn,
    },
    dictation::{Check as Dictation, State as DictationState, Voice},
    setup::{Control, SetupAnswer, SetupChoice, SetupInput, SetupLink, SetupState},
};
use uuid::Uuid;

/// The most UTF-8 bytes of one `Action::Submit`. A terminal keeps at most 4 MiB of input for a program that
/// does not read yet, so its memory cannot grow without end, and more would always be refused.
pub const MOST_SUBMITTED: usize = 4 << 20;

/// The most entries of one `Folder`. The reply is one frame of at most 16 MiB, and a name of 255 bytes
/// can need six times as many in JSON.
pub const MOST_ENTRIES: usize = 5_000;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Hello {
    /// The oldest version that the client speaks. A daemon that takes only 15 does not see `newest`.
    pub protocol: u32,
    /// `None`: only `protocol`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest: Option<u32>,
}

impl Default for Hello {
    fn default() -> Hello {
        Hello { protocol: OLDEST_PROTOCOL, newest: Some(CLIENT_PROTOCOL) }
    }
}

/// Why a daemon refuses a message that it cannot read.
pub fn not_understood(e: impl std::fmt::Display) -> Error {
    let text = e.to_string();
    // A request, or a value in one, that came after this version.
    match text.contains("unknown variant") {
        true => Error::new(ErrorCode::UnsupportedProtocol, OLDER_THERE),
        false => Error::new(ErrorCode::InvalidRequest, text),
    }
}

/// The user reads it on the newer side, at the one thing that the older one cannot do.
pub const OLDER_THERE: &str =
    "sw8shop on that computer is older and cannot do this. Update sw8shop there for this.";

/// The `Hello` of the CLI. `terminal` only labels its requests, so that an addon question goes to the
/// chat of the agent in that terminal. Nobody checks it: every program of the account has all rights.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HelloFrom {
    #[serde(flatten)]
    pub hello: Hello,
    /// `$SW8SHOP_TERMINAL`: the terminal that it was started in, or the launch of the agent in a chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<TerminalId>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Request {
    DaemonStatus,
    /// Stops the daemon and ends every terminal. The next daemon starts the agents of the projects that
    /// are on again, in their conversations.
    DaemonStop,
    /// Each of these five answers with `Update`. The updater of this computer stops this daemon and
    /// starts the next one, which reports the result.
    UpdateStatus,
    /// Asks the update source of this computer, up to 60 s. Nothing changes.
    UpdateCheck,
    /// Installs `version`, the one that the last check found, and then the newest official addons.
    /// The install ends every terminal, and the agents come back in their conversations. Without `when` it
    /// starts only if `Update::busy` is empty, else nothing changes.
    UpdateInstall {
        version: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        when: Option<CliWhen>,
    },
    /// Ends the waiting of `Update::when_idle`.
    UpdateCancel,
    /// The daemon checks at its start and each day. The automatic mode also installs, when the agents are
    /// idle and no draft, terminal or addon page is open.
    UpdateAuto {
        on: bool,
    },
    /// The CLIs of the providers on this computer, of those whose addon can update them. The daemon checks
    /// their versions at its start and every 6 hours. `check`: ask again first, up to 10 s. Answers with
    /// `Clis`.
    Clis {
        #[serde(default)]
        check: bool,
    },
    /// Installs the newest version and restarts the running agents of this provider in their conversations.
    /// When the newest one is installed already, it only restarts those that run an older one. An agent that
    /// is stopped stays so. Without `when` it starts only if nobody works and `Cli::outside` is empty, else it
    /// changes nothing and says who works. Answers with `CliUpdate`.
    CliUpdate {
        /// The `provider` of one of `Clis`.
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        when: Option<CliWhen>,
    },
    /// Ends the waiting of an update, or closes its failure. Answers with `Done`.
    CliCancel {
        provider: String,
    },
    /// Makes a new project, off and without agents or addons. `path`: its folder, which may exist and
    /// hold files, such as a repository. Without it the folder `name` in the default folder of this
    /// computer, `ProjectsFolder`. A folder that has a project already is refused, `ProjectOpen` opens
    /// it. Answers with `Project`.
    ProjectCreate {
        name: String,
        path: Option<PathBuf>,
    },
    /// The projects that this computer knows: created or opened here.
    ProjectList,
    /// Sets the folder of new projects on this computer, and makes it if it is missing. The projects
    /// that exist stay where they are. Answers with `Daemon`, whose `projects` it is.
    ProjectsFolder {
        path: PathBuf,
    },
    /// If the window of this computer shows notices, those of its other computers too. Answers with
    /// `Daemon`.
    Notifications {
        on: bool,
    },
    /// If sw8shop announces this computer on the local network and lists the others that do. macOS can still
    /// announce its name for other services. Answers with `Daemon`.
    Discovery {
        on: bool,
    },
    /// If the daemon starts when the user logs in to this computer. Only the user turns it on, and only for
    /// the installed sw8shop. `ErrorCode::Blocked`: the system does not allow it. Answers with `Daemon`.
    StartAtLogin {
        on: bool,
    },
    /// A notice for the user, from the calling agent or from a person. Answers with `Notified`.
    Notify {
        text: String,
        /// An absolute path to a PNG, JPEG or GIF of at most 10 MB. The daemon keeps a copy.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image: Option<PathBuf>,
    },
    /// For a client that shows notices. The first read, without `after`, answers at once with those that
    /// waited because no client had them. Each later one has the last `mark` as `after`, says with it that
    /// this client has them up to there, and answers with newer ones, or with none after 20 s. A question
    /// that is over leaves the queue by itself. Answers with `Notices`.
    Notices {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
    },
    /// The picture of a notice, for a client on another device. Answers with `File`.
    NoticeImage {
        id: u64,
    },
    /// Opens the sw8shop project in this folder, where it is. One that this computer did not know comes
    /// off, and starts nothing until the user turns it on. `no_project`: there is none, and nothing was
    /// written. Its message says how to create one. Answers with `Project`.
    ProjectOpen {
        path: PathBuf,
    },
    /// What is in a folder of this computer, to choose a project or a file there. `None`: the home
    /// folder of the daemon's user. Answers with `Folder`.
    FolderList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<PathBuf>,
    },
    /// What can propose a project on this computer. Answers with `Planners`.
    Planners,
    /// The conversations that the CLIs on this computer keep for this folder and those inside it, outside
    /// sw8shop. The folder needs no project. Answers with `Conversations`.
    Conversations {
        folder: PathBuf,
    },
    /// The drafts of new projects on this computer, newest first. Answers with `Drafts`.
    Drafts,
    /// Keeps the provider, model, effort and the unsent text of the message box. The first save creates
    /// the draft with its folder, its own project and its setup agent, and starts nothing. A new model
    /// or effort restarts a running setup agent in the same conversation. `conflict`: another provider
    /// after the setup agent was used. Answers with `Draft`.
    DraftSave {
        draft: DraftId,
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default)]
        text: String,
    },
    /// The client starts the setup agent with `AgentStart` and attaches its terminal as for any agent.
    /// It runs until the user stops it, also without a window. Answers with `Draft`.
    DraftRead {
        draft: DraftId,
    },
    /// Names the draft. From its setup agent it is only that agent's name for it. From anybody else it is the
    /// user's, which counts more and also goes into the proposal and the suggestion, each with a new
    /// revision; an empty one takes the user's name away. Answers with `Draft`.
    DraftTitle {
        /// `None`: the draft whose setup agent has the caller's terminal.
        draft: Option<DraftId>,
        title: String,
    },
    /// For the setup agent of a draft: a `ProposalText` as JSON. The daemon checks it and keeps it
    /// with a new revision, as `Draft::suggestion` if the saved version is the user's. Answers with
    /// `Text` for the agent; `invalid_request` names each problem on a line of its own.
    DraftPropose {
        /// `None`: the draft whose setup agent has the caller's terminal.
        draft: Option<DraftId>,
        proposal: serde_json::Value,
    },
    /// For the setup agent of a draft. Answers with `Text`: the saved version as `ProposalText` JSON, or
    /// that there is none.
    DraftShow {
        /// `None`: the draft whose setup agent has the caller's terminal.
        draft: Option<DraftId>,
    },
    /// The user saves an edited version. A new name in it is also the user's name for the draft.
    /// `conflict`: the saved version is not `revision` now, and nothing changed. `invalid_request` names
    /// what to fix, as for the setup agent. Answers with `Draft`.
    DraftEdit {
        draft: DraftId,
        revision: Uuid,
        proposal: ProposalText,
    },
    /// The user takes `Draft::suggestion` as the saved version, or drops it. `conflict`: the suggestion
    /// is not `revision` now. Answers with `Draft`.
    DraftSuggestion {
        draft: DraftId,
        revision: Uuid,
        accept: bool,
    },
    /// Ends the setup agent and forgets the draft with its folder. Its CLI deletes the conversation that
    /// the draft began, if it can, and never another one. Answers with `Text`, which says if it did.
    DraftDelete {
        draft: DraftId,
    },
    /// The user approves exactly this saved version. It creates a new folder with the project and its
    /// agents and starts them like `ProjectOn`, then ends the draft like `DraftDelete`, but its
    /// conversation stays in the history of its CLI. Nothing was written before. Again is fine and starts
    /// nothing. `conflict`: another version is
    /// saved now, also when its folder got taken meanwhile, and nothing was created. Answers with
    /// `Draft`, whose state is then `created`.
    DraftCreate {
        draft: DraftId,
        revision: Uuid,
    },
    /// Gives the project another name. Its folder keeps its name and place. Refused for a name that
    /// another project of this computer has. Nothing restarts, see `Agent::runs_as`. Answers with `Project`.
    ProjectRename {
        project: ProjectId,
        name: String,
    },
    /// Sets `Project::continue_after_limit`. Only the user. Answers with `Project`.
    ProjectContinue {
        project: ProjectId,
        on: bool,
    },
    /// Ends every terminal of the project. Nothing can start in it until `ProjectOn`, also after a
    /// restart. Its agents, conversations and addons stay. Answers with `Project`, like `ProjectOn`.
    /// `still_running`: something may have survived, and the project stays on.
    ProjectOff {
        project: ProjectId,
    },
    /// Starts every agent of the project in the background and answers at once. Its terminal is 80x24
    /// until a window attaches. While the daemon and the project are on, its agents run: the daemon
    /// starts them again after its own start, and starts a CLI again in its conversation when it ends
    /// by itself after it ran 30 s. A failed start, or an earlier end, leaves the agent stopped with
    /// its `problem`, and nothing tries again by itself. No agent gets a message.
    ProjectOn {
        project: ProjectId,
    },
    /// Ends every terminal of the project like `ProjectOff` and forgets it on this computer, with its
    /// agents. With `trash`, its folder goes to the Trash of this computer first, and a failure forgets
    /// nothing: the project stays, off. Without, the folder stays, and `ProjectOpen` opens it again. The
    /// conversations stay in the history of their CLIs. A draft ends with `DraftDelete`. Answers with
    /// `Text` for the user.
    ProjectDelete {
        project: ProjectId,
        #[serde(default)]
        trash: bool,
    },
    /// Copies the addon package in this folder of the daemon's computer and makes it available,
    /// without a restart. It runs nothing of it and enables it for no project. The same content again
    /// is fine, an older version than the installed one is refused. After every install, the older
    /// releases of that addon go, unless something runs from them. Answers with `AddonPackage`, or with
    /// `AddonForeign` and installs nothing: this content is not from sw8shop, is not installed, and is not
    /// the `agreed` one. An agent gets an error then, because only the user can agree.
    AddonInstall {
        path: PathBuf,
        /// `AddonForeign::digest`, after the user agreed to it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agreed: Option<String>,
        /// Another addon is refused before any copy.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        addon: Option<String>,
    },
    /// Removes an addon from this computer: every installed release and what it keeps here for all projects.
    /// What it wrote in a project stays. Refused while a project here has the addon, or while something of it
    /// runs. Answers with `Done`.
    AddonUninstall {
        addon: String,
        /// What the user saw and agreed to. First its agents stop, its calls end and its projects lose it.
        /// The agents stay in their projects. `Conflict` if something else uses the addon now. An error in
        /// the middle says what is done.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        everywhere: Option<AddonUse>,
    },
    /// What uses an installed addon, and what goes with it. Answers with `AddonUse`.
    AddonUse {
        addon: String,
    },
    /// Downloads the signed list of official addons and answers the newest stable release of each with
    /// `OfficialAddons`. The daemon keeps the list, which names the releases that are official.
    AddonOfficial,
    /// Downloads the newest release of an official addon, checks it against the signed list and installs it like
    /// `AddonInstall`. One that is installed already answers at once. Answers with `AddonPackage`.
    AddonDownload {
        addon: String,
    },
    /// For each installed addon in the signed list, downloads its newest release there when it is newer
    /// than every installed one. Answers with the releases that it installed, as `AddonPackages`.
    AddonUpdate,
    /// The latest release of each usable package. Answers with `AddonPackages`.
    AddonPackages,
    /// The panel of an addon that this project has. The daemon does not run it. Answers with
    /// `AddonUi`.
    AddonUi {
        /// `None`: for the computer, see `AddonPackage::computer`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectId>,
        addon: String,
    },
    /// The addons of a project, each with its newest release here. Answers with `AddonSelections`.
    AddonSelections {
        project: ProjectId,
    },
    /// Clients up to 0.1.25 choose the version of an addon for a project with it. Always an error.
    AddonSelect {},
    /// Runs a declared action once, in the folder of the project. The project must be on and have
    /// the addon. Answers with `AddonOutput`.
    AddonRun {
        /// `None`: for the computer, with the newest release. Only for an action that allows it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectId>,
        addon: String,
        action: String,
        /// The release that a panel expects, from `AddonUi`. If the project uses another one, nothing
        /// starts. `None`: the one that the project uses.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        release: Option<String>,
        /// The action gets `{"input": ...}` on stdin, also when this is null.
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        input: serde_json::Value,
    },
    /// Enables an addon for a project. Again is fine. Answers with `Addons`.
    AddonAdd {
        project: ProjectId,
        addon: String,
    },
    /// Disables an addon for this project only. Its package, the agents and all data stay, and what
    /// runs goes on. Answers with `Addons`.
    AddonRemove {
        project: ProjectId,
        addon: String,
    },
    /// In a project that is on, it starts the new agent like `ProjectOn`.
    AgentAdd {
        project: ProjectId,
        name: String,
        /// The `id` of one of `AgentProviders`.
        provider: String,
        /// `None`: the CLI's own default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// See `AgentFolder`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
        /// The id of one of the `Conversations` of the project's folder. The agent continues a copy of it,
        /// and without `folder` it starts where the conversation began.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation: Option<String>,
    },
    AgentList,
    /// What an agent of this project can run on. Answers with `Providers`.
    AgentProviders {
        project: ProjectId,
    },
    /// The computers on the LAN that claim to run sw8shop. A claim gives no access. Answers with
    /// `Peers`.
    Peers,
    /// The user's other Macs and Windows computers on the Tailscale network of this computer. Empty when
    /// Tailscale is not there or is off. It asks Tailscale each time, so ask when the user wants to choose,
    /// not in a poll. Answers with `Devices`.
    Devices,
    /// The index of this computer: the other machines that its user reaches from it with `ssh`. This
    /// computer is not in it. Answers with `Machines`.
    MachineList,
    /// Puts an SSH host into the index, a machine without sw8shop, or finds it there. `ssh`: where the user
    /// connects with `ssh`, an alias of the ssh settings, `user@host` or `ssh://user@host:port`. The index has one
    /// machine for each `ssh`, and one that it has stays as it is. Nobody connects to it. Answers with `Machine`.
    MachineAdd {
        ssh: String,
        name: Option<String>,
    },
    /// Gives a machine of the index another name, or none. Answers with `Machine`.
    MachineRename {
        id: Uuid,
        name: Option<String>,
    },
    /// How others show and find this computer. Tailscale is asked each time, so ask once for each connection.
    /// Answers with `Reach`.
    Reach,
    /// Keeps what the machine `id` answered to `Reach`: its `called` and `hosts`. Refused when a host does
    /// not pass `is_host`. A `name` that only repeats `called` as a plain host name goes: a pairing wrote
    /// it and not the user. Answers with `Machine`.
    MachineReach {
        id: Uuid,
        name: String,
        hosts: Vec<String>,
    },
    /// Takes a machine out of the index, also one that is not in it. The user's ssh login there stays. Answers
    /// with `Done`.
    MachineRemove {
        id: Uuid,
    },
    /// Connects once to the sw8shop of another computer, over the ssh that the user has set up, and puts it into
    /// the index as a `remote_sw8shop`, in place of the machine with this `target` or this id. Nothing changes
    /// there, and ssh asks nothing. `target`: as `ssh` of `MachineAdd`. `expects`: the instance that the user
    /// chose. When another one answers, nothing is saved. Only the user may ask, at this computer: the sw8shop
    /// there names itself in the user's list. A caller that leaves before
    /// the answer stops it, and nothing is saved. Answers with `Connect`.
    MachineConnect {
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expects: Option<Uuid>,
    },
    /// Who can log in at this computer with a key that sw8shop put into its `authorized_keys`: phones, and
    /// computers that a version up to 0.1.25 let in. Answers with `Logins`.
    Logins,
    /// Takes the login with this `Login::key` away and ends the SSH connections over which other computers and
    /// phones use this sw8shop. Those that may still log in come back by themselves. An SSH session beside
    /// sw8shop can stay until it closes.
    /// Answers with `Notes`.
    LoginRemove {
        key: String,
    },
    /// `LoginRemove` for a phone, which gives up its own key over its link. Refused for a full login.
    LoginLeave {
        key: String,
    },
    /// Starts the agent's CLI, or finds the running one. Answers with `Agent` after the CLI confirmed
    /// the conversation, or when it asks for a setup step first, see `Agent::setup`. Its `terminal` is
    /// `None` when the CLI runs alone in its chat. The daemon starts the agents of a project that is on
    /// by itself; this starts one after `AgentStop`, or tries again after a `problem`.
    AgentStart {
        agent: AgentId,
        size: Size,
        /// Only after the user asked for it: a stopped agent leaves its stored conversation where it is
        /// and starts in a new one.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        new: bool,
    },
    /// Ends the agent's CLI, also in the middle of its work, and starts it again in its conversation, on
    /// the release of its addon that its project selects now. A stopped agent only starts. Answers like
    /// `AgentStart`.
    AgentRestart {
        agent: AgentId,
    },
    /// The terminal of a running agent, for the user's keys. When its CLI runs alone in its chat, the
    /// chat ends at once, also in a turn or a question, and a terminal runs the CLI in the same
    /// conversation until `AgentRelease`. No other request moves it there. Answers with `Terminal`.
    AgentTake {
        agent: AgentId,
        size: Size,
    },
    /// Back to the chat after `AgentTake`, unless the CLI works. A dialog ends without an answer, and a line
    /// typed in the terminal and not sent is lost. Answers with `Agent`.
    AgentRelease {
        agent: AgentId,
    },
    /// Ends the agent's CLI, also in the middle of its work. The conversation stays. It stays stopped
    /// until `AgentStart`, also across a daemon restart and `ProjectOff` and `ProjectOn`. For the
    /// setup agent of a draft it turns the draft off. Answers with `Agent`.
    AgentStop {
        agent: AgentId,
    },
    /// Ends the agent like `AgentStop` and puts it away: nothing starts it, and it does not hold its name. Its
    /// conversation, settings and data stay. The project keeps this, so a copy of its folder has it too.
    /// Answers with `Agent`.
    AgentArchive {
        agent: AgentId,
    },
    /// Brings an archived agent back, under `name` if there is one. In a project that is on it starts, unless
    /// `AgentStop` stopped it before. Refused when another agent has the name now. Answers with `Agent`.
    AgentUnarchive {
        agent: AgentId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Gives the agent another name. Its conversation, settings and data stay. Refused for a name that
    /// another agent of its project has. Nothing restarts, see `Agent::runs_as`. Answers with `Agent`.
    AgentRename {
        agent: AgentId,
        name: String,
    },
    /// Marks the agent as a favorite of its project, or takes the mark away. A client shows the favorites of
    /// a project that it shows closed. Answers with `Agent`.
    AgentFavorite {
        agent: AgentId,
        favorite: bool,
    },
    /// Puts the agent before `before`, an agent of its project, or at the end. Every list of the project's
    /// agents has this order. Answers with `Agent`.
    AgentMove {
        agent: AgentId,
        before: Option<AgentId>,
    },
    /// Changes where the agent's CLI starts: a folder inside its project, relative to the project's folder
    /// or absolute, for example the agent's own git worktree. `None` or `.`: the project's folder. Refused
    /// for a folder that is not there, or whose real path is outside the project. The project's data stays
    /// where it is. Nothing restarts: a CLI that runs moves at its next start. Answers with `Agent`.
    AgentFolder {
        agent: AgentId,
        folder: Option<String>,
    },
    /// Ends the agent's CLI, also in the middle of its work, and forgets the agent in its project. The
    /// provider keeps the conversation, and AGENTS.md stays as it is. Answers with `Done`.
    AgentRemove {
        agent: AgentId,
    },
    /// Answers an open question of the agent's CLI, with one answer for each part.
    /// Answers with `Done` when the CLI has the answer, with `conflict` and the addon's reason when it
    /// does not take it, for example because the terminal answered first. Never sent twice.
    AgentAnswer {
        agent: AgentId,
        question: String,
        answers: BTreeMap<String, Answer>,
    },
    /// The conversation of an agent whose addon has a chat. With `after`, the answer waits up to 20 s for
    /// something newer, so that one reader of an open chat needs no polling. Answers with `Chat`.
    ChatRead {
        agent: AgentId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<ChatMark>,
    },
    /// Items before the item `before`, or the newest ones, from the CLI's own store. Also for an agent that
    /// does not run: then `before` is an item of such an answer, because one that the chat showed live can
    /// have another id. There can be fewer than `count`, only `more` says if it is the end. Answers with
    /// `ChatItems`.
    ChatHistory {
        agent: AgentId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        count: u32,
        /// At most one of `before`, `around` and `after`: `around` gives `count` items in all with that one in
        /// the middle, and `after` the next ones. Needs an addon that searches.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        around: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    /// The items of the project's conversations that have `text`, newest first, of `agents` or of all. `tools`:
    /// also the lines and outputs of tools. `skip`: the hits to leave out. Answers with `Found`.
    AgentSearch {
        project: ProjectId,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        agents: Vec<AgentId>,
        text: String,
        #[serde(default)]
        tools: bool,
        #[serde(default)]
        skip: u32,
        count: u32,
    },
    /// A file that an item of the agent's chat names in `paths` since the chat started, one of its message box,
    /// or a picture inside the project, told by its ending. A relative path begins at the agent's folder. For a
    /// client on another device, so only a file whose base64 fits a frame. Answers with `File`.
    ChatFile {
        agent: AgentId,
        path: PathBuf,
    },
    /// A message of the user to the chat. `id` is a UUID of the client: the user item of the message
    /// has it, and the same message again sends nothing. Answers with `Done`.
    ChatSend {
        agent: AgentId,
        id: String,
        /// Can be empty with `files`.
        text: String,
        /// Of the message box, which they leave. `not_ready` while one is not ready, and then nothing is sent.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<Uuid>,
        /// Of the message box that the text came from. The box is empty then, but keeps a dictated text that
        /// came later.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<u64>,
    },
    /// Keeps the text that the user has not sent, for every client. `revision` is the one of the message box
    /// that the client changed. A dictated text that came at the end since then stays there. `conflict`:
    /// another client wrote another text meanwhile, and nothing changed. Answers with `MessageBox`.
    MessageSave {
        agent: AgentId,
        revision: u64,
        text: String,
    },
    /// Puts a file or a folder of the daemon's computer into the message box, by its path and without a copy.
    /// On macOS a HEIC picture becomes a JPEG in the project, also in `FileCopy` and `AgentPrompt`.
    /// `id` is of the client. Answers with `MessageBox`.
    FileAdd {
        agent: AgentId,
        id: Uuid,
        path: PathBuf,
    },
    /// Copies a file of another device into the message box, on a connection of its own. `size`: at most
    /// `MOST_COPIED`. Answers with `Done`, and then each `Bytes` frame is the next piece. After `size` bytes it
    /// answers with `Done` again, and the file is ready. A connection that ends before that leaves it failed.
    /// The same `id` again starts it from the beginning.
    FileCopy {
        agent: AgentId,
        id: Uuid,
        /// Without a folder.
        name: String,
        size: u64,
    },
    /// Takes a file out of the message box, and ends and deletes its copy. A file that `FileAdd` named stays
    /// where it is. Answers with `MessageBox`.
    FileRemove {
        agent: AgentId,
        id: Uuid,
    },
    /// The user speaks, so the addon's program starts now and has its model when the recording comes. The
    /// program can end 30 seconds after its last use, so the client repeats this every 20 seconds while it
    /// records. Answers with `Done` at once. `Dictate` works without it, but the text then takes longer.
    DictateReady {
        agent: AgentId,
    },
    /// A recording whose text comes to the end of the message box. Needs `MessageBox::dictation`. `id` is of
    /// the client, and the same one again does nothing. Answers with `Done` when the daemon has it on its
    /// disk.
    Dictate {
        agent: AgentId,
        id: Uuid,
        /// A WAV file in base64: 16 kHz, mono, 16 bits. About 6 minutes fit in a frame.
        audio: String,
    },
    /// One that failed or was silent. Answers with `Done`.
    DictateRetry {
        agent: AgentId,
        id: Uuid,
    },
    DictateDiscard {
        agent: AgentId,
        id: Uuid,
    },
    /// Stops the running turn. Answers with `Withdrawn`.
    ChatInterrupt {
        agent: AgentId,
        /// End the running step only: the agent reads all messages that wait at once. Refused where
        /// `Agent::sends_now` is false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        send_now: bool,
    },
    /// The user calls an agent that has `Agent::calls`. The client makes `id`. `offer`: its SDP with all its
    /// ICE candidates. The answer names the other end of the sound, and the
    /// client does not need to know who that is. The same
    /// `id` and offer again give the same answer. The same `id` with another offer goes on with the call after
    /// the client lost the sound. A new `id` ends every
    /// other call on this computer first, so the newest one always wins. The client must keep reading
    /// it with `CallRead`: the daemon ends a call `CALL_ALONE` after its last read. Answers with `CallAnswer`.
    CallStart {
        agent: AgentId,
        id: Uuid,
        offer: String,
    },
    /// A call of the agent. `after`: the `mark` of the last read, and then it answers at a change or
    /// after 10 s. It also answers after the end of the call, with the reason, for
    /// some minutes.
    /// Answers with `Call`.
    CallRead {
        agent: AgentId,
        id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
    },
    /// Brings the packets of a call through this connection, for a client that no straight way reaches. It
    /// works if the answer to `CallStart` names an address on 127.0.0.1: the sound then ends on the
    /// daemon's computer. A client on another computer puts a UDP socket of its own 127.0.0.1 in place of
    /// that address, with the lowest priority. Answers with `Done`, and then each `Bytes` frame, in both
    /// directions, is one packet of that socket. An empty one is none. `Json` frames are `sound::Got`, and
    /// `sound::Sound` keeps the lag short. The connection ends with the call.
    CallSound {
        agent: AgentId,
        id: Uuid,
    },
    /// Hangs up. A call that is over is no error. Answers with `Done`.
    CallEnd {
        agent: AgentId,
        id: Uuid,
    },
    /// Changes the values of `ChatSettings` and keeps them on the agent for its next start. `None` keeps a
    /// value, and an empty one is the CLI's default. Answers with `Set` once the CLI took them, or with an
    /// error that has the CLI's reason, and then nothing changed.
    ChatSet {
        agent: AgentId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission: Option<String>,
        /// The limit for the CLI's own compaction: tokens as `215000`, `215k` or `1m`, and empty for the CLI's
        /// default. Refused where `Agent::auto_compacts` is false.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto_compact: Option<String>,
    },
    /// The CLI's own compaction of the agent's conversation, with `instructions` about what to keep and what to
    /// drop. It waits for the end of the turn and for the compaction, and answers with `Compacted`. An agent
    /// that asks for itself cannot wait: `Done` at once, and it runs when its turn ends. One compaction or clear
    /// of an agent waits at a time.
    AgentCompact {
        agent: AgentId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
    },
    /// A new, empty conversation for the agent, after the end of its turn, as `AgentCompact` waits. The old one
    /// stays. Answers with `Cleared`, or `Done` to an agent that asks for itself. `back`: in place of an empty
    /// one, this conversation, which an earlier clear of the agent left, see `Cleared`.
    AgentClear {
        agent: AgentId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        back: Option<String>,
    },
    /// A second agent with the settings of this one and a copy of its conversation up to now, in its project.
    /// Both go on separately. A copy that an agent asks for gets no permission that the user chose. Refused where
    /// `Agent::clones` is false. Answers with `Agent`.
    AgentClone {
        agent: AgentId,
        name: String,
    },
    /// The usage of the accounts of this computer, as their chats told it last. Answers with `Usage`.
    Usage,
    /// Gives a message to an agent's CLI at once, also in the middle of its turn. Nothing keeps it for later:
    /// `not_ready` says why nothing was sent, when it would go wrong or nowhere. The agent does not run, its
    /// conversation is not open yet, or its CLI is in its terminal and shows a dialog there, which this never
    /// answers, see `AgentKeys`, or has a typed line that nobody sent. Answers with `Agent` when the message is
    /// on its way to the CLI: `Agent::turns` are those before the turn that takes it. Without an answer it is
    /// unknown if it was sent, and nobody sends it again by itself.
    AgentPrompt {
        agent: AgentId,
        text: String,
        /// Files and folders of the daemon's computer that go with it. A terminal gets them under the text.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        paths: Vec<PathBuf>,
    },
    /// Types into the agent's terminal as a user at it does, also into a dialog. Answers with `Done`
    /// when the terminal has it, or with `not_ready` and why nothing was sent: also for an agent whose
    /// CLI runs alone in its chat, which has no terminal until `AgentTake`.
    AgentKeys {
        agent: AgentId,
        input: String,
    },
    /// The last lines of the agent's terminal as plain text. Answers with `Text`.
    AgentRead {
        agent: AgentId,
        lines: u32,
    },
    /// Answers with `Agent` as soon as its status is one of `until`, or with the error `timeout`.
    /// The connection takes no other request meanwhile.
    AgentWait {
        agent: AgentId,
        /// `idle`, `working`, `done`, `blocked`, `error` or `stopped`. Empty: all but `working`.
        #[serde(default)]
        until: Vec<String>,
        /// `Agent::turns` from before a prompt. Only a later turn counts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_turn: Option<u64>,
        timeout_ms: u64,
    },
    /// Opens the page that an installed addon has for this computer, without any project. Answers with
    /// `AddonSetup`, of the page that is open already if there is one.
    AddonSetupOpen {
        addon: String,
        /// The user sits at this computer, so its own browser can be used.
        local: bool,
    },
    /// The state now. A page that nobody reads for two minutes closes.
    AddonSetupRead {
        session: Uuid,
    },
    /// Only after the user did it. Answers with `AddonSetup`.
    AddonSetupSend {
        session: Uuid,
        answer: SetupAnswer,
    },
    /// Also ends what the page was doing.
    AddonSetupClose {
        session: Uuid,
    },
    /// One of `Agent::controls`. Answers with `Agent`, or with a new `Terminal` that the user must
    /// see, for example for a sign-in.
    AgentControl {
        agent: AgentId,
        control: String,
        size: Size,
    },
    TerminalStart {
        project: ProjectId,
        argv: Vec<String>,
        size: Size,
    },
    TerminalList,
    /// Ends a terminal that is not an agent's, see `AgentStop`. The terminal of a draft's setup agent
    /// ends as `AgentStop` ends it, and the answer is a `Text` that says so.
    TerminalKill {
        terminal: TerminalId,
    },
    Attach {
        terminal: TerminalId,
        mode: AttachMode,
        size: Size,
    },
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttachMode {
    /// Read only. Never changes the terminal size.
    Observe,
    /// Become the controller. Fails with `controlled` if there is one.
    Control,
    /// Become the controller and turn the current one into an observer.
    Take,
}

/// The answer to `Hello` and to each `Request`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
// One for each request, so its size does not matter.
#[allow(clippy::large_enum_variant)]
pub enum Reply {
    Daemon(Daemon),
    Update(Update),
    /// Sorted by `provider`.
    Clis(Vec<Cli>),
    /// `started`: it runs or waits now. Else `busy` and `cli.outside` are what the user must know before a
    /// `when`.
    CliUpdate {
        cli: Cli,
        started: bool,
        busy: Vec<BusyAgent>,
    },
    Project(Project),
    Projects(Vec<Project>),
    Folder(Folder),
    Planners(Vec<Planner>),
    Conversations(Vec<ProviderConversations>),
    /// Newest first.
    Drafts(Vec<DraftInfo>),
    Draft(Draft),
    /// The addons of one project.
    Addons(Vec<String>),
    AddonPackage(AddonPackage),
    AddonForeign(AddonForeign),
    /// Sorted by id.
    AddonPackages(Vec<AddonPackage>),
    /// Sorted by id.
    OfficialAddons(Vec<OfficialAddon>),
    AddonUi(AddonUi),
    AddonUse(AddonUse),
    /// Sorted by id.
    AddonSelections(Vec<AddonSelection>),
    AddonOutput(AddonOutput),
    AddonSetup(AddonSetup),
    Agent(Agent),
    Agents(Vec<Agent>),
    Providers(Vec<Provider>),
    Text(Text),
    /// Sorted by name.
    Peers(Vec<Peer>),
    /// Sorted by name.
    Devices(Vec<Device>),
    Machine(Machine),
    /// Sorted by `ssh`.
    Machines(Vec<Machine>),
    /// `name`: of the computer, for people, such as "Zoë’s Mac mini". `hosts`: where others may find it, the
    /// likeliest first: names or IP addresses without a user and a port, at most `MOST_HOSTS`.
    Reach {
        name: String,
        hosts: Vec<String>,
    },
    Terminal(Terminal),
    Terminals(Vec<Terminal>),
    Attached(Terminal),
    Chat(Chat),
    /// The SDP of the other end.
    CallAnswer {
        answer: String,
    },
    Call(CallNow),
    MessageBox(MessageBox),
    /// Oldest first. `more`: the CLI has earlier ones.
    ChatItems {
        items: Vec<ChatItem>,
        more: bool,
        /// With `around` or `after`: there are items after these.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        later: bool,
    },
    /// The answer to `AgentSearch`: `more` hits are not among them.
    Found {
        hits: Vec<SearchHit>,
        more: u32,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        problems: Vec<SearchProblem>,
    },
    /// The whole file in standard base64.
    File {
        size: u64,
        data: String,
    },
    /// The messages that a stop withdrew, as they were sent, oldest first: the CLI had not read them, and
    /// only a new send brings one back.
    Withdrawn(Vec<Withdrawn>),
    /// `now`: the CLI has the new values, from its next turn on. Otherwise the agent takes them at its next
    /// start.
    /// See `AgentCompact`: the tokens of the context. `None`: the CLI does not tell.
    Compacted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
    },
    /// See `Request::Usage`: each installed addon with agents, and each account of one.
    Usage(Vec<AccountUsage>),
    /// See `AgentClear`: the conversation that it left. `None`: nothing had happened in it.
    Cleared {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        old: Option<String>,
    },
    Set {
        now: bool,
    },
    /// `false`: no client was open, so the notice waits for the next one.
    Notified {
        received: bool,
    },
    /// Oldest first. `mark` is the `after` of the next read.
    Notices {
        mark: u64,
        notices: Vec<Notice>,
    },
    Connect(Connect),
    Logins {
        logins: Vec<Login>,
        /// How many other keys the file has. sw8shop did not add them and changes none of them. `None`: this
        /// user cannot read the file, so `logins` can lack some too. Windows protects the one of administrators.
        others: Option<u32>,
    },
    /// Sentences for the user about a change that worked.
    Notes(Vec<String>),
    Done,
    Error(Error),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
}

impl Error {
    pub fn new(code: ErrorCode, message: impl std::fmt::Display) -> Error {
        Error { code, message: message.to_string() }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    UnsupportedProtocol,
    InvalidRequest,
    NotFound,
    /// Only for `ProjectOpen`: the folder has no sw8shop project.
    NoProject,
    /// The project is off, or it does not have this addon.
    NotEnabled,
    /// Something of the project may still run. The message has every reason.
    StillRunning,
    /// The agent cannot take a message now. Nothing was sent.
    NotReady,
    Timeout,
    /// The agent's CLI did not open its conversation.
    ConversationFailed,
    /// No matching session hook came in time. The terminal stays, without input, and a late hook
    /// opens it.
    Unconfirmed,
    /// Another client controls this terminal.
    Controlled,
    SpawnFailed,
    /// Only for `AddonRun`: the action started, but it did not succeed. A part of it can be done.
    ActionFailed,
    /// Only for `AddonRun`: the project uses another release than the caller
    /// expects, or the caller did not say which one. Nothing started.
    StaleRelease,
    /// The state is not the one that the caller saw. Nothing changed.
    Conflict,
    /// The terminal did not answer in time.
    NotAnswering,
    /// Only for `StartAtLogin`: the user has to allow it in the settings of the system first.
    Blocked,
    Internal,
    /// Only the CLI reports this: no daemon answers.
    NotRunning,
    /// Only the CLI reports this: a daemon already runs for this `Home`.
    AlreadyRunning,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

/// The updates of sw8shop on the computer of the daemon.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Update {
    /// That runs now.
    pub version: String,
    /// A newer release, from the last check of this daemon.
    pub available: Option<String>,
    /// The `OLDEST_PROTOCOL` of `available`, if its release tells it. A client that speaks only older ones
    /// cannot reach this computer after the install.
    pub protocol: Option<u32>,
    /// That check, in Unix seconds.
    pub checked: Option<u64>,
    /// The agents that an install of `available` would interrupt now, sorted by name.
    pub busy: Vec<BusyAgent>,
    /// An install with `CliWhen::Idle` waits for `busy`. A restart of the daemon forgets it.
    pub when_idle: bool,
    /// An install runs.
    pub running: bool,
    /// The automatic mode waits until no terminal is open here.
    pub waiting: bool,
    /// The last install ended with an error. `result` says which.
    pub failed: bool,
    /// The last line of the last install.
    pub result: Option<String>,
    pub auto: bool,
    /// See `own_build`. An update replaces it with the official sw8shop.
    #[serde(default)]
    pub own_build: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Daemon {
    pub protocol: u32,
    pub version: String,
    pub pid: u32,
    /// Goes up by one at each daemon start.
    pub generation: u64,
    /// The folder of new projects.
    pub projects: PathBuf,
    /// See `Notifications`.
    pub notifications: bool,
    /// See `Discovery`.
    #[serde(default = "yes")]
    pub discovery: bool,
    /// See `StartAtLogin`: what the system has now. `None`: this sw8shop cannot do it here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_at_login: Option<bool>,
    /// The project of the agent that asks, by `HelloFrom::terminal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_project: Option<ProjectId>,
}

/// Something that the user must learn also while they look elsewhere.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Notice {
    /// Grows, also over a restart of the daemon.
    pub id: u64,
    /// Unix seconds.
    pub at: u64,
    pub kind: NoticeKind,
    /// `None`: a person sent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<NoticeFrom>,
    pub text: String,
    /// The daemon's copy, on its computer. It goes when the daemon keeps newer ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<PathBuf>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    /// The agent asks the user something and cannot go on.
    Asks,
    /// The agent stopped at a limit of its provider.
    Limit,
    /// `Notify`.
    Message,
    /// A computer still has a full login here that an earlier version of sw8shop gave it, see `Logins`.
    Login,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

/// The agent of a notice, with the names of that moment.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct NoticeFrom {
    pub agent: AgentId,
    pub name: String,
    pub project: ProjectId,
    pub project_name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    pub root: PathBuf,
    pub state: ProjectState,
    /// Why its `project.json` cannot be read. Only the user can fix it, in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// By the id of the addon: what waits for the user in its panel. Only in `ProjectList`, and only while the
    /// project is on.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attention: BTreeMap<String, Attention>,
    /// Agents that a usage limit stopped go on by themselves after the reset. In `ProjectList` and the answer
    /// to `ProjectContinue`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continue_after_limit: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Folder {
    /// Without links.
    pub path: PathBuf,
    pub parent: Option<PathBuf>,
    /// The folder holds a sw8shop project, see `ProjectOpen`.
    pub project: bool,
    /// By name, hidden ones too. A name that is not UTF-8 is left out. Nothing looks into them.
    pub entries: Vec<FolderEntry>,
    /// The folder has more than `MOST_ENTRIES`, and these are the first.
    pub truncated: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FolderEntry {
    pub name: String,
    /// A folder, also through a link. Otherwise a file.
    pub folder: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProjectState {
    On,
    /// Nothing of it runs and nothing can start.
    Off,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Planner {
    pub provider: String,
    pub name: String,
    /// Why it cannot work now, for the user.
    pub problem: Option<String>,
    /// The page of the addon for this computer can solve it, see `AddonSetupOpen`.
    pub setup: bool,
    /// Without a choice, the CLI uses the user's own default.
    pub models: Vec<Model>,
    /// What the CLI's default model takes.
    pub efforts: Vec<Choice>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DraftInfo {
    pub draft: DraftId,
    pub title: String,
    /// Unix seconds.
    pub updated: u64,
    pub state: DraftState,
    /// Its setup agent. `AgentStart` turns the draft on, `AgentStop` off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentId>,
    pub proposal: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DraftState {
    /// Its setup agent runs: the draft is on. Only the user turns it off.
    Running,
    Idle,
    Created,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

/// A new project that its setup agent and the user talk about in the agent's own terminal.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Draft {
    pub draft: DraftId,
    /// The name that the user gave it, here or in the proposal, else the one of the setup agent, else
    /// "New project". See `DraftTitle`.
    pub title: String,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Of the message box.
    pub unsent: String,
    /// The setup agent, in a project that no list shows. `None` once the project is created.
    pub agent: Option<Agent>,
    pub state: DraftState,
    /// The saved version, which `DraftCreate` creates.
    pub proposal: Option<Proposal>,
    /// A newer proposal of the setup agent. It replaces the user's saved version only by
    /// `DraftSuggestion`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<Proposal>,
    pub project: Option<Project>,
    /// The agent that leads the created project.
    pub lead: Option<AgentId>,
    /// Unix seconds.
    pub updated: u64,
}

/// From the setup agent or the user. It is only for showing until the user approves it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Proposal {
    /// Another one for each version.
    pub revision: Uuid,
    /// The user saved this version, by an edit or by accepting it as a suggestion. A proposal of the
    /// setup agent replaces it only by `DraftSuggestion`.
    #[serde(default)]
    pub edited: bool,
    pub name: String,
    /// The folder of the project on its computer.
    pub root: PathBuf,
    /// The user's own folder, which was there before. Otherwise `DraftCreate` makes a new one.
    #[serde(default)]
    pub existing: bool,
    /// All that `DraftCreate` adds in `root`.
    pub creates: Vec<String>,
    /// The files there that `DraftCreate` adds text to. What they have stays, and no other file changes.
    #[serde(default)]
    pub changes: Vec<String>,
    pub folders: Vec<String>,
    /// The first one leads.
    pub agents: Vec<ProposedAgent>,
    pub addons: Vec<ProposedAddon>,
    /// How the team works together. Can be empty, like `rules`.
    pub workflow: String,
    pub rules: Vec<String>,
    /// A draft of the lead's first message. Nobody sends it but the user.
    pub first_task: String,
    /// The request of the user, in short.
    pub summary: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ProposedAgent {
    pub name: String,
    /// The id of the addon that runs it.
    pub provider: String,
    /// In short, for the user and the team.
    pub owns: String,
    /// `None`: the CLI's own default on that computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Settings of its provider on this computer. Show them: the user approves them too.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
    /// It continues a copy of this one, as it was when it was proposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<Conversation>,
}

/// Those of one addon, newest first.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ProviderConversations {
    pub provider: String,
    /// Of the addon.
    pub name: String,
    pub conversations: Vec<Conversation>,
    /// Why they cannot be listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

impl Proposal {
    /// To edit it, or to give it to the setup agent.
    pub fn text(&self) -> ProposalText {
        let agents = self.agents.iter().map(|a| TeamAgent {
            name: a.name.clone(),
            owns: a.owns.clone(),
            provider: Some(a.provider.clone()),
            model: a.model.clone(),
            effort: a.effort.clone(),
            options: a.options.clone(),
            conversation: a.conversation.as_ref().map(|c| c.id.clone()),
        });
        let addons = self.addons.iter().map(|a| AddonReason { id: a.id.clone(), reason: a.reason.clone() });
        ProposalText {
            name: self.name.clone(),
            folder: match self.existing {
                true => self.root.to_string_lossy().into_owned(),
                false => self.root.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            },
            folders: self.folders.clone(),
            agents: agents.collect(),
            addons: addons.collect(),
            workflow: self.workflow.clone(),
            rules: self.rules.clone(),
            first_task: self.first_task.clone(),
            summary: self.summary.clone(),
        }
    }
}

/// What the setup agent proposes and the user edits. An unknown field is refused by its name. A missing
/// one is empty, so that the daemon names it with every other problem.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ProposalText {
    pub name: String,
    /// The name of the new folder in the default one, or the absolute path of one that exists.
    pub folder: String,
    pub folders: Vec<String>,
    /// The first one leads.
    pub agents: Vec<TeamAgent>,
    pub addons: Vec<AddonReason>,
    pub workflow: String,
    pub rules: Vec<String>,
    pub first_task: String,
    pub summary: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct TeamAgent {
    pub name: String,
    pub owns: String,
    /// `None`: that of the setup agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// `None`: the CLI's own default, not that of the setup agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
    /// The id of one of the `Conversations` of the existing folder, which the agent continues.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AddonReason {
    pub id: String,
    pub reason: String,
}

/// It is installed on that computer.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ProposedAddon {
    pub id: String,
    pub name: String,
    pub reason: String,
    /// An agent needs it.
    pub required: bool,
}

/// An installed addon, as the manifest of one release describes it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AddonPackage {
    pub id: String,
    pub name: String,
    pub version: String,
    pub actions: Vec<AddonAction>,
    /// The SHA-256 of the content, see `AddonRelease`.
    pub release: String,
    /// Of `release`.
    pub publisher: Publisher,
    /// All that are installed, newest first.
    pub releases: Vec<AddonRelease>,
    /// It can be the provider of agents.
    pub agents: bool,
    /// It can propose projects, see `Planners`.
    pub plans: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The title of its page for this computer, see `AddonSetupOpen`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
    /// The title of its panel, if that also works for this computer without a project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<String>,
    /// It was official, and this sw8shop has no official addon of this id. It goes on working.
    #[serde(default)]
    pub withdrawn: bool,
}

/// See `Request::AddonUse`. An agent is named PROJECT/AGENT.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct AddonUse {
    /// Its agents that run now, and so would stop.
    pub agents: Vec<String>,
    /// The projects that have it, also those that are off.
    pub projects: Vec<String>,
    /// The agents in a call that would end.
    pub calls: Vec<String>,
    /// Its agents, also those that do not run.
    pub has_agents: bool,
    /// The bytes of its releases.
    pub releases: u64,
    /// The bytes of what it keeps on this computer for all projects, for example its models.
    pub data: u64,
}

/// The page of an addon for this computer, for example for a login. It belongs to no project.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AddonSetup {
    pub session: Uuid,
    pub addon: String,
    pub title: String,
    /// The content that runs, see `AddonRelease`.
    pub release: String,
    /// `None`: the addon has not said anything yet.
    pub state: Option<SetupState>,
    /// Why nothing more comes. The last state stays.
    pub ended: Option<String>,
}

/// The signed list of official addons names the content of each official release. A package cannot say
/// it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Publisher {
    Official,
    #[default]
    ThirdParty,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AddonSelection {
    pub id: String,
    /// The newest release here, which every project uses, and its content.
    pub version: Option<String>,
    pub release: Option<String>,
    /// The title of the panel of that release. Nothing of its code is read for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    /// What that release offers the agents of the project: the actions for them, and its guide.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<AddonAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guide: Option<String>,
    /// Why there is no such release. The project never gets another one instead.
    pub problem: Option<String>,
    /// This computer has no release of the addon. `AddonInstall` solves it, and the project keeps the addon
    /// until then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
}

/// What the user must know before an addon that is not from sw8shop is installed. The package gives itself
/// the name and the version.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AddonForeign {
    pub id: String,
    pub name: String,
    pub version: String,
    pub folder: PathBuf,
    /// The installed addon with this id, whose place it takes in every project: `Notes 0.1.15`, or
    /// `the official Notes 0.1.15`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    pub digest: String,
}

/// On one computer a version of an addon always has the same content.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AddonRelease {
    pub version: String,
    pub release: String,
    pub publisher: Publisher,
}

/// The newest stable release of an official addon in the signed list.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct OfficialAddon {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub version: String,
    /// It can propose projects, see `Planners`.
    pub plans: bool,
}

/// Its command stays with the daemon.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AddonAction {
    pub id: String,
    pub title: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AddonUi {
    pub title: String,
    /// JavaScript, for the client to run.
    pub source: String,
    pub version: String,
    pub release: String,
    /// The ids of its slow actions. Such a run ends when its connection closes, so a client that closes the
    /// panel closes it and waits for nothing.
    #[serde(default)]
    pub slow: Vec<String>,
}

/// Of an action that succeeded.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AddonOutput {
    pub stdout: String,
}

/// See `Agent::auto_compact_waits`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitWaits {
    /// `None`: the CLI's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
}

/// See `Agent::limit`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtLimit {
    /// Seconds since 1970, if the CLI tells it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets: Option<u64>,
    /// sw8shop continues it at `resets`, see `Project::continue_after_limit`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub goes_on: bool,
}

/// One item of an agent's conversation that has the text of `Request::AgentSearch`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub agent: AgentId,
    pub item: String,
    /// As `ChatItem::kind`.
    pub kind: String,
    pub at: u64,
    /// The text around the match, in one line.
    pub text: String,
}

/// An agent whose conversation could not be searched.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SearchProblem {
    pub agent: AgentId,
    pub text: String,
}

/// A persistent agent. It has at most one live terminal.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Agent {
    pub id: AgentId,
    pub project: ProjectId,
    /// Unique in its project among the agents that are not archived.
    pub name: String,
    /// See `Request::AgentArchive`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// See `Request::AgentFavorite`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub favorite: bool,
    pub provider: String,
    /// `None`: the CLI's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The tokens at which its CLI compacts by itself, see `ChatSet`. `None`: the CLI's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<u64>,
    /// A new limit that its CLI does not have yet, and `auto_compact` is the one that works until then. It
    /// takes it when it is idle, or at its next start in a terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_waits: Option<LimitWaits>,
    /// Its addon can compact, see `AgentCompact`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacts: bool,
    /// `AgentCompact` takes instructions for this one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacts_text: bool,
    /// `ChatInterrupt` can send the waiting messages now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sends_now: bool,
    /// Its provider stopped it at a limit, and no turn has started since. Until `resets` its status is
    /// `limit`. After that its work is still cut off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<AtLimit>,
    /// Its addon can copy its conversation, see `AgentClone`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clones: bool,
    /// Its addon takes an `auto_compact` limit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_compacts: bool,
    /// What its chat tells about its conversation. `None`: it does not run or tells nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Context>,
    /// A `compact` or `clear` that waits for the end of its turn, or runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<String>,
    /// It runs now, its wait for the turn is over.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_runs: bool,
    /// Where its CLI starts, relative to its project's folder, with `/` between the parts. `None`: the
    /// project's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// What the user allowed for it on this computer: the addon's own, and `permission`, the permission
    /// level of `ChatSet`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
    /// Its addon has a chat, see `ChatRead`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chat: bool,
    /// The user can call it, see `CallStart`: a sentence about where the sound goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<String>,
    /// The addon whose page for this computer first gets what a call needs, see `AddonSetupOpen`. Also
    /// until that addon said that it has all. `None`: a call can start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls_need: Option<String>,
    /// It runs in its terminal, see `AgentTake`, and its CLI has no chat beside that: no chat and no call until
    /// `AgentRelease`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub taken: bool,
    /// The call that is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<Uuid>,
    pub state: AgentState,
    pub terminal: Option<TerminalId>,
    /// The provider's own id of the current conversation.
    pub native_session: Option<String>,
    /// What its CLI says. `None`: it does not run or says nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ProgramStatus>,
    /// How often it began to work since its start.
    pub turns: u64,
    /// A question that its CLI asks before the conversation opens. Only single keys reach it until
    /// then: Enter, Escape, Tab, arrows, digits, y and n.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
    /// What else its provider shows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<Signal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub controls: Vec<Control>,
    /// Why it does not run in a project that is on: its last start failed, or its CLI ended too soon
    /// to start it again. A good start clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// The last start failed because its stored conversation is not on this computer. `AgentStart`
    /// with `new` starts it in a new one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
    /// What its CLI asks now, in the order it asked. They hold conversation text: never log them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<Question>,
    /// It runs another release of its addon than its project selects now, for example after an addon
    /// update: the version that it takes at its next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_version: Option<String>,
    /// Its project or it got another name since its CLI started: the names that this CLI has, as
    /// `PROJECT/AGENT`. It takes the new ones at its next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_as: Option<String>,
    /// Its folder changed since its CLI started: where this CLI runs, in the form of `folder`, and `.` for
    /// the project's folder. It moves at its next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_in: Option<String>,
}

impl Agent {
    /// One that does not run, with the defaults of its CLI.
    pub fn stopped(id: AgentId, project: ProjectId, name: String, provider: String) -> Agent {
        Agent {
            id,
            project,
            name,
            archived: false,
            favorite: false,
            provider,
            model: None,
            effort: None,
            auto_compact: None,
            auto_compact_waits: None,
            compacts: false,
            compacts_text: false,
            sends_now: false,
            limit: None,
            auto_compacts: false,
            clones: false,
            context: None,
            pending: None,
            pending_runs: false,
            folder: None,
            options: BTreeMap::new(),
            chat: false,
            calls: None,
            calls_need: None,
            taken: false,
            call: None,
            state: AgentState::Stopped,
            terminal: None,
            native_session: None,
            status: None,
            turns: 0,
            setup: None,
            signals: vec![],
            controls: vec![],
            problem: None,
            missing: false,
            questions: vec![],
            next_version: None,
            runs_as: None,
            runs_in: None,
        }
    }

    /// It in a command that we suggest. A shell can read more than a plain word in the name, which a
    /// project from elsewhere brings, so then it is the id.
    pub fn word(&self) -> String {
        let plain = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
        match self.name.starts_with('-') || !self.name.chars().all(plain) {
            true => self.id.to_string(),
            false => self.name.clone(),
        }
    }
}

/// Where a reader of a chat is: `Chat::chat` and `Chat::revision` of its last answer.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct ChatMark {
    pub chat: Uuid,
    pub revision: u64,
}

/// What the chat of an agent shows now.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Chat {
    /// Of this run of the chat. For another one, the client reads again without `after`.
    pub chat: Uuid,
    pub revision: u64,
    /// Oldest first: those that changed after the mark, each one whole, or without a mark the newest.
    /// A client replaces an item by its id.
    pub items: Vec<ChatItem>,
    /// Earlier items than the first of a read without a mark, see `ChatHistory`.
    pub more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ChatStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<ChatSettings>,
    /// `None`: the provider does not say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<PlanLimit>,
    /// Why it does not go on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<ChatProblem>,
    /// A change of it ends the wait of a read too.
    #[serde(default)]
    pub message_box: MessageBox,
    /// A clear began this conversation: the one that it left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared: Option<Cleared>,
}

/// The usage of one account at a provider.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AccountUsage {
    /// The addon.
    pub provider: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Empty: not known.
    pub windows: Vec<UsageWindow>,
    /// Unix seconds, when the chat of an agent told it. `None`: not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

/// A clear of an agent's conversation.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Cleared {
    /// The conversation that it left, for `Request::AgentClear::back`.
    pub session: String,
    /// The agent that cleared it. `None`: the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// The tokens of its context then. `None`: not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
}

/// How long a call goes on while the client and the daemon have no connection. Then the daemon ends it, and
/// the client closes its sound and microphone.
pub const CALL_ALONE: Duration = Duration::from_secs(60);

/// See `CallRead`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CallNow {
    /// The `after` of the next read.
    pub mark: u64,
    pub call: Call,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<PlanLimit>,
    /// With its status and its open questions.
    pub agent: Agent,
}

/// Of one copy into a message box: it must not fill the disk of the computer.
pub const MOST_COPIED: u64 = 2 << 30;

/// A file of a message that is not sent yet.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BoxFile {
    pub id: Uuid,
    pub name: String,
    /// `None`: a folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// On the daemon's computer.
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub folder: bool,
    pub state: FileState,
    /// Bytes, while it copies.
    #[serde(default)]
    pub copied: u64,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FileState {
    Copying,
    Ready,
    /// It stays until `FileRemove`, or `FileCopy` with its id.
    Failed,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

/// What the user has not sent to the agent.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct MessageBox {
    pub text: String,
    /// Goes up with each change of the text. A dictated text only adds at the end, so a client whose user
    /// types takes what is new after the text that it knew.
    pub revision: u64,
    /// Those without a text yet, in the order they came.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recordings: Vec<Recording>,
    /// In the order they came. They do not change `revision`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<BoxFile>,
    /// `None`: no addon of the project can turn speech into text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dictation: Option<Dictation>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Recording {
    pub id: Uuid,
    /// Unix seconds, when it began.
    pub at: u64,
    /// Its length.
    pub seconds: u32,
    pub state: RecordingState,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecordingState {
    Waiting,
    Working,
    /// It stays until `DictateRetry` or `DictateDiscard`, as a silent one does.
    Failed,
    /// Nobody spoke in it.
    Silent,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

/// A question of an agent's CLI, which the terminal and `AgentAnswer` can answer. The CLI decides which
/// answer comes first. It ends when the CLI says so, or with the terminal.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Question {
    /// One line, never used again in the same terminal.
    pub id: String,
    /// One line.
    pub header: String,
    #[serde(default)]
    pub text: String,
    /// An https address that the user must open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Each needs one answer.
    pub parts: Vec<QuestionPart>,
    /// `false`: only the terminal can answer it.
    #[serde(default = "yes")]
    pub answerable: bool,
}

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct QuestionPart {
    pub id: String,
    #[serde(default)]
    pub text: String,
    /// The text answer is like a password: hide it, keep it nowhere.
    #[serde(default)]
    pub secret: bool,
    /// A text answer fits.
    #[serde(default)]
    pub other: bool,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct QuestionOption {
    pub id: String,
    /// One line.
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// Only for showing. Nobody but the provider knows what it means.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Signal {
    pub id: String,
    pub label: String,
    pub text: String,
    pub tone: Tone,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch: Option<Switch>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CliWhen {
    /// Also stops agents that work.
    Now,
    /// Restarts each agent once a restart loses nothing of it.
    Idle,
}

/// The CLI of a provider on this computer, see `Clis`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Cli {
    /// The id of its addon.
    pub provider: String,
    /// For the user, such as "Claude".
    pub title: String,
    /// `None`: not known.
    pub installed: Option<String>,
    /// `None`: not known, for example because the user turned such questions to the network off.
    pub newest: Option<String>,
    /// sw8shop cannot update this install: what the user runs.
    pub command: Option<String>,
    /// A sentence about the user's own sessions outside sw8shop that the update touches.
    pub outside: Option<String>,
    /// `newest` is newer than `installed`, or `old` is not empty.
    pub outdated: bool,
    /// The running agents with an older version than `installed`.
    pub old: Vec<OldAgent>,
    /// `None`: nothing happens.
    pub state: Option<CliState>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct OldAgent {
    pub agent: AgentId,
    /// `PROJECT/AGENT`.
    pub name: String,
    pub version: String,
}

/// An agent that would lose something in a restart now.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BusyAgent {
    pub agent: AgentId,
    /// `PROJECT/AGENT`.
    pub name: String,
    /// For the user, such as "it works or shows a dialog".
    pub why: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CliState {
    Waiting {
        busy: Vec<BusyAgent>,
    },
    Running {
        /// Such as "Downloading" or "Restarting agents".
        step: Option<String>,
    },
    /// It stays until `CliCancel` or the next try. The old version still works.
    Failed {
        problem: String,
    },
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Provider {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Peer {
    /// The `local_id` of its instance.
    pub id: Uuid,
    pub name: String,
}

/// A computer on the user's Tailscale network, see `Devices`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Device {
    /// For the user, as Tailscale shows it.
    pub name: String,
    /// Where `ssh` finds it, for `MachineConnect` as it is or after `user@`.
    pub address: String,
    /// `macos` or `windows`.
    pub os: String,
    pub online: bool,
    /// The index has it as a `remote_sw8shop`, so there is nothing to connect.
    pub known: bool,
    /// Which machine of the index it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
    /// The local network shows the same computer: its id in `Peers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<Uuid>,
}

/// A machine in the index of a computer.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    /// Of a `remote_sw8shop`: the id of its instance.
    pub id: Uuid,
    /// Where the user connects with `ssh`.
    pub ssh: String,
    /// Only from the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What the computer calls itself, see `MachineReach`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub called: Option<String>,
    /// Where it may be besides `ssh`, for the same user, port and host key, see `MachineReach`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
    pub kind: MachineKind,
}

impl Machine {
    /// For the user.
    pub fn shown(&self) -> &str {
        self.name.as_ref().or(self.called.as_ref()).unwrap_or(&self.ssh)
    }
}

/// Each host is one more try at every connection.
pub const MOST_HOSTS: usize = 8;

/// Whether this can be a host name or an IP address. Another computer gives it, and it goes into an ssh command
/// and a key file.
pub fn is_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with('-')
        && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:".contains(c))
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MachineKind {
    /// A computer that runs sw8shop, which the user connected from a window.
    RemoteSw8shop,
    /// A computer that only `ssh` reaches.
    SshHost,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

/// One line of sw8shop in `authorized_keys`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Login {
    /// The public key, without its type.
    pub key: String,
    /// Empty when the line of a computer has none.
    pub name: String,
    /// The instance of a computer. `None`: a phone.
    pub machine: Option<Uuid>,
    /// A full SSH login. Otherwise the key opens only sw8shop.
    pub full: bool,
    /// In seconds since 1970, if the line has it.
    pub since: Option<u64>,
}

/// See `MachineConnect`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Connect {
    Done { machine: Machine },
    Missing(Missing),
}

/// Why ssh does not lead to the sw8shop of a computer, and what the user can do. Shown as it is.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub what: Lacks,
    pub sentence: String,
    pub steps: Vec<Step>,
    /// What ssh said.
    pub words: String,
    /// The page of the guide.
    pub help: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Lacks {
    /// Nobody is at that address, or no SSH server.
    NoAnswer,
    /// The user's ssh does not know that computer yet.
    HostKey,
    /// It has another key than before: a warning, and no step on the way.
    HostKeyChanged,
    /// No key of the user logs in there without a question.
    Login,
    /// The login works, and there is no sw8shop.
    NotInstalled,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// Only when the other computer has this system. `None`: always.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<System>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum System {
    Macos,
    Windows,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Text {
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// No process.
    Stopped,
    /// The CLI runs, but nothing has confirmed its conversation yet. Input is refused, except for
    /// the keys of a setup step.
    Starting,
    Running,
    Stopping,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Terminal {
    pub id: TerminalId,
    pub project: ProjectId,
    pub argv: Vec<String>,
    pub size: Size,
    pub child_pid: u32,
    pub status: Option<ProgramStatus>,
    pub controlled: bool,
    pub observers: u32,
}

/// Daemon -> client JSON on an attached connection, in order with the
/// `Snapshot`, `Resync` and `Bytes` frames. The first frame is a `Snapshot`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Later bytes are laid out for this size.
    Resized {
        size: Size,
    },
    Status {
        status: Option<ProgramStatus>,
    },
    /// Someone took control. This client is now an observer.
    ControlLost,
    /// One input or resize of this client was dropped and never comes later.
    Rejected {
        reason: Rejection,
        /// The first one of a burst. A `Resync` follows, so the client can draw a notice over the
        /// screen then. Without this nobody repaints what it covers.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        repaint: bool,
    },
    Exited {
        exit: Exit,
    },
    /// The only answer to the `Submit` with this `seq`.
    Submitted {
        seq: u64,
        /// `None`: the text is in the queue of the terminal for the program. Nobody knows yet if the
        /// program read it. Otherwise nothing of the text was sent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<Rejection>,
    },
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

/// Why the daemon dropped one input or resize.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Rejection {
    NotController,
    /// The agent's conversation is not verified now.
    Unconfirmed,
    /// The agent stops.
    Stopping,
    /// The daemon could not store that the agent gets input.
    NotRecorded,
    /// Only for `Submit`: more than `MOST_SUBMITTED`.
    TooLarge,
    /// Only for `Submit`: the program does not read, and the terminal keeps no more input for it.
    NotReading,
    /// Only for `Submit`: the program is gone.
    Ended,
    /// Only for `Submit` and `AgentPrompt`: the program shows a dialog or works, and this must not
    /// answer it.
    Blocked,
    /// Of a newer version.
    #[serde(other)]
    Unknown,
}

/// Client -> daemon JSON on an attached connection. Input is a `Bytes` frame.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Resize {
        size: Size,
    },
    /// Input like a `Bytes` frame, but with an answer. Only after `Attached`. Without an answer it is
    /// unknown if the text was sent, and nobody sends it again by itself.
    Submit {
        /// The client chooses it. The daemon only sends it back.
        seq: u64,
        /// Exactly what the program gets, with paste marks and Enter.
        text: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_of_a_newer_version_breaks_nothing() {
        let state = |json| serde_json::from_str::<AgentState>(json).unwrap();
        assert_eq!(
            (state(r#""running""#), state(r#""dreaming""#)),
            (AgentState::Running, AgentState::Unknown)
        );
        let cli: CliState = serde_json::from_str(r#"{"state":"paused","by":"amy"}"#).unwrap();
        assert_eq!(cli, CliState::Unknown);
        let refused = serde_json::from_str::<Request>(r#"{"method":"dream"}"#).unwrap_err();
        assert_eq!(not_understood(refused).code, ErrorCode::UnsupportedProtocol);
    }

    /// The JSON shape is public: `--json` prints it and other languages parse it.
    #[test]
    fn json_shape() {
        let attach = Request::Attach {
            terminal: TerminalId::nil(),
            mode: AttachMode::Observe,
            size: Size { cols: 80, rows: 24 },
        };
        assert_eq!(
            serde_json::to_string(&attach).unwrap(),
            r#"{"method":"attach","terminal":"00000000-0000-0000-0000-000000000000","mode":"observe","size":{"cols":80,"rows":24}}"#
        );
        let err = Reply::Error(Error { code: ErrorCode::Controlled, message: "busy".into() });
        assert_eq!(
            serde_json::to_string(&err).unwrap(),
            r#"{"error":{"code":"controlled","message":"busy"}}"#
        );
        assert_eq!(serde_json::to_string(&Reply::Done).unwrap(), r#""done""#);
    }

    #[test]
    fn a_rejection_names_its_reason() {
        for (reason, code) in [
            (Rejection::NotController, "not_controller"),
            (Rejection::Unconfirmed, "unconfirmed"),
            (Rejection::Stopping, "stopping"),
            (Rejection::NotRecorded, "not_recorded"),
        ] {
            let event = Event::Rejected { reason, repaint: false };
            let json = serde_json::to_string(&event).unwrap();
            assert_eq!(json, format!(r#"{{"event":"rejected","reason":"{code}"}}"#));
            assert_eq!(serde_json::from_str::<Event>(&json).unwrap(), event);
        }
        let first = Event::Rejected { reason: Rejection::Stopping, repaint: true };
        let json = serde_json::to_string(&first).unwrap();
        assert_eq!(json, r#"{"event":"rejected","reason":"stopping","repaint":true}"#);
        assert_eq!(serde_json::from_str::<Event>(&json).unwrap(), first);
    }

    #[test]
    fn a_submission_and_its_answer() {
        let action = r#"{"action":"submit","seq":1,"text":"hi\r"}"#;
        assert_eq!(serde_json::to_string(&Action::Submit { seq: 1, text: "hi\r".into() }).unwrap(), action);
        for (refused, json) in [
            (None, r#"{"event":"submitted","seq":1}"#),
            (Some(Rejection::TooLarge), r#"{"event":"submitted","seq":1,"refused":"too_large"}"#),
        ] {
            let event = Event::Submitted { seq: 1, refused };
            assert_eq!(serde_json::to_string(&event).unwrap(), json);
            assert_eq!(serde_json::from_str::<Event>(json).unwrap(), event);
        }
    }
}
