//! The client of the window and the phone: the projects of all computers, and the open section of one.
//! It draws `page()` through a `Surface` of the platform, and its loop runs where the platform sends
//! its events.
//!
//! The host page and the panel are two separate views. A platform can give every frame of a view the
//! same IPC channel, so addon code in a frame of the host page could send host commands.

pub mod call;
mod computer;
mod daemon;
mod devices;
mod download;
mod draft;
mod files;
mod notices;
mod part;
mod recording;
mod saved;
mod session;
mod sheet;
mod sound;

use base64::{Engine, engine::general_purpose::STANDARD};
pub use call::{SystemCall, Told};
use computer::{Computer, ComputerId, Remote, State, Tab};
use daemon::Connect;
use draft::{Create, Open};
pub use notices::SystemNotice;
use notices::{Item, Notices};
use recording::Recording;
use saved::Entry;
use serde::Deserialize;
use serde_json::{Value, json};
use session::{Control, Key, Session};
use sheet::{News, Sheet};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use sw8_peer::{Link, LinkState, SshTarget};
use sw8_protocol::{
    AgentId, Home, ProjectId, Size, TerminalId,
    client::{
        self, AddonUi, AddonUse, AgentState, Answer, AttachMode, ChatMark, CliWhen, Device, DraftState,
        MachineKind, Notice, NoticeFrom, NoticeKind, OfficialAddon, Peer, Planner, ProjectState, Proposal,
        Reply, Request, SetupAnswer,
    },
};
use uuid::Uuid;

/// Nothing loads from the network. Only the panel's own origin serves its files: `addon://panel/`, or
/// `http://addon.panel/` where wry serves it so, on Windows.
pub const PANEL_POLICY: &str = "default-src 'none'; script-src 'self' addon:; style-src 'unsafe-inline'; \
                            img-src 'self' addon: data: blob:; media-src 'self' addon:; frame-src 'self' addon:; \
                            font-src data:; form-action 'none'; base-uri 'none'";
/// It has the tokens of the window, so a panel can look like it: the sheet, the text and the typeface
/// by itself, and every `var(--…)` of `tokens.css` in the addon's own styles.
const PANEL_PAGE: &str = concat!(
    "<!doctype html><meta charset=utf-8><meta name=color-scheme content=light><style>",
    include_str!("../../../app/ui/tokens.css"),
    "html{background:var(--sheet);color:var(--text);font:var(--size-body)/1.4 var(--ui)}</style>",
    "<body style='margin:0'><div id=root></div>",
    "<script src=main.js></script><script src=markdown.js></script><script src=boot.js></script>"
);

const NOT_SENT: &str = "Not sent, no connection.";
#[cfg(target_os = "macos")]
const MICROPHONE_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";
#[cfg(target_os = "ios")]
const MICROPHONE_SETTINGS: &str = "app-settings:";
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
const MICROPHONE_SETTINGS: &str = "ms-settings:privacy-microphone";
/// With this file in its home, a phone shows no notices.
const NOTICES_OFF: &str = "notifications-off";
/// The addon that shows the files that a chat names.
const FILES: &str = "files";
/// Between two tries after a connection broke.
const REATTACH: Duration = Duration::from_secs(2);
/// Before the page has said what fits into its terminal.
const FIRST_SIZE: Size = Size { cols: 100, rows: 30 };

/// The actions of a panel that run at the same time. Each one is a thread and a connection here and
/// a program of the addon on the project's computer, so a loop in an addon must not fill either.
/// `boot.js` holds back what is over it.
const MOST_ACTIONS: usize = 6;
/// The parts of files that are read for a panel at the same time, for the same reason. A page with
/// many pictures asks for all of them at once, and the others wait here.
const MOST_PARTS: usize = 4;
const NOT_CONNECTED: &str = "This computer is not connected. Nothing was sent.";
const UNEXPECTED: &str = "The daemon gave an answer of another kind.";

/// Names one attached terminal. What the user typed for an earlier one never reaches this one.
type SessionId = u64;

/// Names one panel instance. A new instance never gets the results of an earlier one.
pub type PanelId = u64;
pub use devices::Found;
pub use part::Part;
/// Gives the web view its answer. Once, on any thread.
pub type PartDone = Box<dyn FnOnce(Part) + Send>;

pub enum Event {
    Host(Command),
    /// From the platform that has the sound of a call.
    Call {
        id: Uuid,
        told: Told,
    },
    /// The user calls again from the system's list of calls. `id`: the call that the system shows already.
    CallAgain {
        id: Uuid,
        computer: ComputerId,
        agent: AgentId,
    },
    CallUnreached(Uuid),
    CallAnswered {
        open: call::Former,
        attempt: u64,
        result: Result<String, call::Trouble>,
    },
    CallNow {
        id: Uuid,
        result: Result<Box<client::CallNow>, call::Trouble>,
    },
    CallRetry {
        id: Uuid,
        attempt: u64,
    },
    CallAlone {
        id: Uuid,
        since: Instant,
    },
    /// The daemon knows that a call is over, or cannot be asked.
    CallLeft,
    /// The daemon of this computer runs, or it could not start.
    Started(Result<(), String>),
    Changed {
        computer: ComputerId,
        epoch: u64,
        project: ProjectId,
        /// See `Computer::change`.
        what: Option<String>,
        /// Open the terminal of the answer.
        show: bool,
        result: Result<Reply, String>,
    },
    /// What can plan a project on this computer.
    Providers {
        computer: ComputerId,
        result: Result<Reply, String>,
    },
    /// For the open draft with this id. `Deleted` also for one that the window closed.
    Draft {
        id: Uuid,
        news: draft::News,
    },
    /// Files are over the window, or not any more.
    Dragging(bool),
    /// Files of this computer, dropped on the window.
    Dropped(Vec<PathBuf>),
    /// A draft of the list is deleted, or it could not be.
    DraftDeleted(Result<Reply, String>),
    /// The signed list of official addons of that computer.
    Official {
        computer: ComputerId,
        result: Result<Reply, String>,
    },
    Downloaded {
        computer: ComputerId,
        addon: String,
        result: Result<Reply, String>,
    },
    /// The answer to a check, an install or the automatic switch of that computer.
    Updated {
        computer: ComputerId,
        result: Result<Reply, String>,
    },
    /// For the page of an addon with this number.
    Sheet {
        id: u64,
        news: News,
    },
    /// The page of an addon is closed, so its problem can be solved.
    SheetClosed(ComputerId),
    Opened {
        computer: ComputerId,
        result: Result<Reply, String>,
    },
    /// One of `Command::AgentsRun` ended. `name`: as the page shows it.
    Ran {
        computer: ComputerId,
        name: String,
        result: Result<Reply, String>,
    },
    /// What the page asked for with this number, for its function.
    Listed {
        function: &'static str,
        seq: u64,
        result: Result<Reply, String>,
    },
    /// What the connected computers found on Tailscale.
    Devices {
        number: u64,
        computer: ComputerId,
        answer: devices::Answer,
    },
    /// Each with the copy of its picture. `waited`: no client had taken them.
    Notices {
        computer: ComputerId,
        epoch: u64,
        waited: bool,
        notices: Vec<(Notice, Option<PathBuf>)>,
    },
    NoticesAllowed(bool),
    /// The daemon has the recording, or why not.
    Recorded {
        id: Uuid,
        result: Result<(), String>,
    },
    /// The user clicked this one of the system.
    NoticeOpened(u64),
    /// The answer for the function of the page that the form waits in.
    Form {
        computer: ComputerId,
        function: &'static str,
        result: Result<Reply, String>,
    },
    /// The list of remote sw8shops got this one, or lost it with `None`, see `Client::keep`. The
    /// sentences say what stays on a computer that the list lost.
    Kept {
        id: Uuid,
        target: Option<SshTarget>,
        result: Result<Vec<String>, String>,
    },
    /// The answer of a computer to `LoginLeave`, before it goes out of the list.
    LoginLeft {
        id: Uuid,
        result: Result<(), String>,
    },
    /// The answer of the remote sw8shop to `Reach`, or of the index to `MachineReach`.
    Reached {
        id: Uuid,
        result: Result<Reply, String>,
    },
    /// The answer of another computer to `Devices`, see `Client::seek`.
    Sought {
        id: Uuid,
        result: Result<Reply, String>,
    },
    /// Of the link with this number, see `Client::last_epoch`.
    Link {
        epoch: u64,
        state: LinkState,
    },
    /// The terminal of this session has something new.
    Screen(SessionId),
    /// The page has drawn what it got.
    Painted(SessionId),
    /// Try this terminal again if its connection is still broken.
    Reattach(SessionId),
    State {
        computer: ComputerId,
        epoch: u64,
        result: Result<State, String>,
    },
    Ui {
        computer: ComputerId,
        project: Option<ProjectId>,
        addon: String,
        ui: Result<Reply, String>,
    },
    AddonUse {
        computer: ComputerId,
        addon: String,
        result: Result<Reply, String>,
    },
    Uninstalled {
        computer: ComputerId,
        addon: String,
        result: Result<Reply, String>,
    },
    PanelMessage {
        panel: PanelId,
        body: String,
    },
    /// The web view of a panel asks for a URL of `partUrl`: the path of the URL and its Range header.
    PanelPart {
        panel: PanelId,
        path: String,
        range: Option<String>,
        done: PartDone,
    },
    /// The next piece of a file that only the page has.
    FileMore(Uuid),
    FileCopied(files::Copied),
    /// VS Code took the path, or why not. With the call of the panel that asked.
    Edited {
        from: Option<(PanelId, u64)>,
        result: Result<(), String>,
    },
    /// The file that a panel shows large.
    Picture {
        id: Uuid,
        part: Part,
    },
    PartRead {
        panel: PanelId,
        part: Part,
        done: PartDone,
    },
    /// How much of a download is on this computer.
    Saving {
        id: Uuid,
        percent: u8,
    },
    Saved {
        id: Uuid,
        /// The new file or folder.
        result: Result<PathBuf, String>,
    },
    AgentAnswered {
        computer: ComputerId,
        agent: Uuid,
        terminal: Option<TerminalId>,
        question: String,
        result: Result<Result<Reply, client::Error>, String>,
    },
    ActionDone {
        panel: PanelId,
        call: u64,
        result: Result<Reply, String>,
    },
    /// What a left page gives as its last action, as JSON.
    Left {
        panel: PanelId,
        json: String,
    },
    LeaveDone {
        addon: String,
        result: Result<Reply, String>,
    },
    /// An answer of the reader of the chat in view. `after`: it asked for what is newer than a mark.
    Chat {
        computer: ComputerId,
        agent: Uuid,
        after: bool,
        result: Result<Reply, String>,
    },
    /// The same of the agent in the call `id`, for the call screen.
    CallChat {
        id: Uuid,
        after: bool,
        result: Result<Reply, String>,
    },
    /// The answer to the message `call` of the composer to a chat.
    ChatSent {
        call: u64,
        result: Result<Reply, String>,
    },
    /// The platform asks to quit, as AppKit does for Quit in the menu or the Dock, the window's close
    /// button and a logout.
    Quit,
    /// Evaluates a script for the test in `tests/flow.rs`. `None`: there is no such view.
    Probe {
        view: View,
        script: String,
        answer: mpsc::Sender<Option<String>>,
    },
}

#[derive(Clone, Copy, Debug)]
pub enum View {
    Host,
    Panel,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Run {
    Start,
    Stop,
    Restart,
    Archive,
    Unarchive,
}

/// An agent that the user selected in the list.
#[derive(Deserialize)]
pub struct Chosen {
    computer: ComputerId,
    agent: Uuid,
    /// For a refusal.
    name: String,
}

/// What the host page can ask for.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case", tag = "do")]
pub enum Command {
    Refresh,
    UpdateCheck {
        computer: ComputerId,
    },
    /// `version`: the one that the user saw.
    UpdateInstall {
        computer: ComputerId,
        version: String,
        when: CliWhen,
    },
    /// Ends the waiting for idle agents.
    UpdateCancel {
        computer: ComputerId,
    },
    UpdateAuto {
        computer: ComputerId,
        on: bool,
    },
    /// The folder of new projects there.
    ProjectsFolder {
        computer: ComputerId,
        path: PathBuf,
    },
    /// If that computer and the others on its local network see each other.
    Discovery {
        computer: ComputerId,
        on: bool,
    },
    /// If sw8shop starts there when its user logs in.
    StartAtLogin {
        computer: ComputerId,
        on: bool,
    },
    /// If this device shows notices.
    Notifications {
        on: bool,
    },
    /// The agent of one in the list.
    NoticeOpen {
        id: u64,
    },
    /// Its picture, for `noticePicture`.
    NoticePicture {
        id: u64,
    },
    NoticesClear,
    /// On a phone the list covers the view, or not any more.
    Listing {
        on: bool,
    },
    /// A project, and with `tab` one of its agents or terminals, in one click.
    Select {
        computer: ComputerId,
        project: ProjectId,
        #[serde(default)]
        tab: Option<Uuid>,
    },
    Power {
        computer: ComputerId,
        project: ProjectId,
        on: bool,
    },
    ProjectRename {
        computer: ComputerId,
        project: ProjectId,
        name: String,
    },
    /// Forgets the project on its computer, and with `trash` moves its folder to the Trash there.
    ProjectDelete {
        computer: ComputerId,
        project: ProjectId,
        trash: bool,
    },
    Enable {
        computer: ComputerId,
        project: ProjectId,
        addon: String,
        on: bool,
    },
    /// The newest release of an official addon, from the signed list of that computer.
    AddonDownload {
        computer: ComputerId,
        addon: String,
    },
    /// Puts a missing addon of a project on this computer. The daemon takes no install over SSH.
    AddonInstall {
        project: ProjectId,
        addon: String,
        /// The folder of the package. `None`: the user chooses it now.
        path: Option<PathBuf>,
        /// `AddonForeign::digest`, after the user said yes to it.
        #[serde(default)]
        agreed: Option<String>,
    },
    /// The user does not install the addon that is not from sw8shop.
    AddonRefuse,
    /// The tab of an addon's page. `again`: load it anew, for a release that changed.
    Open {
        addon: String,
        #[serde(default)]
        again: bool,
    },
    /// To a question of an agent's CLI. A text can be a secret: it goes once and is kept nowhere.
    AgentAnswer {
        computer: ComputerId,
        agent: AgentId,
        question: String,
        answers: BTreeMap<String, Answer>,
    },
    /// Opens the link of that question, as the daemon gave it.
    QuestionLink {
        computer: ComputerId,
        agent: AgentId,
        question: String,
    },
    /// The place of the addon page. `None`: the page shows something else there.
    Area {
        area: Option<Area>,
    },
    /// Of the selected project. `None`: the view of a new project.
    Section {
        section: Option<Section>,
    },
    /// What the window shows while no project is open.
    Global {
        view: Global,
    },
    /// Opens the page of a computer.
    Computer {
        computer: ComputerId,
    },
    /// The form for a remote sw8shop closed, which a panel can wait for.
    FormClosed,
    /// What uses an addon. The page gets the answer in `addonUse`.
    AddonUse {
        computer: ComputerId,
        addon: String,
    },
    /// The page gets the answer in `uninstalled`.
    AddonUninstall {
        computer: ComputerId,
        addon: String,
        everywhere: AddonUse,
    },
    /// A group of the sidebar opens or closes.
    Fold {
        key: String,
        open: bool,
    },
    /// The computer of the folder form.
    Place {
        computer: ComputerId,
    },
    /// Opens the page that an addon has for its computer.
    AddonSetup {
        computer: ComputerId,
        addon: String,
    },
    /// `link`: the address that the user read.
    SheetOpen {
        link: String,
    },
    SheetSend {
        answer: SetupAnswer,
    },
    SheetClose,
    /// 'Download' in the question about a panel's download, and 'Try again'.
    DownloadStart {
        id: Uuid,
    },
    /// 'Cancel', 'Stop the download' and the x of its line.
    DownloadStop,
    /// The saved file or folder in the file manager.
    DownloadShow,
    /// What fits into the terminal view.
    Size {
        size: Size,
    },
    AgentStart {
        computer: ComputerId,
        project: ProjectId,
        agent: Uuid,
        /// Forgets its conversation and starts a new one.
        #[serde(default)]
        new: bool,
    },
    AgentStop {
        computer: ComputerId,
        project: ProjectId,
        agent: Uuid,
    },
    /// The same for each of these agents. The error line names each one that refused.
    AgentsRun {
        what: Run,
        agents: Vec<Chosen>,
    },
    /// What the CLIs of that computer offer. The page gets the planners in `models` with `seq`.
    Models {
        seq: u64,
        computer: ComputerId,
    },
    /// Both together, because a model may not take the effort of the one before. Empty: the CLI's own
    /// default. The page gets the answer in `switched` with `seq`.
    AgentSet {
        seq: u64,
        computer: ComputerId,
        agent: Uuid,
        model: String,
        effort: String,
    },
    /// A message to the chat of an agent. The page gets `chatSent` with `call`.
    ChatSend {
        computer: ComputerId,
        agent: Uuid,
        call: u64,
        text: String,
        /// Of the message box.
        files: Vec<Uuid>,
        /// Of the message box that it was written in.
        #[serde(default)]
        revision: Option<u64>,
    },
    /// The text that is not sent. The page gets the box in `messageSaved` with `seq`.
    MessageSave {
        seq: u64,
        computer: ComputerId,
        agent: Uuid,
        revision: u64,
        text: String,
    },
    /// The user pressed the microphone or still records, so the daemon has the speech model ready.
    DictateReady {
        computer: ComputerId,
        agent: Uuid,
    },
    /// The dialog for files of this computer, or for one folder. They go to the message box of the agent.
    FilesPick {
        computer: ComputerId,
        agent: Uuid,
        folder: bool,
    },
    FilesAdd {
        computer: ComputerId,
        agent: Uuid,
        paths: Vec<PathBuf>,
    },
    /// One that only the page has. It gives a piece in base64 after each `fileMore`, and `None` if it cannot.
    FileCopy {
        computer: ComputerId,
        agent: Uuid,
        id: Uuid,
        name: String,
        size: u64,
    },
    FilePiece {
        id: Uuid,
        data: Option<String>,
    },
    /// Of `FilesAdd`, after it failed.
    FileAgain {
        id: Uuid,
    },
    FileRemove {
        computer: ComputerId,
        agent: Uuid,
        id: Uuid,
    },
    /// An address in a chat, for the browser or the mail program.
    Browse {
        url: String,
    },
    /// A file that a chat names, by its path in the project folder.
    OpenFile {
        computer: ComputerId,
        project: ProjectId,
        path: String,
    },
    /// A file of this computer, in its file manager.
    Reveal {
        path: PathBuf,
    },
    /// A file or folder of this computer, in VS Code.
    Edit {
        path: PathBuf,
    },
    /// The picture that a panel showed large.
    PictureClosed,
    /// The microphone gives sound for this agent.
    RecordStart {
        computer: ComputerId,
        agent: Uuid,
        name: String,
    },
    /// 16 kHz, mono, 16 bits, in base64.
    RecordPiece {
        audio: String,
    },
    RecordSend,
    RecordCancel,
    /// The user calls an agent.
    Call {
        computer: ComputerId,
        agent: Uuid,
    },
    /// The page says it where it has the sound of the call.
    CallTold {
        id: Uuid,
        told: Told,
    },
    /// This and the next two are for a platform that has the sound.
    CallMute {
        on: bool,
    },
    CallHold {
        on: bool,
    },
    /// Opens the system's choice of the speaker.
    CallOutput,
    /// Also closes the bar of a call that is over.
    HangUp,
    /// The page is new, so it has no sound.
    CallPage,
    DictateRetry {
        computer: ComputerId,
        agent: Uuid,
        id: Uuid,
    },
    DictateDiscard {
        computer: ComputerId,
        agent: Uuid,
        id: Uuid,
    },
    /// The page of the system that lets sw8shop use the microphone.
    MicrophoneSettings,
    ChatInterrupt {
        computer: ComputerId,
        project: ProjectId,
        agent: Uuid,
    },
    /// `None` keeps a value.
    ChatSet {
        computer: ComputerId,
        project: ProjectId,
        agent: Uuid,
        model: Option<String>,
        effort: Option<String>,
        permission: Option<String>,
    },
    /// Answered by the page's `contexted`, which can take as long as the agent's turn.
    AgentCompact {
        seq: u64,
        computer: ComputerId,
        agent: Uuid,
    },
    /// Answered as `AgentCompact`. `back`: the conversation that a clear left.
    AgentClear {
        seq: u64,
        computer: ComputerId,
        agent: Uuid,
        back: Option<String>,
    },
    /// Where its CLI compacts by itself, as the user wrote it. Answered by the page's `limited`.
    AutoCompact {
        seq: u64,
        computer: ComputerId,
        agent: Uuid,
        limit: String,
    },
    /// Earlier items, for the page's `chatHistory`.
    ChatHistory {
        seq: u64,
        computer: ComputerId,
        agent: Uuid,
        before: Option<String>,
        #[serde(default)]
        around: Option<String>,
        #[serde(default)]
        after: Option<String>,
    },
    /// Lets the agent read the messages that wait now, without the running step. Answered by the page's `sentNow`.
    SendNow {
        seq: u64,
        computer: ComputerId,
        agent: Uuid,
    },
    /// Whether the project's agents go on after a usage limit. The page gets the answer in `continued`.
    ProjectContinue {
        computer: ComputerId,
        project: ProjectId,
        on: bool,
    },
    /// The messages of a project's chats that have `text`. Answered by the page's `found`.
    Search {
        seq: u64,
        computer: ComputerId,
        project: ProjectId,
        agents: Vec<Uuid>,
        text: String,
        skip: u32,
    },
    /// The terminal of an agent with a chat, which it moves into, or back to its chat.
    AgentView {
        computer: ComputerId,
        project: ProjectId,
        agent: Uuid,
        terminal: bool,
    },
    /// Starts its CLI again in its conversation, on the release that its project selects now.
    AgentRestart {
        computer: ComputerId,
        project: ProjectId,
        agent: Uuid,
    },
    /// The page gets them in `providers`, and the models and efforts of each in `planners`.
    AgentProviders {
        computer: ComputerId,
        project: ProjectId,
    },
    /// The page gets the answer in `added`, and the window opens the new agent.
    AgentAdd {
        computer: ComputerId,
        project: ProjectId,
        name: String,
        provider: String,
        model: Option<String>,
        effort: Option<String>,
        folder: Option<String>,
        #[serde(default)]
        conversation: Option<String>,
    },
    AgentRename {
        computer: ComputerId,
        agent: Uuid,
        name: String,
    },
    AgentFavorite {
        computer: ComputerId,
        project: ProjectId,
        agent: Uuid,
        favorite: bool,
    },
    /// Before `before`, an agent of its project, or at the end.
    AgentMove {
        computer: ComputerId,
        project: ProjectId,
        agent: Uuid,
        before: Option<Uuid>,
    },
    /// A copy with its conversation. The page gets the answer in `cloned`, and the copy opens.
    AgentClone {
        computer: ComputerId,
        agent: Uuid,
        name: String,
    },
    /// Under a new name, because another agent has its own. The page gets the answer in `renameDone`.
    AgentUnarchive {
        computer: ComputerId,
        agent: Uuid,
        name: String,
    },
    /// The CLI of a provider on a computer. The page gets the answer in `cliUpdated`.
    CliUpdate {
        computer: ComputerId,
        provider: String,
        when: Option<CliWhen>,
    },
    /// Ends the waiting, or closes a failure.
    CliCancel {
        computer: ComputerId,
        provider: String,
    },
    /// The page gets the answer in `folderDone`.
    AgentFolder {
        computer: ComputerId,
        agent: Uuid,
        folder: Option<String>,
    },
    AgentRemove {
        computer: ComputerId,
        project: ProjectId,
        agent: Uuid,
    },
    /// One of the controls that the addon of the agent offers now.
    AgentControl {
        computer: ComputerId,
        project: ProjectId,
        agent: Uuid,
        control: String,
    },
    /// Where the next project goes.
    CreateComputer {
        computer: ComputerId,
    },
    /// Looks again for what can plan there.
    CreateCheck,
    /// One of the list.
    DraftOpen {
        computer: ComputerId,
        draft: Uuid,
    },
    /// As for an agent, `renameDone` gets the answer. An empty title gives the name back to the setup agent.
    DraftTitle {
        computer: ComputerId,
        draft: Uuid,
        title: String,
    },
    DraftDelete {
        computer: ComputerId,
        draft: Uuid,
    },
    /// Back to an empty one. The open draft stays saved.
    DraftClose,
    /// The unsent text, after each key. `draft`: from the message box of that draft's agent.
    DraftText {
        text: String,
        #[serde(default)]
        draft: Option<Uuid>,
    },
    /// The file dialog of this computer, for files and folders.
    DraftPick,
    /// The folders and files in a folder of that computer. `None`: its user's home folder. The page
    /// gets the answer in `folder` with the same `seq`.
    FolderList {
        computer: ComputerId,
        path: Option<PathBuf>,
        seq: u64,
    },
    /// A file that an item of that agent's chat names. The page gets the answer in `chatFile` with the
    /// same `seq`.
    ChatFile {
        computer: ComputerId,
        agent: Uuid,
        path: PathBuf,
        seq: u64,
    },
    /// They go into the message as text. Only typed ones go to another computer.
    DraftPaths {
        paths: Vec<PathBuf>,
    },
    /// `None`: the CLI's own default.
    DraftChoose {
        provider: String,
        model: Option<String>,
        effort: Option<String>,
    },
    /// The first message of a draft.
    DraftSend,
    /// 'Dictate' or 'Call' before the first message.
    DraftVoice,
    /// `revision`: of the proposal that the user sees.
    DraftApprove {
        revision: Uuid,
    },
    /// The user's version of the saved `revision`. `seq` comes back with the answer.
    DraftEdit {
        seq: u32,
        revision: Uuid,
        proposal: client::ProposalText,
    },
    /// The old conversations of a folder, for `conversations` with `seq`.
    Conversations {
        seq: u64,
        computer: ComputerId,
        folder: PathBuf,
    },
    /// Takes or drops the agent's newer proposal.
    DraftSuggestion {
        revision: Uuid,
        accept: bool,
    },
    /// The folder dialog of this computer.
    OpenPick,
    /// An existing folder, which stays where it is.
    ProjectOpen {
        computer: ComputerId,
        path: PathBuf,
    },
    /// The user shows the terminal in view: it attaches once more and takes the control.
    Attach,
    Input {
        session: SessionId,
        #[serde(flatten)]
        input: Input,
    },
    /// The user's other computers on Tailscale. The page gets them in `devices` with `seq`.
    Devices {
        seq: u64,
    },
    /// Connects this computer to the one at `target`, see `Request::MachineConnect`. The page gets the answer in
    /// `connected`. `expects`: the computer that the user chose, so the daemon refuses another one that answers
    /// there. `FormClosed` stops it.
    MachineConnect {
        seq: u64,
        target: String,
        expects: ComputerId,
    },
    /// Who can log in at a computer with a key of sw8shop.
    Logins {
        seq: u64,
        computer: ComputerId,
    },
    /// Answered by the page's `usage`.
    Usage {
        seq: u64,
        computer: ComputerId,
    },
    /// Ends one at this computer. The answer is `accessChanged` too.
    LoginRemove {
        key: String,
    },
    /// The platform added the computer at this target by itself, see `AddComputer`. `computer`: for
    /// this one. `None`: for any that answers.
    Connect {
        computer: ComputerId,
        target: String,
    },
    CancelConnect,
    /// The platform adds a computer by itself.
    AddComputer {
        other: Option<OtherAddress>,
    },
    /// It closed what it opened for that.
    AddComputerClosed,
    /// The platform shows who gets the user's data. Only for one that adds computers by itself.
    Privacy,
    Forget {
        computer: Uuid,
    },
}

/// What the user already gave for a computer that gets another address.
#[derive(Clone, Debug, PartialEq, Deserialize, serde::Serialize)]
pub struct OtherAddress {
    pub name: String,
    pub user: Option<String>,
    pub port: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Agents,
    /// The page of an addon, see `Client::page`.
    Page,
    Addons,
    Settings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Global {
    /// Nothing chosen yet: the window starts so.
    #[default]
    Blank,
    Projects,
    /// The panel of an addon that also works for a computer.
    Page,
    Addons,
    Settings,
    Notices,
    /// Opens a project from its folder on the chosen computer.
    Open,
}

/// The place of the panel in the host page, in its points.
#[derive(Clone, Copy, Deserialize)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Input {
    Key {
        key: Key,
    },
    /// From an input method.
    Text {
        text: String,
    },
    Paste {
        text: String,
    },
    /// `at`: the column and row under the pointer.
    Scroll {
        lines: i32,
        at: [u16; 2],
    },
    /// One message of the composer. `call` finds its answer in the page.
    Submit {
        text: String,
        call: u64,
    },
}

/// The form for an SSH target.
enum Form {
    Idle,
    Connecting {
        epoch: u64,
        target: SshTarget,
        link: Box<dyn Line>,
    },
    /// The computer answered. The list gets it now, see `Client::keep`.
    Saving {
        epoch: u64,
        id: Uuid,
        target: SshTarget,
        link: Box<dyn Line>,
    },
    Failed {
        text: String,
    },
    Done,
}

/// An addon that is not from sw8shop waits for the user's yes, in the row of `addon`.
struct Foreign {
    project: ProjectId,
    addon: String,
    facts: client::AddonForeign,
    /// Why it was not installed after the yes.
    problem: Option<String>,
}

/// What a panel can ask for. Its project and addon are not in the message: the client adds them.
#[derive(Deserialize)]
#[serde(untagged)]
enum PanelAsk {
    Run(RunAction),
    /// A file of its project, by its path in the project folder, in the file manager.
    Reveal {
        reveal: String,
    },
    /// A file or folder of its project in VS Code.
    Edit {
        call: u64,
        edit: String,
    },
    /// A picture, large over the window: the URL of `partUrl`, and its path in the project folder.
    Picture {
        picture: String,
        name: String,
        path: Option<String>,
    },
    /// An address for the browser or the mail program.
    Browse {
        browse: String,
    },
    /// Files of its project on a connected computer, to save on this one. The host page asks the user.
    Download {
        download: download::Wanted,
    },
    /// A file of its project on the page of another addon.
    OpenIn {
        call: u64,
        open_in: String,
        path: String,
    },
    /// The form for a remote sw8shop.
    Pair {
        #[serde(rename = "pair")]
        _pair: bool,
    },
}

#[derive(Deserialize)]
struct RunAction {
    call: u64,
    action: String,
    /// Goes to the action once and is kept nowhere.
    #[serde(default)]
    input: Value,
}

/// The last action of a page that the user leaves.
#[derive(Deserialize)]
struct Leave {
    action: String,
    #[serde(default)]
    input: Value,
}

/// The page of an addon.
struct Panel {
    id: PanelId,
    computer: ComputerId,
    /// `None`: it shows the computer.
    project: Option<ProjectId>,
    addon: String,
    /// Of the code in the view. An action runs only while the project uses the same release.
    release: String,
    /// Its actions that run now, at most `MOST_ACTIONS`.
    running: usize,
    /// The ids of its slow actions, and the connections of those that run. When the user leaves the
    /// panel, they end at once.
    slow: Vec<String>,
    stops: Vec<(u64, daemon::Stop)>,
    /// The parts that are read now, at most `MOST_PARTS`, and what its web view asked for after them:
    /// the path of the URL and the Range header.
    parts: usize,
    held: VecDeque<(String, Option<String>, PartDone)>,
}

/// The page gives it as a URL has it, where everything else is escaped.
fn browsable(url: &str) -> bool {
    ["https://", "http://", "mailto:"].iter().any(|scheme| url.starts_with(scheme))
        && url.chars().all(|c| c.is_ascii_graphic())
}

/// A download that a panel asked for. One at a time.
struct Saving {
    id: Uuid,
    /// The panel that asked, and what runs its action `part`.
    panel: PanelId,
    computer: ComputerId,
    project: Option<ProjectId>,
    addon: String,
    release: String,
    wanted: download::Wanted,
    step: Step,
    stop: Arc<AtomicBool>,
}

enum Step {
    Asked,
    Runs(u8),
    Saved(PathBuf),
    Failed(String),
}

/// A project, or the page of a computer.
type Place = (ComputerId, Option<ProjectId>);

/// The form pairs with the computer of the window. A phone has its own.
fn pairs((computer, project): Place, adds_computers: bool) -> bool {
    computer.is_none() && project.is_none() && !adds_computers
}

/// The terminal in the view. Nothing else is attached.
struct Attached {
    id: SessionId,
    computer: ComputerId,
    tab: Uuid,
    terminal: TerminalId,
    session: Session,
    /// The page still draws. It gets the next screen after that, so a fast program cannot flood it.
    painting: bool,
    /// Something is new since the last `take`.
    ready: bool,
    /// It has the control, or it still waits for the control that it asked for.
    control: bool,
}

pub struct Client {
    surface: Box<dyn Surface>,
    dial: Box<dyn Dial>,
    proxy: Proxy,
    home: Home,
    notices: Notices,
    recording: Option<Recording>,
    copies: files::Copies,
    call: Option<call::Call>,
    /// Left open by an earlier run.
    former: Option<call::Former>,
    search: Option<devices::Search>,
    searches: u64,
    /// From the system's list of calls, until its computer is connected.
    redial: Option<(Uuid, ComputerId, AgentId)>,
    /// The user looks at this client.
    front: bool,
    /// See `Command::Listing`.
    listing: bool,
    cli: Option<PathBuf>,
    adds_computers: bool,
    key: Option<String>,
    /// The phone's login may still be on the computer that is being forgotten.
    staying: bool,
    /// The daemon of this computer may need a moment. Until then its absence is no error.
    starting: bool,
    /// The remote sw8shops that the user connected, each by the id of its instance. The daemon of this
    /// device keeps the list; a device without one keeps it itself, see `saved`.
    entries: BTreeMap<Uuid, Entry>,
    /// Why a device without a daemon could not read its list.
    unread: Option<String>,
    form: Form,
    foreign: Option<Foreign>,
    /// `MachineConnect` of the form.
    connecting: Option<daemon::Stop>,
    /// This one, and each that the user connected.
    computers: BTreeMap<ComputerId, Computer>,
    /// The number of the last computer or link, so that a late event of an earlier one is dropped.
    last_epoch: u64,
    /// It stays while its computer is away.
    selected: Option<(ComputerId, ProjectId)>,
    /// A new project or terminal that the window opens as soon as its computer lists it.
    awaited: Option<(ComputerId, Uuid)>,
    create: Create,
    /// The first task of an agent, for its composer. The user sends it.
    offers: BTreeMap<Uuid, String>,
    /// The open section of each project that was open.
    sections: BTreeMap<(ComputerId, ProjectId), Section>,
    /// The window shows no project but `global`.
    overview: bool,
    /// The groups of the sidebar that are open, kept in `sidebar.json` across launches.
    open: BTreeSet<String>,
    global: Global,
    /// The tab that a computer's page showed last, and the addon of its panel.
    last_tab: Option<Global>,
    last_addon: Option<String>,
    place: ComputerId,
    sheet: Option<Sheet>,
    saving: Option<Saving>,
    /// After a 'Cancel', so that a page that asks again and again does not hold the user in the question.
    quiet_until: Option<Instant>,
    /// The end of the last one, while it is on its way.
    closing: Option<thread::JoinHandle<()>>,
    last_sheet: u64,
    /// The last tab of each project.
    tabs: BTreeMap<(ComputerId, ProjectId), Uuid>,
    /// The tab in the view, also after its terminal is gone, so that its last screen stays.
    tab: Option<Tab>,
    attached: Option<Attached>,
    /// The agents that go back from their terminals to their chats when their turns end.
    returning: BTreeMap<AgentId, (ComputerId, ProjectId)>,
    /// Agents with a chat whose terminal the user opened.
    terminal_view: BTreeSet<Uuid>,
    /// The chat in view.
    reading: Option<(ComputerId, Uuid, Reader)>,
    last_session: SessionId,
    /// The tab whose terminal this client watched when its session ended by itself. Its next session
    /// watches again. Any other session takes the control: the client that shows a terminal last
    /// controls it and gives it its size.
    watching: Option<Uuid>,
    size: Option<Size>,
    area: Option<Area>,
    /// The last change that did not work, until the next click.
    notice: Option<String>,
    /// What the host page has, by the function that drew it.
    drawn: BTreeMap<&'static str, String>,
    /// The addon whose page was asked for and is not here yet.
    opening: Option<(Place, String)>,
    /// A path that the page of this addon gets when it opens.
    awaited_path: Option<(Place, String, String)>,
    panel: Option<Panel>,
    /// Hidden pages that the user left. Each runs its last action, then goes.
    leaving: Vec<Panel>,
    /// Last actions on their way.
    last_actions: usize,
    /// The window waits for the pages that the user left until then.
    quitting: Option<Instant>,
    last_panel: PanelId,
    /// The computers with an update request on its way.
    updating: BTreeSet<ComputerId>,
    /// The signed list of official addons of each computer that showed it. `None` while it downloads.
    official: BTreeMap<ComputerId, Option<Result<Vec<OfficialAddon>, String>>>,
    /// The official addons that each computer installs now.
    downloading: BTreeSet<(ComputerId, String)>,
    /// An install of this computer that the window asked for. Its updater stops and starts the
    /// daemon, so the window does not start one meanwhile.
    installing: bool,
    /// Answers to questions of agents' CLIs, by the agent, its terminal and the question: a new launch
    /// in a terminal can use the same question ids again. An agent that runs alone in its chat has none.
    replies: BTreeMap<(Uuid, Option<TerminalId>, String), Replied>,
}

#[derive(serde::Serialize)]
#[serde(tag = "state", content = "problem", rename_all = "snake_case")]
enum Replied {
    Sending,
    Sent,
    Failed(String),
}

/// The way into the client's loop, from any thread.
#[derive(Clone)]
pub struct Proxy(Arc<dyn Fn(Event) -> bool + Send + Sync>);

/// The loop of the client is gone.
#[derive(Debug)]
pub struct Gone;

impl Proxy {
    /// `send` gives `false` when the loop is gone.
    pub fn new(send: impl Fn(Event) -> bool + Send + Sync + 'static) -> Proxy {
        Proxy(Arc::new(send))
    }

    pub fn send_event(&self, event: Event) -> Result<(), Gone> {
        if (self.0)(event) { Ok(()) } else { Err(Gone) }
    }
}

/// Its thread ends with it.
struct Reader(Arc<AtomicBool>);

impl Drop for Reader {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Reads a chat in a thread of its own until `stop`, or until `tell` gives false. `tell` also gets whether the
/// answer holds only what is newer than the one before.
fn follow_chat(
    connect: daemon::Connect,
    agent: Uuid,
    stop: Arc<AtomicBool>,
    tell: impl Fn(bool, Result<Reply, String>) -> bool + Send + 'static,
) {
    thread::spawn(move || {
        let mut mark: Option<ChatMark> = None;
        while !stop.load(Ordering::Relaxed) {
            let result = daemon::change(&connect, &Request::ChatRead { agent, after: mark });
            let after = mark.is_some();
            match &result {
                // Another run of the chat: read it whole.
                Ok(Reply::Chat(chat)) if mark.is_some_and(|m| m.chat != chat.chat) => {
                    mark = None;
                    continue;
                }
                Ok(Reply::Chat(chat)) => mark = Some(ChatMark { chat: chat.chat, revision: chat.revision }),
                _ => {
                    mark = None;
                    thread::sleep(REATTACH);
                }
            }
            if stop.load(Ordering::Relaxed) || !tell(after, result) {
                return;
            }
        }
    });
}

/// Gets what a script gave, as JSON.
pub type Done = Box<dyn Fn(String) + Send>;

/// The views of the platform: the host page of `page()`, and one view for each panel at
/// `addon://panel/`, served by `panel_file`. Both post their messages as strings to
/// `window.ipc.postMessage`. The platform gives those of the host page as `Event::Host` and those of a
/// panel as `Event::PanelMessage`.
pub trait Surface {
    fn host(&self, script: &str, done: Option<Done>) -> anyhow::Result<()>;
    /// `source` is the panel's `main.js`. Without an area the view is hidden.
    fn panel_open(&self, id: PanelId, source: Vec<u8>, area: Option<Area>) -> anyhow::Result<()>;
    fn panel_script(&self, id: PanelId, script: &str, done: Option<Done>) -> anyhow::Result<()>;
    fn panel_place(&self, id: PanelId, area: Option<Area>) -> anyhow::Result<()>;
    /// Its timers and its channel to the client end with the view.
    fn panel_close(&self, id: PanelId);
    /// It gets the keys.
    fn panel_focus(&self, _id: PanelId) {}
    /// The files and folders of this computer that the user chooses, or one folder without `files`.
    /// Nothing comes if the user cancels.
    fn pick(&self, files: bool, chosen: Box<dyn Fn(Vec<PathBuf>) + Send>) -> anyhow::Result<()>;
    /// The window goes at once, see `Client::quitting`.
    fn hide(&self);
    /// In the browser, the mail program or the settings of the system. The client gives no address of a page or
    /// an addon but `https:`, `http:` and `mailto:` ones.
    fn open_link(&self, url: &str) -> anyhow::Result<()>;
    /// The platform adds a computer by itself, and then sends `Command::Connect` with its target.
    fn add_computer(&self, other: Option<OtherAddress>);
    /// See `Command::Privacy`.
    fn privacy(&self) {}
    /// The system takes a downloaded file or folder, as the export sheet of a phone does. Without it the
    /// window writes into its Downloads folder.
    fn saves(&self) -> bool {
        false
    }
    /// Hands the file or folder to the system. `done` removes what is left, saved or not.
    fn save(&self, _path: PathBuf, done: Box<dyn FnOnce() + Send>) {
        done();
    }
    /// What the file manager of this computer calls its entry for a file, such as "Show in Finder".
    /// `None`: the platform shows no files.
    fn reveals(&self) -> Option<&'static str> {
        None
    }
    /// Opens the file manager with that file or folder chosen.
    fn reveal(&self, _path: &Path) -> anyhow::Result<()> {
        Ok(())
    }
    /// "Open in VS Code", when this computer has VS Code.
    fn edits(&self) -> Option<&'static str> {
        None
    }
    /// Opens the file or folder in VS Code. `done` gets the reason when that fails.
    fn edit(&self, _path: PathBuf, _done: Box<dyn FnOnce(Result<(), String>) + Send>) {}
    /// The user's computers on the network of Tailscale, for the platform that adds a computer by itself.
    /// Again after each answer, always all of them without those that this client has.
    fn devices(&self, _devices: Vec<Device>, _found: Found) {}
    /// Asks the system if it shows notices. The answer is `Event::NoticesAllowed`.
    fn allow_notices(&self) {}
    /// A click on it brings the client to the front and sends `Event::NoticeOpened` with its id.
    fn notify(&self, _notice: SystemNotice) -> anyhow::Result<()> {
        Ok(())
    }
    /// The platform has the sound of a call by itself, and says how it goes with `Event::Call`. Else the page
    /// has it.
    fn calls(&self) -> bool {
        false
    }
    /// Its first `Told` is the offer. An open call has ended before.
    fn call_start(&self, _call: SystemCall) {}
    /// The sound is gone. A new connection for the same call begins with its offer.
    fn call_offer(&self, _id: Uuid) {}
    fn call_answer(&self, _id: Uuid, _answer: &str) {}
    fn call_mute(&self, _id: Uuid, _on: bool) {}
    fn call_hold(&self, _id: Uuid, _on: bool) {}
    fn call_output(&self, _id: Uuid) {}
    /// Closes the sound and the microphone at once. Without a reason the user hung up. Also for one that ended
    /// already.
    fn call_end(&self, _id: Uuid, _reason: Option<&str>) {}
}

/// A connection to `sw8shop peer serve` of one computer, which comes back by itself. Dropping it
/// ends it.
pub trait Line {
    /// Each call opens a new channel to the daemon there.
    fn connector(&self) -> Connect;
    /// As `connector`, but each connection has a login of its own, so that nothing else holds it up.
    fn alone(&self) -> Connect;
    /// Tries now if it is down.
    fn retry(&self);
    /// Names and addresses at which the same computer can be too, for the next time that it connects.
    fn set_hosts(&self, hosts: Vec<String>);
}

/// Opens a `Line`. `hosts`: see `Line::set_hosts`. `expected`: the only computer that may answer there.
/// `on_change` runs on a thread of the line.
pub trait Dial {
    fn open(
        &self,
        target: &SshTarget,
        hosts: &[String],
        expected: Option<Uuid>,
        on_change: Box<dyn Fn(LinkState) + Send>,
    ) -> Box<dyn Line>;
}

/// Through the `ssh` of this computer.
pub struct Ssh;

impl Dial for Ssh {
    fn open(
        &self,
        target: &SshTarget,
        hosts: &[String],
        expected: Option<Uuid>,
        on_change: Box<dyn Fn(LinkState) + Send>,
    ) -> Box<dyn Line> {
        Box::new(Link::open(target.clone(), hosts.to_vec(), expected, on_change))
    }
}

impl Line for Link {
    fn connector(&self) -> Connect {
        let connector = Link::connector(self);
        Arc::new(move || connector.connect())
    }

    fn alone(&self) -> Connect {
        let connector = Link::connector(self);
        Arc::new(move || connector.connect_alone())
    }

    fn retry(&self) {
        Link::retry(self);
    }

    fn set_hosts(&self, hosts: Vec<String>) {
        Link::set_hosts(self, hosts);
    }
}

/// What the client gets from its platform.
pub struct Platform {
    /// Where `sidebar.json` is, and `machines.json` of a device without a daemon.
    pub home: Home,
    /// Starts the daemon of this device. `None`: this device has none, as a phone.
    pub cli: Option<PathBuf>,
    /// The platform adds a computer by itself, see `Surface::add_computer`, instead of the page's
    /// form for an SSH target.
    pub adds_computers: bool,
    /// Of a phone: its public key without the type, as `Request::LoginLeave` takes it.
    pub key: Option<String>,
    pub surface: Box<dyn Surface>,
    pub dial: Box<dyn Dial>,
    pub proxy: Proxy,
}

/// After a quit, the platform waits for the last actions of the pages that the user left.
pub enum Quitting {
    No,
    Until(Instant),
    Done,
}

impl Client {
    /// Connects this computer and each that the user connected before.
    pub fn new(platform: Platform) -> Client {
        let Platform { home, cli, adds_computers, key, surface, dial, proxy } = platform;
        let mut client = Client {
            surface,
            dial,
            proxy,
            adds_computers,
            key,
            staying: false,
            entries: BTreeMap::new(),
            unread: None,
            // A damaged file only closes every group.
            open: std::fs::read(home.0.join("sidebar.json"))
                .ok()
                .and_then(|text| serde_json::from_slice(&text).ok())
                .unwrap_or_default(),
            recording: Recording::load(&home),
            call: None,
            former: None,
            search: None,
            searches: 0,
            redial: None,
            home,
            notices: Notices::default(),
            front: false,
            listing: false,
            cli,
            starting: false,
            form: Form::Idle,
            foreign: None,
            connecting: None,
            computers: BTreeMap::new(),
            last_epoch: 0,
            selected: None,
            awaited: None,
            create: Create::default(),
            offers: BTreeMap::new(),
            sections: BTreeMap::new(),
            overview: false,
            global: Global::default(),
            last_tab: None,
            last_addon: None,
            place: None,
            sheet: None,
            closing: None,
            last_sheet: 0,
            tabs: BTreeMap::new(),
            tab: None,
            attached: None,
            returning: BTreeMap::new(),
            terminal_view: BTreeSet::new(),
            copies: files::Copies::default(),
            reading: None,
            last_session: 0,
            watching: None,
            size: None,
            area: None,
            notice: None,
            drawn: BTreeMap::new(),
            opening: None,
            awaited_path: None,
            panel: None,
            leaving: Vec::new(),
            last_actions: 0,
            quitting: None,
            last_panel: 0,
            saving: None,
            quiet_until: None,
            updating: BTreeSet::new(),
            official: BTreeMap::new(),
            downloading: BTreeSet::new(),
            installing: false,
            replies: BTreeMap::new(),
        };
        let _ = std::fs::remove_dir_all(notices::folder(&client.home.0));
        client.former = client.former_call();
        if client.cli.is_some() {
            client.start();
            client.add(None, 0, daemon::local(&client.home), None);
        } else {
            match saved::read(&client.home.machines()) {
                Ok(entries) => client.entries = entries,
                Err(e) => client.unread = Some(format!("{e:#}")),
            }
            client.reconcile();
        }
        client
    }

    pub fn focus(&mut self, has: bool) {
        self.front = has;
        self.computers.values().for_each(|c| c.focus(has));
        // The user can have allowed them in the settings of the system meanwhile.
        if has && self.notices.allowed == Some(false) && self.notifies() {
            self.surface.allow_notices();
        }
    }

    /// Ends the SSH connections and the open draft, before the process ends without dropping the client.
    pub fn end(&mut self) {
        if let Some(open) = self.create.open.take() {
            open.close();
        }
        self.form = Form::Idle;
        self.computers.clear();
        self.attached = None;
    }

    pub fn quitting(&self) -> Quitting {
        match self.quitting {
            None => Quitting::No,
            Some(until) if Instant::now() < until && !(self.leaving.is_empty() && self.last_actions == 0) => {
                Quitting::Until(until)
            }
            Some(_) => Quitting::Done,
        }
    }
}

impl Panel {
    fn answer(&self, surface: &dyn Surface, call: u64, result: Result<Reply, String>) -> anyhow::Result<()> {
        let (ok, text) = match result {
            Ok(Reply::AddonOutput(output)) => (true, output.stdout),
            Ok(_) => (false, UNEXPECTED.into()),
            Err(text) => (false, text),
        };
        let text = serde_json::to_string(&text)?;
        surface.panel_script(self.id, &format!("sw8ActionDone({call}, {ok}, {text})"), None)
    }

    /// The answer comes as `Event::Left`. The script cannot throw, so that it always comes.
    fn ask_leave(&self, surface: &dyn Surface, proxy: &Proxy) -> anyhow::Result<()> {
        let (panel, proxy) = (self.id, proxy.clone());
        let script = "typeof sw8Leave === 'function' ? sw8Leave() : 'null'";
        let done = move |json| drop(proxy.send_event(Event::Left { panel, json }));
        surface.panel_script(panel, script, Some(Box::new(done)))
    }
}

impl Client {
    pub fn handle(&mut self, event: Event) -> anyhow::Result<()> {
        match event {
            Event::Host(command) => {
                // Typing and scrolling are no answer to a notice.
                if !matches!(
                    command,
                    Command::Input { .. }
                        | Command::Size { .. }
                        | Command::Area { .. }
                        | Command::MessageSave { .. }
                        | Command::RecordPiece { .. }
                        | Command::FilePiece { .. }
                        | Command::CallTold { .. }
                ) {
                    self.notice = None;
                    // The page locks its buttons until this answer, also if nothing changed.
                    self.drawn.remove("create");
                }
                self.command(command)?;
            }
            Event::Started(result) => {
                self.starting = false;
                self.notice = result.err();
                self.load(None);
            }
            Event::Changed { computer, epoch, project, what, show, result } => {
                match result {
                    Ok(Reply::Terminal(terminal)) if show => self.awaited = Some((computer, terminal.id)),
                    Ok(Reply::Text(client::Text { text })) => self.notice = Some(text),
                    Ok(Reply::AddonForeign(facts)) => {
                        self.foreign =
                            what.clone().map(|addon| Foreign { project, addon, facts, problem: None });
                    }
                    Ok(Reply::AddonPackage(_)) => self.foreign = None,
                    Ok(_) => {}
                    Err(text)
                        if let Some(foreign) = &mut self.foreign
                            && (foreign.project, Some(&foreign.addon)) == (project, what.as_ref()) =>
                    {
                        foreign.problem = Some(text);
                    }
                    // Also when that computer is gone: the user must know that it is not sure.
                    Err(text) => {
                        self.notice = Some(match self.name(computer) {
                            Some(name) => format!("{name}: {text}"),
                            None => text,
                        });
                    }
                }
                if let Some(known) = self.computers.get_mut(&computer).filter(|c| c.epoch == epoch) {
                    known.changed(project, what);
                }
                self.go_back();
                // Show what the owner has now, also after a refusal.
                self.load(computer);
            }
            Event::Providers { computer, result } => {
                if computer != self.create.computer {
                    return Ok(());
                }
                // Asked again each time the user opens a new project.
                let none = matches!(&result, Ok(Reply::Planners(p)) if p.is_empty());
                if none && self.overview && self.global == Global::Projects {
                    self.ask_official(computer);
                }
                self.create.providers = Some(match result {
                    Ok(Reply::Planners(providers)) => providers,
                    other => {
                        let problem = Some(other.err().unwrap_or_else(|| UNEXPECTED.into()));
                        vec![Planner {
                            provider: "".into(),
                            name: "sw8shop".into(),
                            problem,
                            setup: false,
                            models: vec![],
                            efforts: vec![],
                        }]
                    }
                });
                if let (Some(open), Some(planners)) = (&mut self.create.open, &self.create.providers) {
                    let none = open.unsent.provider.is_empty();
                    open.default_planner(planners);
                    if none && !open.unsent.provider.is_empty() {
                        open.edit(false);
                    }
                }
            }
            Event::Sheet { id, news } => {
                let Some(sheet) = self.sheet.as_mut().filter(|s| s.id == id) else { return Ok(()) };
                sheet.apply(news);
                // It can have done its work before it ended.
                if sheet.is_over() {
                    self.create.asked = false;
                }
            }
            Event::SheetClosed(computer) => {
                self.create.asked = false;
                self.load(computer);
            }
            Event::Draft { id, news: draft::News::Deleted(result) } => {
                if let Err(text) | Ok(Some(text)) = result {
                    self.notice = Some(text);
                }
                if self.create.open.as_ref().is_some_and(|o| o.id == id) {
                    self.create.open = None;
                }
                self.computers.keys().for_each(|computer| self.load(*computer));
            }
            Event::Draft { id, news } => {
                let size = self.start_size();
                let Some(open) = self.create.open.as_mut().filter(|o| o.id == id) else { return Ok(()) };
                let gone = matches!(news, draft::News::Gone);
                open.apply(news);
                open.default_planner(self.create.providers.as_deref().unwrap_or_default());
                let computer = open.computer;
                if let Some(agent) = open.start_now() {
                    let (project, agent) = (agent.project, agent.id);
                    let request = Request::AgentStart { agent, size, new: false };
                    if let Some(owner) = self.computers.get_mut(&computer) {
                        owner.change(computer, project, Some(agent.to_string()), false, request, &self.proxy);
                    }
                }
                let known = open.known.as_ref().filter(|d| d.state == DraftState::Created);
                if let Some((project, lead, proposal)) =
                    known.and_then(|d| Some((d.project.as_ref()?.id, d.lead, d.proposal.clone())))
                {
                    self.create.open = None;
                    self.created(computer, project, lead, proposal);
                } else if gone {
                    self.create.open = None;
                    self.notice = Some("This draft was approved or deleted in another window.".into());
                    self.load(computer);
                }
            }
            Event::Official { computer, result } => {
                let list = match result {
                    Ok(Reply::OfficialAddons(list)) => Ok(list),
                    Ok(_) => Err(UNEXPECTED.into()),
                    Err(text) => Err(text),
                };
                self.official.insert(computer, Some(list));
            }
            Event::Downloaded { computer, addon, result } => {
                self.downloading.remove(&(computer, addon));
                match result {
                    // It can plan projects.
                    Ok(Reply::AddonPackage(_)) if computer == self.create.computer => {
                        (self.create.providers, self.create.asked) = (None, false);
                    }
                    Ok(Reply::AddonPackage(_)) => {}
                    Ok(_) => self.notice = Some(UNEXPECTED.into()),
                    Err(text) => self.notice = Some(text),
                }
                self.load(computer);
            }
            Event::AddonUse { computer, addon, result } => {
                let result = result.and_then(|reply| match reply {
                    Reply::AddonUse(used) => Ok(used),
                    _ => Err(UNEXPECTED.into()),
                });
                let mut answer = json!(result);
                (answer["computer"], answer["addon"]) = (json!(computer), json!(addon));
                self.tell_host("addonUse", &answer)?;
            }
            Event::Uninstalled { computer, addon, result } => {
                let mut answer = json!(result.map(|_| ()));
                (answer["computer"], answer["addon"]) = (json!(computer), json!(addon));
                self.tell_host("uninstalled", &answer)?;
                if computer == self.create.computer {
                    // It could plan projects.
                    (self.create.providers, self.create.asked) = (None, false);
                }
                self.load(computer);
            }
            Event::Updated { computer, result } => {
                self.updating.remove(&computer);
                match result {
                    Ok(Reply::Update(update)) => {
                        let known = self.computers.get_mut(&computer).and_then(|c| c.state.as_mut());
                        if let Some(state) = known {
                            state.update = Some(update);
                        }
                    }
                    Ok(_) => self.notice = Some(UNEXPECTED.into()),
                    Err(text) => self.notice = Some(text),
                }
            }
            Event::DraftDeleted(result) => {
                match result {
                    Ok(Reply::Text(client::Text { text })) | Err(text) => self.notice = Some(text),
                    Ok(_) => {}
                }
                self.computers.keys().for_each(|computer| self.load(*computer));
            }
            Event::Dragging(on) => {
                self.create.dropping = on;
                self.tell_host("dragging", &on.into())?;
            }
            Event::Dropped(paths) => {
                self.create.dropping = false;
                self.tell_host("dragging", &false.into())?;
                if !self.overview
                    && self.section() == Section::Agents
                    && let Some((computer, agent)) = self.reading.as_ref().map(|r| (r.0, r.1))
                    && self.tab.as_ref().and_then(|t| t.agent.as_ref()).is_some_and(|a| a.chat)
                {
                    return self.add_files(computer, agent, paths);
                }
                // Only where the user writes a draft.
                if (self.overview || self.selected.is_none()) && self.global == Global::Projects {
                    self.add_paths(paths, true);
                }
            }
            Event::Opened { computer, result } => match result {
                Ok(Reply::Project(project)) => {
                    self.awaited = Some((computer, project.id));
                    self.load(computer);
                }
                Ok(_) => self.notice = Some(UNEXPECTED.into()),
                Err(text) => self.notice = Some(text),
            },
            Event::Ran { computer, name, result } => {
                if let Err(text) = result {
                    // The command cleared the line, so it has only the refusals of these agents.
                    let before = self.notice.take().map(|lines| lines + "\n").unwrap_or_default();
                    self.notice = Some(format!("{before}{name}: {text}"));
                }
                self.load(computer);
            }
            Event::Listed { function, seq, result } => {
                // The index has the other one now. The page opens it at once, before the next look at the index.
                if let Ok(Reply::Connect(client::Connect::Done { machine })) = &result
                    && let Ok(entry) = Entry::of(machine.clone())
                {
                    self.entries.insert(machine.id, entry);
                    self.reconcile();
                }
                // Also after a stop: the daemon can have saved it a moment before.
                if function == "connected" {
                    self.load(None);
                }
                let mut answer = serde_json::to_value(&result)?;
                answer["seq"] = seq.into();
                self.tell_host(function, &answer)?;
            }
            Event::Chat { computer, agent, after, result } => {
                if self.reading.as_ref().is_some_and(|r| (r.0, r.1) == (computer, agent)) {
                    let mut answer = serde_json::to_value(&result)?;
                    (answer["agent"], answer["after"]) = (json!(agent), after.into());
                    self.tell_host("chatRead", &answer)?;
                }
            }
            Event::CallChat { id, after, result } => {
                if let (true, Ok(Reply::Chat(chat))) =
                    (self.call.as_ref().is_some_and(|c| c.id == id), result)
                {
                    let news =
                        json!({ "id": id, "after": after, "items": chat.items, "status": chat.status });
                    self.tell_host("callChat", &news)?;
                }
            }
            Event::ChatSent { call, result } => {
                self.tell_host("chatSent", &json!({ "call": call, "error": result.err() }))?;
            }
            Event::Devices { number, computer, answer } => {
                self.devices_answered(number, computer, answer);
                return Ok(());
            }
            Event::NoticesAllowed(allowed) => self.notices.allowed = Some(allowed),
            Event::Notices { computer, epoch, waited, notices } => {
                if self.computers.get(&computer).is_some_and(|c| c.epoch == epoch) {
                    self.notified(computer, waited, notices)?;
                }
            }
            Event::Recorded { id, result } => {
                if let Some(mut recording) = self.recording.take_if(|recording| recording.aim().2 == id) {
                    match result {
                        Ok(()) => recording.remove(),
                        Err(problem) => {
                            (recording.sending, recording.problem) = (false, Some(problem));
                            self.recording = Some(recording);
                        }
                    }
                }
            }
            Event::NoticeOpened(id) => {
                match self.notices.shown.remove(&id) {
                    Some(Some((computer, notice)))
                        if notice.kind == NoticeKind::Login
                            || notice
                                .from
                                .as_ref()
                                .is_some_and(|from| self.has_agent(computer, from.agent)) =>
                    {
                        self.open_notice(computer, &notice)?;
                    }
                    Some(None) if !self.notices.list.is_empty() => {
                        (self.overview, self.global) = (true, Global::Notices);
                    }
                    _ => return Ok(()),
                }
                // No click in the page chose it, so on a phone the sidebar would still cover it.
                self.tell_host("setListing", &json!(false))?;
            }
            Event::Form { computer, function, result } => {
                match &result {
                    // A new agent opens. A renamed one stays where it is.
                    Ok(Reply::Agent(agent)) if function == "added" || function == "cloned" => {
                        self.awaited = Some((computer, agent.id));
                        self.load(computer);
                    }
                    Ok(Reply::Agent(_) | Reply::Project(_) | Reply::Daemon(_) | Reply::CliUpdate { .. }) => {
                        self.load(computer)
                    }
                    _ => {}
                }
                self.tell_host(function, &serde_json::to_value(&result)?)?;
            }
            Event::Screen(id) | Event::Painted(id) if self.attached.as_ref().is_none_or(|a| a.id != id) => {
                return Ok(());
            }
            Event::Screen(_) => {
                self.attached.as_mut().unwrap().ready = true;
                return self.paint();
            }
            Event::Painted(_) => {
                self.attached.as_mut().unwrap().painting = false;
                return self.paint();
            }
            Event::Reattach(id) => {
                let Some(attached) = self.attached.as_ref().filter(|a| a.id == id) else { return Ok(()) };
                let known = self.computers.get(&attached.computer).filter(|c| c.error.is_none());
                let listed = known.and_then(|c| c.state.as_ref()).map(|s| &s.tabs);
                match listed {
                    Some(tabs) if tabs.iter().any(|t| t.terminal == Some(attached.terminal)) => {
                        self.watching = (!attached.control).then_some(attached.tab);
                        self.attached = None;
                    }
                    Some(_) => {}
                    None => self.reattach(id),
                }
            }
            Event::Link { epoch, state } => {
                self.linked(epoch, state)?;
                self.ask_devices();
                self.seek();
            }
            Event::State { computer, epoch, result } => {
                let Some(known) = self.computers.get_mut(&computer).filter(|c| c.epoch == epoch) else {
                    return Ok(());
                };
                let mut index = None;
                match result {
                    Ok(state) => {
                        if computer.is_none() && state.update.as_ref().is_none_or(|u| !u.running) {
                            self.installing = false;
                        }
                        // Also the CLI and addons change the index. An answer that left before a change
                        // of this client equals the last one, so it undoes nothing.
                        let last = known.state.as_ref().filter(|last| last.machines_error.is_none());
                        if computer.is_none()
                            && state.machines_error.is_none()
                            && last.map(|last| &last.machines) != Some(&state.machines)
                        {
                            let remotes =
                                state.machines.iter().filter(|m| m.kind == MachineKind::RemoteSw8shop);
                            index = Some(
                                remotes.filter_map(|m| Some((m.id, Entry::of(m.clone()).ok()?))).collect(),
                            );
                        }
                        let awaited = self.awaited.filter(|(owner, _)| *owner == computer).map(|(_, id)| id);
                        let project = state.projects.iter().find(|p| Some(p.id) == awaited);
                        let tab = state
                            .tabs
                            .iter()
                            .find(|t| awaited.is_some() && (Some(t.id) == awaited || t.terminal == awaited));
                        let gone = self.selected.is_some_and(|(owner, project)| {
                            owner == computer && state.project(project).is_none()
                        });
                        if let Some(project) = project {
                            self.selected = Some((computer, project.id));
                            self.overview = false;
                        } else if gone {
                            self.selected = None;
                        }
                        if let Some(tab) = tab {
                            self.tabs.insert((computer, tab.project), tab.id);
                            self.sections.insert((computer, tab.project), Section::Agents);
                        }
                        if project.is_some() || tab.is_some() {
                            self.awaited = None;
                        }
                        let selected = self.selected;
                        known.error = None;
                        // The lists are of another project than the window shows now.
                        if let Some((owner, project)) = selected
                            && owner == computer
                            && state.selected != Some(project)
                        {
                            known.load(Some(project));
                        }
                        known.state = Some(state);
                    }
                    Err(text) => known.error = Some(text),
                }
                if let Some(entries) = index {
                    self.entries = entries;
                    self.reconcile();
                }
                self.end_former(computer);
                self.redial(computer);
                self.ask_devices();
                self.go_back();
                self.check_panel()?;
            }
            Event::Kept { id, target, result } => self.kept(id, target, result)?,
            Event::LoginLeft { id, result } => {
                self.staying = result.is_err();
                self.keep(id, None)?;
            }
            Event::Reached { id, result } => self.reached(id, result),
            Event::Sought { id, result } => self.sought(id, result),
            Event::Ui { computer, project, addon, ui } => {
                let place = (computer, project);
                if self.opening.as_ref().is_none_or(|(at, id)| (at, id) != (&place, &addon))
                    || project.is_some_and(|project| self.selected != Some((computer, project)))
                {
                    return Ok(());
                }
                self.opening = None;
                match ui {
                    Ok(Reply::AddonUi(ui)) => self.open(computer, project, addon, ui)?,
                    Ok(_) => self.notice = Some(UNEXPECTED.into()),
                    Err(message) => self.notice = Some(message),
                }
            }
            Event::PanelMessage { panel, body } => {
                let Some(open) = self.panel.as_mut().filter(|p| p.id == panel) else { return Ok(()) };
                let RunAction { call, action, input } = match serde_json::from_str(&body)? {
                    PanelAsk::Run(run) => run,
                    PanelAsk::Reveal { reveal } => {
                        let place = (open.computer, open.project);
                        return self
                            .panel_path(place, &reveal)
                            .map_or(Ok(()), |path| self.surface.reveal(&path));
                    }
                    PanelAsk::Edit { call, edit } => {
                        let place = (open.computer, open.project);
                        let path = self.panel_path(place, &edit);
                        self.edit(path, Some((panel, call)));
                        return Ok(());
                    }
                    PanelAsk::Picture { picture, name, path } => {
                        let (id, proxy) = (Uuid::new_v4(), self.proxy.clone());
                        let asked = picture.find("/part/").map_or("", |at| &picture[at..]);
                        let done = Box::new(move |part: Part| {
                            let _ = proxy.send_event(Event::Picture { id, part });
                        });
                        open.held.push_back((asked.into(), None, done));
                        let place = (open.computer, open.project);
                        let path = path.and_then(|path| self.panel_path(place, &path));
                        self.tell_host("panelPicture", &json!({ "id": id, "name": name, "path": path }))?;
                        self.start_parts();
                        return Ok(());
                    }
                    PanelAsk::Browse { browse } => {
                        // The host page shows it first.
                        match open.computer {
                            Some(_) if browsable(&browse) => self.tell_host("panelLink", &json!(browse))?,
                            Some(_) => {}
                            None => self.browse(&browse),
                        }
                        return self.draw();
                    }
                    PanelAsk::Download { download } => {
                        // A question that is open stays as the user reads it.
                        let free =
                            !matches!(self.saving, Some(Saving { step: Step::Asked | Step::Runs(_), .. }))
                                && self.quiet_until.is_none_or(|until| Instant::now() >= until);
                        if !free || open.computer.is_none() || open.project.is_none() {
                            return Ok(());
                        }
                        let step = match download.check() {
                            Ok(()) => Step::Asked,
                            Err(e) => Step::Failed(e),
                        };
                        self.saving = Some(Saving {
                            id: Uuid::new_v4(),
                            panel,
                            computer: open.computer,
                            project: open.project,
                            addon: open.addon.clone(),
                            release: open.release.clone(),
                            wanted: download,
                            step,
                            stop: Arc::default(),
                        });
                        return self.tell_saving();
                    }
                    PanelAsk::OpenIn { call, open_in, path } => {
                        let place = (open.computer, open.project);
                        let opens = self.has_page(place, &open_in);
                        // Before the page goes.
                        self.surface.panel_script(panel, &format!("sw8Opened({call}, {opens})"), None)?;
                        return if opens { self.open_in(place, open_in, path) } else { Ok(()) };
                    }
                    PanelAsk::Pair { .. } if pairs((open.computer, open.project), self.adds_computers) => {
                        return self.tell_host("openForm", &Value::Null);
                    }
                    PanelAsk::Pair { .. } => return Ok(()),
                };
                if open.running == MOST_ACTIONS {
                    let busy = format!("busy: {MOST_ACTIONS} actions of this panel still run");
                    return open.answer(&*self.surface, call, Err(busy));
                }
                let Some(known) = self.computers.get(&open.computer) else {
                    return open.answer(&*self.surface, call, Err(NOT_CONNECTED.into()));
                };
                open.running += 1;
                let stop = daemon::Stop::default();
                if open.slow.contains(&action) {
                    open.stops.push((call, stop.clone()));
                }
                let request = Request::AddonRun {
                    project: open.project,
                    addon: open.addon.clone(),
                    action,
                    release: Some(open.release.clone()),
                    input,
                };
                let (connect, proxy) = (known.connect.clone(), self.proxy.clone());
                thread::spawn(move || {
                    let result = daemon::change_until(&connect, &request, &stop);
                    let _ = proxy.send_event(Event::ActionDone { panel, call, result });
                });
            }
            Event::PanelPart { panel, path, range, done } => {
                match self.panel.as_mut().filter(|p| p.id == panel) {
                    Some(open) => open.held.push_back((path, range, done)),
                    None => done(Part::failed(404, "The page is closed.")),
                }
                self.start_parts();
                return Ok(());
            }
            Event::FileMore(id) => return self.tell_host("fileMore", &json!(id)),
            Event::FileCopied(copied) => return self.file_copied(copied),
            Event::Edited { from: Some((panel, call)), result } => {
                if self.panel.as_ref().is_some_and(|p| p.id == panel) {
                    let problem = serde_json::to_string(&result.err())?;
                    self.surface.panel_script(panel, &format!("sw8Edited({call}, {problem})"), None)?;
                }
                return Ok(());
            }
            Event::Edited { from: None, result } => match result {
                Ok(()) => return Ok(()),
                Err(problem) => self.notice = Some(format!("VS Code did not open: {problem}")),
            },
            Event::Picture { id, part } => {
                let kind =
                    part.headers.iter().find(|(name, _)| *name == "Content-Type").map(|(_, kind)| kind);
                let kind = kind.filter(|kind| part.status == 200 && kind.starts_with("image/"));
                let data = kind.map(|kind| format!("data:{kind};base64,{}", STANDARD.encode(&part.body)));
                return self.tell_host("panelPictureRead", &json!({ "id": id, "data": data }));
            }
            Event::Saving { id, percent } => {
                if let Some(saving) = self.saving.as_mut().filter(|s| s.id == id) {
                    saving.step = Step::Runs(percent);
                    self.tell_saving()?;
                }
                return Ok(());
            }
            Event::Saved { id, result } => return self.saved(id, result),
            Event::PartRead { panel, part, done } => {
                done(part);
                if let Some(open) = self.panel.as_mut().filter(|p| p.id == panel) {
                    open.parts -= 1;
                }
                self.start_parts();
                return Ok(());
            }
            Event::ActionDone { panel, call, result } => {
                // The page gets the answers of its running actions before it gives its last one.
                if let Some(left) = self.leaving.iter_mut().find(|p| p.id == panel) {
                    left.running -= 1;
                    left.answer(&*self.surface, call, result)?;
                    return match left.running {
                        0 => left.ask_leave(&*self.surface, &self.proxy),
                        _ => Ok(()),
                    };
                }
                let Some(open) = self.panel.as_mut().filter(|p| p.id == panel) else { return Ok(()) };
                open.running -= 1;
                open.stops.retain(|(running, _)| *running != call);
                let (failed, computer) = (result.is_err(), open.computer);
                open.answer(&*self.surface, call, result)?;
                // Another client can have disabled the addon or chosen another release.
                if failed {
                    self.load(computer);
                }
            }
            Event::Left { panel, json } => {
                let Some(i) = self.leaving.iter().position(|p| p.id == panel) else { return Ok(()) };
                let left = self.leaving.remove(i);
                self.surface.panel_close(left.id);
                let last = serde_json::from_str::<String>(&json).ok();
                let Some(Leave { action, input }) =
                    last.and_then(|t| serde_json::from_str(&t).ok()).flatten()
                else {
                    return Ok(());
                };
                let Some(known) = self.computers.get(&left.computer) else {
                    self.notice = Some(format!("{}: {NOT_CONNECTED}", left.addon));
                    return self.draw();
                };
                let request = Request::AddonRun {
                    project: left.project,
                    addon: left.addon.clone(),
                    action,
                    release: Some(left.release),
                    input,
                };
                let (connect, proxy, addon) = (known.connect.clone(), self.proxy.clone(), left.addon);
                self.last_actions += 1;
                thread::spawn(move || {
                    let result = daemon::change(&connect, &request);
                    let _ = proxy.send_event(Event::LeaveDone { addon, result });
                });
            }
            Event::LeaveDone { addon, result } => {
                self.last_actions -= 1;
                if let Err(text) = result {
                    self.notice = Some(format!("{addon}: {text}"));
                }
            }
            Event::Call { id, told } => self.call_told(id, told)?,
            Event::CallAgain { id, computer, agent } => self.call_again(id, computer, agent),
            Event::CallUnreached(id) => self.unreached(id),
            Event::CallAnswered { open, attempt, result } => self.call_answered(open, attempt, result)?,
            Event::CallNow { id, result } => self.call_now(id, result),
            Event::CallRetry { id, attempt } => self.call_renew(id, attempt),
            Event::CallAlone { id, since } => self.call_alone(id, since),
            Event::CallLeft => self.last_actions -= 1,
            Event::Quit => return self.quit(),
            Event::AgentAnswered { computer, agent, terminal, question, result } => {
                let replied = match result {
                    Ok(Ok(_)) => Replied::Sent,
                    Ok(Err(e)) => Replied::Failed(e.message),
                    Err(text) => Replied::Failed(text),
                };
                self.replies.insert((agent, terminal, question), replied);
                self.load(computer);
            }
            Event::Probe { view, script, answer } => {
                let panel = self.panel.as_ref().map(|p| p.id);
                if matches!(view, View::Panel) && panel.is_none() {
                    let _ = answer.send(None);
                    return Ok(());
                }
                let done: Done = Box::new(move |text| drop(answer.send(Some(text))));
                return match panel.filter(|_| matches!(view, View::Panel)) {
                    Some(panel) => self.surface.panel_script(panel, &script, Some(done)),
                    None => self.surface.host(&script, Some(done)),
                };
            }
        }
        self.follow();
        self.check_providers();
        self.read_notices();
        self.draw()?;
        self.paint()
    }

    fn command(&mut self, command: Command) -> anyhow::Result<()> {
        let (computer, project, what, show, request) = match command {
            Command::UpdateCheck { computer } => {
                self.ask_update(computer, Request::UpdateCheck);
                return Ok(());
            }
            Command::UpdateInstall { computer, version, when } => {
                self.installing |= computer.is_none();
                self.ask_update(computer, Request::UpdateInstall { version, when: Some(when) });
                return Ok(());
            }
            Command::UpdateCancel { computer } => {
                self.ask_update(computer, Request::UpdateCancel);
                return Ok(());
            }
            Command::UpdateAuto { computer, on } => {
                self.ask_update(computer, Request::UpdateAuto { on });
                return Ok(());
            }
            Command::Refresh => {
                // The page also asks for this when it is ready for the first time, or again after its
                // process ended. A new session gives it the whole screen, not only the changed rows.
                self.drawn.clear();
                self.watching = self.attached.take().filter(|a| !a.control).map(|a| a.tab);
                self.read_chat(None);
                if self.computers.get(&None).is_some_and(|c| c.error.is_some()) && !self.installing {
                    self.start();
                }
                for known in self.computers.values_mut().filter(|known| !known.up()) {
                    if let Some(remote) = &mut known.remote {
                        remote.asked.clear();
                        remote.link.retry();
                    }
                }
                self.computers.keys().for_each(|computer| self.load(*computer));
                return Ok(());
            }
            Command::Select { computer, project, tab } => {
                (self.overview, self.awaited) = (false, None);
                if self.selected != Some((computer, project)) {
                    self.close()?;
                    self.selected = Some((computer, project));
                }
                if let Some(tab) = tab {
                    self.tabs.insert((computer, project), tab);
                    self.sections.insert((computer, project), Section::Agents);
                }
                self.load(computer);
                return Ok(());
            }
            Command::Open { addon, again } => {
                let place = match self.selected.filter(|_| !self.overview) {
                    Some((computer, project)) => {
                        self.sections.insert((computer, project), Section::Page);
                        (computer, Some(project))
                    }
                    None => {
                        self.show_global(Global::Page);
                        self.last_addon = Some(addon.clone());
                        (self.place, None)
                    }
                };
                if !again && self.shown_page(place) == Some(addon.as_str()) {
                    return Ok(());
                }
                let (computer, project) = place;
                let Some(known) = self.computers.get(&computer) else { return Ok(()) };
                // The page says that it is not connected, and opens the panel when it is.
                if project.is_none() && !known.up() {
                    return Ok(());
                }
                if project.is_some_and(|project| known.waits(project, Some(&addon))) {
                    return Ok(());
                }
                let (connect, proxy) = (known.connect.clone(), self.proxy.clone());
                self.close()?;
                self.opening = Some((place, addon.clone()));
                thread::spawn(move || {
                    let ui = daemon::change(&connect, &Request::AddonUi { project, addon: addon.clone() });
                    let _ = proxy.send_event(Event::Ui { computer, project, addon, ui });
                });
                return Ok(());
            }
            Command::AgentAnswer { computer, agent, question, answers } => {
                let Some(known) = self.computers.get(&computer) else { return Ok(()) };
                let tab = known.state.as_ref().and_then(|s| s.tabs.iter().find(|t| t.id == agent));
                let Some(terminal) = tab.map(|t| t.terminal) else { return Ok(()) };
                let key = (agent, terminal, question.clone());
                if matches!(self.replies.get(&key), Some(Replied::Sending | Replied::Sent)) {
                    return Ok(());
                }
                self.replies.insert(key, Replied::Sending);
                let (connect, proxy) = (known.connect.clone(), self.proxy.clone());
                thread::spawn(move || {
                    // Once: the CLI can have taken it before the reply was lost.
                    let request = Request::AgentAnswer { agent, question: question.clone(), answers };
                    let result = daemon::try_change(&connect, &request);
                    let _ = proxy.send_event(Event::AgentAnswered {
                        computer,
                        agent,
                        terminal,
                        question,
                        result,
                    });
                });
                return self.draw();
            }
            Command::QuestionLink { computer, agent, question } => {
                let state = self.computers.get(&computer).and_then(|c| c.state.as_ref());
                let asked =
                    state.and_then(|s| s.tabs.iter().find(|t| t.id == agent)).and_then(|t| t.agent.as_ref());
                let link = asked
                    .and_then(|a| a.questions.iter().find(|q| q.id == question))
                    .and_then(|q| q.link.clone())
                    .filter(|link| link.starts_with("https://"));
                if let Some(link) = link
                    && let Err(e) = self.surface.open_link(&link)
                {
                    self.notice = Some(format!("The browser did not open: {e:#}"));
                }
                return Ok(());
            }
            Command::Area { area } => {
                self.area = area;
                return self.layout();
            }
            Command::Section { section } => {
                self.overview = section.is_none();
                self.global = Global::Projects;
                if self.overview {
                    // The user can have installed or signed in to one meanwhile.
                    self.create.asked = false;
                }
                if let (Some(section), Some(selected)) = (section, self.selected) {
                    self.sections.insert(selected, section);
                    let (computer, project) = selected;
                    let shown = self.computers.get(&computer).and_then(|c| c.shows(project));
                    if section == Section::Addons
                        && shown.is_some_and(|s| s.selections.iter().any(|s| s.missing))
                    {
                        self.ask_official(computer);
                    }
                }
                return Ok(());
            }
            Command::Fold { key, open } => {
                if open {
                    self.open.insert(key)
                } else {
                    self.open.remove(&key)
                };
                let file = self.home.0.join("sidebar.json");
                if let Err(e) = std::fs::write(&file, serde_json::to_vec(&self.open)?) {
                    self.notice = Some(format!("cannot save {}: {e}", file.display()));
                }
                return Ok(());
            }
            Command::Global { view } => {
                self.show_global(view);
                return Ok(());
            }
            Command::Computer { computer } => {
                self.place = computer;
                let state = self.computers.get(&computer).and_then(|c| c.state.as_ref());
                let mut pages = state
                    .into_iter()
                    .flat_map(|s| &s.installed)
                    .filter(|a| a.computer.is_some())
                    .map(|a| &a.id);
                let addon = match self.last_tab {
                    None => pages.next(),
                    Some(Global::Page) => pages.find(|id| Some(*id) == self.last_addon.as_ref()),
                    Some(_) => None,
                };
                if let Some(addon) = addon.cloned() {
                    // Else it opens in the project that is open.
                    self.overview = true;
                    return self.command(Command::Open { addon, again: false });
                }
                self.show_global(
                    self.last_tab.filter(|tab| *tab == Global::Settings).unwrap_or(Global::Addons),
                );
                return Ok(());
            }
            Command::FormClosed => {
                if let Some(stop) = self.connecting.take() {
                    stop.stop();
                }
                return match self
                    .panel
                    .as_ref()
                    .filter(|p| pairs((p.computer, p.project), self.adds_computers))
                {
                    Some(panel) => self.surface.panel_script(panel.id, "sw8Paired()", None),
                    None => Ok(()),
                };
            }
            Command::AddonUse { computer, addon } => {
                let id = addon.clone();
                let done = move |result| Event::AddonUse { computer, addon: id, result };
                if !self.ask(computer, Request::AddonUse { addon: addon.clone() }, done) {
                    return self.tell_host(
                        "addonUse",
                        &json!({ "computer": computer, "addon": addon, "Err": NOT_CONNECTED }),
                    );
                }
                return Ok(());
            }
            Command::AddonUninstall { computer, addon, everywhere } => {
                let id = addon.clone();
                let request = Request::AddonUninstall { addon: addon.clone(), everywhere: Some(everywhere) };
                let done = move |result| Event::Uninstalled { computer, addon: id, result };
                if !self.ask(computer, request, done) {
                    return self.tell_host(
                        "uninstalled",
                        &json!({ "computer": computer, "addon": addon, "Err": NOT_CONNECTED }),
                    );
                }
                return Ok(());
            }
            Command::Place { computer } => {
                self.place = computer;
                return Ok(());
            }
            Command::AddonDownload { computer, addon } => {
                if self.downloading.contains(&(computer, addon.clone())) {
                    return Ok(());
                }
                let request = Request::AddonDownload { addon: addon.clone() };
                let key = (computer, addon.clone());
                if self.ask(computer, request, move |result| Event::Downloaded { computer, addon, result }) {
                    self.downloading.insert(key);
                } else {
                    self.notice = Some(NOT_CONNECTED.into());
                }
                return Ok(());
            }
            Command::AddonSetup { computer, addon } => {
                self.set_up(computer, addon);
                return Ok(());
            }
            Command::SheetOpen { link } => {
                // It can have changed since the user read it.
                if self.sheet.as_ref().and_then(Sheet::link) == Some(&link)
                    && let Err(e) = self.surface.open_link(&link)
                {
                    self.notice = Some(format!("The browser did not open: {e:#}"));
                }
                return Ok(());
            }
            Command::SheetSend { answer } => {
                if let Some(sheet) = &mut self.sheet {
                    sheet.send(answer);
                }
                return Ok(());
            }
            Command::SheetClose => {
                if let Some(sheet) = self.sheet.take() {
                    let (computer, proxy) = (sheet.computer, self.proxy.clone());
                    self.closing = sheet.close(move || drop(proxy.send_event(Event::SheetClosed(computer))));
                }
                return Ok(());
            }
            Command::Size { size } => {
                self.size = Some(size);
                if let Some(attached) = &self.attached {
                    attached.session.resize(size);
                }
                return Ok(());
            }
            Command::CreateComputer { computer } => {
                self.move_draft(computer);
                return Ok(());
            }
            Command::CreateCheck => {
                (self.create.providers, self.create.asked) = (None, false);
                return Ok(());
            }
            Command::DraftOpen { computer, draft } => {
                // From anywhere: at launch, in Settings or in a project.
                (self.overview, self.global) = (true, Global::Projects);
                if self.create.open.as_ref().is_some_and(|o| o.id == draft) {
                    return Ok(());
                }
                let Some(connect) =
                    self.computers.get(&computer).filter(|c| c.up()).map(|c| c.connect.clone())
                else {
                    self.notice = Some(NOT_CONNECTED.into());
                    return Ok(());
                };
                self.start_draft(computer);
                self.create.open = Some(Open::new(draft, computer, true, connect, self.proxy.clone()));
                return Ok(());
            }
            Command::DraftTitle { computer, draft, title } => {
                let request = Request::DraftTitle { draft: Some(draft), title };
                return self.form(computer, "renameDone", request);
            }
            Command::DraftDelete { computer, draft } => {
                // Through its own queue, so that a save of it never comes after the delete.
                if let Some(mut open) = self.create.open.take_if(|o| o.id == draft) {
                    open.delete();
                    return Ok(());
                }
                if !self.ask(computer, Request::DraftDelete { draft }, Event::DraftDeleted) {
                    self.notice = Some(NOT_CONNECTED.into());
                }
                return Ok(());
            }
            Command::DraftClose => {
                self.create.open = None;
                return Ok(());
            }
            Command::DraftText { text, draft } => {
                // The box of a draft's agent writes only into that draft.
                if draft.is_some() && self.create.open.as_ref().is_none_or(|o| Some(o.id) != draft) {
                    return Ok(());
                }
                if let Some(open) = self.draft() {
                    // The message box of its agent has it now, and the user decides.
                    (open.unsent.text, open.posting) = (text, false);
                    open.edit(false);
                }
                return Ok(());
            }
            Command::DraftPick => {
                if self.create.computer.is_some() {
                    return Ok(());
                }
                return self.pick(true, |paths| Command::DraftPaths { paths });
            }
            Command::ProjectsFolder { computer, path } => {
                return self.form(computer, "projectsFolder", Request::ProjectsFolder { path });
            }
            Command::Notifications { on } => {
                if self.cli.is_some() {
                    return self.form(None, "notified", Request::Notifications { on });
                }
                let off = self.home.0.join(NOTICES_OFF);
                let changed = if on { std::fs::remove_file(&off) } else { std::fs::write(&off, "") };
                let answer = match changed {
                    Err(e) if !(on && e.kind() == std::io::ErrorKind::NotFound) => {
                        json!({ "Err": format!("cannot change {}: {e}", off.display()) })
                    }
                    _ => json!({ "Ok": { "daemon": { "notifications": on } } }),
                };
                // Turned on, it asks the system again.
                self.notices.asked &= !on;
                return self.tell_host("notified", &answer);
            }
            Command::Discovery { computer, on } => {
                return self.form(computer, "discovered", Request::Discovery { on });
            }
            Command::StartAtLogin { computer, on } => {
                return self.form(computer, "startsAtLogin", Request::StartAtLogin { on });
            }
            Command::NoticeOpen { id } => {
                let Some(item) = self.notices.list.iter_mut().find(|item| item.id == id) else {
                    return Ok(());
                };
                item.opened = true;
                let (computer, notice) = (item.computer, item.notice.clone());
                return self.open_notice(computer, &notice);
            }
            Command::NoticePicture { id } => {
                return self.tell_host("noticePicture", &self.notices.picture(id));
            }
            Command::NoticesClear => {
                self.notices.clear();
                self.global = Global::Blank;
                return Ok(());
            }
            Command::Listing { on } => {
                self.listing = on;
                return Ok(());
            }
            Command::AgentsRun { what, agents } => {
                let size = self.start_size();
                for Chosen { computer, agent, name } in agents {
                    let request = match what {
                        Run::Start => Request::AgentStart { agent, size, new: false },
                        Run::Stop => Request::AgentStop { agent },
                        Run::Restart => Request::AgentRestart { agent },
                        Run::Archive => Request::AgentArchive { agent },
                        Run::Unarchive => Request::AgentUnarchive { agent, name: None },
                    };
                    let refused = name.clone();
                    if !self.ask(computer, request, move |result| Event::Ran { computer, name, result }) {
                        let (name, result) = (refused, Err(NOT_CONNECTED.into()));
                        let _ = self.proxy.send_event(Event::Ran { computer, name, result });
                    }
                }
                return Ok(());
            }
            Command::Models { seq, computer } => {
                return self.listed("models", seq, computer, Request::Planners);
            }
            Command::AgentSet { seq, computer, agent, model, effort } => {
                let request = Request::ChatSet {
                    agent,
                    model: Some(model),
                    effort: Some(effort),
                    permission: None,
                    auto_compact: None,
                };
                return self.listed("switched", seq, computer, request);
            }
            Command::AgentCompact { seq, computer, agent } => {
                let request = Request::AgentCompact { agent, instructions: None };
                return self.listed("contexted", seq, computer, request);
            }
            Command::AgentClear { seq, computer, agent, back } => {
                return self.listed("contexted", seq, computer, Request::AgentClear { agent, back });
            }
            Command::AutoCompact { seq, computer, agent, limit } => {
                let request = Request::ChatSet {
                    agent,
                    model: None,
                    effort: None,
                    permission: None,
                    auto_compact: Some(limit),
                };
                return self.listed("limited", seq, computer, request);
            }
            Command::FolderList { computer, path, seq } => {
                return self.listed("folder", seq, computer, Request::FolderList { path });
            }
            Command::Conversations { seq, computer, folder } => {
                return self.listed("conversations", seq, computer, Request::Conversations { folder });
            }
            Command::ChatFile { computer, agent, path, seq } => {
                return self.listed("chatFile", seq, computer, Request::ChatFile { agent, path });
            }
            Command::DraftPaths { paths } => {
                self.add_paths(paths, false);
                return Ok(());
            }
            Command::DraftChoose { provider, model, effort } => {
                if let Some(open) = self.draft() {
                    (open.unsent.provider, open.unsent.model, open.unsent.effort) = (provider, model, effort);
                    open.edit(true);
                }
                return Ok(());
            }
            Command::DraftVoice => {
                if let Some(open) = self.draft() {
                    open.start_voice();
                }
                return Ok(());
            }
            Command::DraftSend => {
                if let Some(open) = &mut self.create.open {
                    open.send();
                }
                return Ok(());
            }
            Command::DraftApprove { revision } => {
                if let Some(open) = &mut self.create.open {
                    open.create(revision);
                }
                return Ok(());
            }
            Command::DraftEdit { seq, revision, proposal } => {
                if let Some(open) = &mut self.create.open {
                    open.save_proposal(seq, revision, proposal);
                }
                return Ok(());
            }
            Command::DraftSuggestion { revision, accept } => {
                if let Some(open) = &mut self.create.open {
                    open.suggestion(revision, accept);
                }
                return Ok(());
            }
            Command::OpenPick => {
                return self.pick(false, |mut paths| Command::ProjectOpen {
                    computer: None,
                    path: paths.pop().unwrap_or_default(),
                });
            }
            // Only a project opens here. A planner never starts from this.
            Command::ProjectOpen { computer, path } => {
                if !self.ask(computer, Request::ProjectOpen { path }, move |result| Event::Opened {
                    computer,
                    result,
                }) {
                    self.notice = Some(NOT_CONNECTED.into());
                }
                return Ok(());
            }
            Command::AgentProviders { computer, project } => {
                self.form(computer, "planners", Request::Planners)?;
                return self.form(computer, "providers", Request::AgentProviders { project });
            }
            Command::MessageSave { seq, computer, agent, revision, text } => {
                return self.listed(
                    "messageSaved",
                    seq,
                    computer,
                    Request::MessageSave { agent, revision, text },
                );
            }
            Command::Call { computer, agent } => {
                self.call(None, computer, agent);
                return Ok(());
            }
            Command::CallTold { id, told } => return self.call_told(id, told),
            Command::CallMute { on } => return self.on_call(|surface, id| surface.call_mute(id, on)),
            Command::CallHold { on } => return self.on_call(|surface, id| surface.call_hold(id, on)),
            Command::CallOutput => return self.on_call(|surface, id| surface.call_output(id)),
            Command::HangUp => {
                self.hang_up();
                return Ok(());
            }
            Command::CallPage => {
                self.call_page();
                return Ok(());
            }
            Command::DictateReady { computer, agent } => {
                if let Some(known) = self.computers.get(&computer).filter(|c| c.up()) {
                    let connect = known.connect.clone();
                    // Without it only the text comes later, so an error is nothing to show.
                    thread::spawn(move || drop(daemon::change(&connect, &Request::DictateReady { agent })));
                }
                return Ok(());
            }
            Command::RecordStart { computer, agent, name } => {
                // One that waits for the user stays.
                if self.recording.is_none() {
                    match Recording::begin(&self.home, computer, agent, name) {
                        Ok(recording) => self.recording = Some(recording),
                        Err(e) => self.notice = Some(format!("The recording cannot be kept: {e}")),
                    }
                }
                return Ok(());
            }
            Command::RecordPiece { audio } => {
                if let Some(Err(e)) = self.recording.as_mut().map(|recording| recording.add(&audio)) {
                    self.notice = Some(format!("A part of the recording is lost: {e}"));
                }
                return Ok(());
            }
            Command::RecordSend => {
                self.send_recording();
                return Ok(());
            }
            Command::RecordCancel => {
                if let Some(recording) = self.recording.take() {
                    recording.remove();
                }
                return Ok(());
            }
            Command::CliUpdate { computer, provider, when } => {
                return self.form(computer, "cliUpdated", Request::CliUpdate { provider, when });
            }
            Command::CliCancel { computer, provider } => {
                return self.form(computer, "cliUpdated", Request::CliCancel { provider });
            }
            Command::DictateRetry { computer, agent, id } => {
                return self.form(computer, "dictated", Request::DictateRetry { agent, id });
            }
            Command::DictateDiscard { computer, agent, id } => {
                return self.form(computer, "dictated", Request::DictateDiscard { agent, id });
            }
            Command::FilesPick { computer, agent, folder } => {
                return self.pick(!folder, move |paths| Command::FilesAdd { computer, agent, paths });
            }
            Command::FilesAdd { computer, agent, paths } => return self.add_files(computer, agent, paths),
            Command::FileCopy { computer, agent, id, name, size } => {
                return self.copy_from_page(computer, agent, id, name, size);
            }
            Command::FilePiece { id, data } => {
                self.file_piece(id, data.as_deref());
                return Ok(());
            }
            Command::FileAgain { id } => return self.copy_again(id),
            Command::FileRemove { computer, agent, id } => return self.remove_file(computer, agent, id),
            Command::DownloadStart { id } => return self.start_download(id),
            Command::DownloadStop => {
                if let Some(saving) = self.saving.take() {
                    saving.stop.store(true, Ordering::Relaxed);
                    if matches!(saving.step, Step::Asked) {
                        self.quiet_until = Some(Instant::now() + Duration::from_secs(2));
                    }
                }
                return self.tell_saving();
            }
            Command::DownloadShow => {
                if let Some(Saving { step: Step::Saved(path), .. }) = &self.saving {
                    self.surface.reveal(path)?;
                }
                return Ok(());
            }
            Command::Browse { url } => {
                self.browse(&url);
                return self.draw();
            }
            Command::OpenFile { computer, project, path } => {
                let place = (computer, Some(project));
                if self.has_page(place, FILES) {
                    return self.open_in(place, FILES.into(), path);
                }
                match self.panel_path(place, &path).filter(|_| self.surface.reveals().is_some()) {
                    Some(path) => self.surface.reveal(&path)?,
                    None => self.notice = Some("Turn on Files under Addons to open this file here.".into()),
                }
                return self.draw();
            }
            Command::Reveal { path } => {
                if let Err(e) = self.surface.reveal(&path) {
                    self.notice = Some(format!("The file did not show: {e:#}"));
                }
                return Ok(());
            }
            Command::Edit { path } => {
                self.edit(Some(path), None);
                return Ok(());
            }
            Command::PictureClosed => {
                if let Some(open) = &self.panel {
                    self.surface.panel_focus(open.id);
                }
                return Ok(());
            }
            Command::MicrophoneSettings => {
                if let Err(e) = self.surface.open_link(MICROPHONE_SETTINGS) {
                    self.notice = Some(format!("The settings did not open: {e:#}"));
                }
                return Ok(());
            }
            Command::ChatSend { computer, agent, call, text, files, revision } => {
                // The same id twice sends nothing. The client never sends it twice.
                let request =
                    Request::ChatSend { agent, id: Uuid::new_v4().to_string(), text, files, revision };
                if !self.ask(computer, request, move |result| Event::ChatSent { call, result }) {
                    self.tell_host("chatSent", &json!({ "call": call, "error": NOT_CONNECTED }))?;
                }
                return Ok(());
            }
            Command::ChatHistory { seq, computer, agent, before, around, after } => {
                let request = Request::ChatHistory { agent, before, count: 20, around, after };
                return self.listed("chatHistory", seq, computer, request);
            }
            Command::SendNow { seq, computer, agent } => {
                let request = Request::ChatInterrupt { agent, send_now: true };
                return self.listed("sentNow", seq, computer, request);
            }
            Command::ProjectContinue { computer, project, on } => {
                return self.form(computer, "continued", Request::ProjectContinue { project, on });
            }
            Command::Search { seq, computer, project, agents, text, skip } => {
                let request = Request::AgentSearch { project, agents, text, tools: false, skip, count: 20 };
                return self.listed("found", seq, computer, request);
            }
            Command::AgentAdd { computer, project, name, provider, model, effort, folder, conversation } => {
                return self.form(
                    computer,
                    "added",
                    Request::AgentAdd { project, name, provider, model, effort, folder, conversation },
                );
            }
            Command::AgentFolder { computer, agent, folder } => {
                return self.form(computer, "folderDone", Request::AgentFolder { agent, folder });
            }
            Command::AgentClone { computer, agent, name } => {
                return self.form(computer, "cloned", Request::AgentClone { agent, name });
            }
            Command::Usage { seq, computer } => {
                return self.listed("usage", seq, computer, Request::Usage);
            }
            Command::AgentRename { computer, agent, name } => {
                return self.form(computer, "renameDone", Request::AgentRename { agent, name });
            }
            Command::AgentUnarchive { computer, agent, name } => {
                return self.form(
                    computer,
                    "renameDone",
                    Request::AgentUnarchive { agent, name: Some(name) },
                );
            }
            Command::ProjectRename { computer, project, name } => {
                return self.form(computer, "renameDone", Request::ProjectRename { project, name });
            }
            Command::Attach => {
                (self.attached, self.watching) = (None, None);
                return Ok(());
            }
            Command::Input { session, input } => return self.input(session, input),
            Command::Devices { seq } => {
                // Without an answer the form is as it is without Tailscale.
                self.ask(None, Request::Devices, move |result| Event::Listed {
                    function: "devices",
                    seq,
                    result,
                });
                return Ok(());
            }
            Command::MachineConnect { seq, target, expects } => {
                let stop = daemon::Stop::default();
                self.connecting = Some(stop.clone());
                let Some(owner) = self.computers.get(&None).filter(|c| c.up()) else {
                    return self.tell_host("connected", &json!({ "seq": seq, "Err": NOT_CONNECTED }));
                };
                let (connect, proxy) = (owner.connect.clone(), self.proxy.clone());
                let request = Request::MachineConnect { target, expects };
                thread::spawn(move || {
                    let result = daemon::change_until(&connect, &request, &stop);
                    proxy.send_event(Event::Listed { function: "connected", seq, result })
                });
                return Ok(());
            }
            Command::Logins { seq, computer } => {
                return self.listed("logins", seq, computer, Request::Logins);
            }
            Command::LoginRemove { key } => {
                return self.form(None, "accessChanged", Request::LoginRemove { key });
            }
            Command::Connect { computer, target } => {
                self.identify(computer, &target);
                return Ok(());
            }
            Command::AddComputer { other } => {
                self.surface.add_computer(other);
                self.search_devices();
                return Ok(());
            }
            Command::Privacy => {
                self.surface.privacy();
                return Ok(());
            }
            Command::AddComputerClosed => {
                self.search = None;
                return Ok(());
            }
            Command::CancelConnect => {
                self.form = Form::Idle;
                return Ok(());
            }
            Command::Forget { computer } => {
                // A phone takes its key away there first, while it still can.
                if let Some(key) = self.key.clone()
                    && self.ask(Some(computer), Request::LoginLeave { key }, move |result| Event::LoginLeft {
                        id: computer,
                        result: result.map(drop),
                    })
                {
                    return Ok(());
                }
                return self.keep(computer, None);
            }
            Command::Power { computer, project, on: true } => {
                (computer, project, None, false, Request::ProjectOn { project })
            }
            Command::Power { computer, project, on: false } => {
                (computer, project, None, false, Request::ProjectOff { project })
            }
            Command::ProjectDelete { computer, project, trash } => {
                (computer, project, None, false, Request::ProjectDelete { project, trash })
            }
            Command::Enable { computer, project, addon, on } => {
                let what = Some(addon.clone());
                let request = match on {
                    true => Request::AddonAdd { project, addon },
                    false => Request::AddonRemove { project, addon },
                };
                (computer, project, what, false, request)
            }
            Command::AddonRefuse => {
                self.foreign = None;
                return Ok(());
            }
            Command::AddonInstall { project, addon, path: None, .. } => {
                return self.pick(false, move |mut paths| Command::AddonInstall {
                    project,
                    addon: addon.clone(),
                    path: paths.pop(),
                    agreed: None,
                });
            }
            Command::AddonInstall { project, addon, path: Some(path), agreed } => {
                match &mut self.foreign {
                    Some(foreign) if agreed.is_some() => foreign.problem = None,
                    _ => self.foreign = None,
                }
                let what = Some(addon.clone());
                let request = Request::AddonInstall { path, agreed, addon: Some(addon) };
                (None, project, what, false, request)
            }
            Command::AgentStart { computer, project, agent, new } => {
                let size = self.start_size();
                (computer, project, Some(agent.to_string()), false, Request::AgentStart { agent, size, new })
            }
            Command::AgentStop { computer, project, agent } => {
                (computer, project, Some(agent.to_string()), false, Request::AgentStop { agent })
            }
            Command::ChatInterrupt { computer, project, agent } => (
                computer,
                project,
                Some(agent.to_string()),
                false,
                Request::ChatInterrupt { agent, send_now: false },
            ),
            Command::ChatSet { computer, project, agent, model, effort, permission } => {
                let request = Request::ChatSet { agent, model, effort, permission, auto_compact: None };
                (computer, project, Some(agent.to_string()), false, request)
            }
            Command::AgentView { computer, project, agent, terminal: true } => {
                self.terminal_view.insert(agent);
                self.returning.remove(&agent);
                let request = Request::AgentTake { agent, size: self.start_size() };
                (computer, project, Some(agent.to_string()), false, request)
            }
            Command::AgentView { computer, project, agent, terminal: false } => {
                self.terminal_view.remove(&agent);
                self.returning.insert(agent, (computer, project));
                self.go_back();
                return Ok(());
            }
            Command::AgentRestart { computer, project, agent } => {
                (computer, project, Some(agent.to_string()), false, Request::AgentRestart { agent })
            }
            Command::AgentFavorite { computer, project, agent, favorite } => (
                computer,
                project,
                Some(agent.to_string()),
                false,
                Request::AgentFavorite { agent, favorite },
            ),
            Command::AgentMove { computer, project, agent, before } => {
                (computer, project, Some(agent.to_string()), false, Request::AgentMove { agent, before })
            }
            Command::AgentRemove { computer, project, agent } => {
                (computer, project, Some(agent.to_string()), false, Request::AgentRemove { agent })
            }
            Command::AgentControl { computer, project, agent, control } => {
                let size = self.start_size();
                let request = Request::AgentControl { agent, control, size };
                (computer, project, Some(agent.to_string()), true, request)
            }
        };
        match self.computers.get_mut(&computer) {
            Some(owner) => owner.change(computer, project, what, show, request, &self.proxy),
            None => self.notice = Some(NOT_CONNECTED.into()),
        }
        Ok(())
    }

    /// A new, empty draft there. The open one stays saved.
    fn start_draft(&mut self, computer: ComputerId) {
        self.create.open = None;
        if computer != self.create.computer {
            (self.create.computer, self.create.providers, self.create.asked) = (computer, None, false);
        }
    }

    /// The open draft, or a new one on the chosen computer.
    fn draft(&mut self) -> Option<&mut Open> {
        if self.create.open.is_none() {
            let computer = self.create.computer;
            let Some(connect) = self.computers.get(&computer).map(|c| c.connect.clone()) else {
                self.notice = Some(NOT_CONNECTED.into());
                return None;
            };
            let mut open = Open::new(Uuid::new_v4(), computer, false, connect, self.proxy.clone());
            open.default_planner(self.create.providers.as_deref().unwrap_or_default());
            self.create.open = Some(open);
        }
        self.create.open.as_mut()
    }

    /// Until its conversation begins a draft can go to another computer. Its typed text goes along.
    fn move_draft(&mut self, computer: ComputerId) {
        if self.create.open.as_ref().is_some_and(|o| o.talking()) || computer == self.create.computer {
            return;
        }
        let text = self.create.open.take().map(|mut old| {
            if old.saved {
                old.delete();
            }
            std::mem::take(&mut old.unsent.text)
        });
        self.start_draft(computer);
        if let Some(text) = text.filter(|t| !t.trim().is_empty())
            && let Some(open) = self.draft()
        {
            open.unsent.text = text;
            open.edit(true);
        }
    }

    /// `dropped`: they come from this computer, so they fit only a draft of this computer.
    fn add_paths(&mut self, paths: Vec<PathBuf>, dropped: bool) {
        if dropped && self.create.computer.is_some() {
            let name = self.name(self.create.computer).unwrap_or("that computer");
            self.notice = Some(format!(
                "Files of this computer can't go to a draft on {name}. Type a path there instead."
            ));
            return;
        }
        // Into the field that the page shows, where the user goes on writing.
        if let Err(e) = self.tell_host("paths", &json!(draft::quoted(&paths))) {
            self.notice = Some(format!("{e:#}"));
        }
    }

    fn show_global(&mut self, view: Global) {
        (self.overview, self.global) = (true, view);
        self.create.asked = false;
        if matches!(view, Global::Page | Global::Addons | Global::Settings) {
            self.last_tab = Some(view);
        }
        if view == Global::Addons {
            self.ask_official(self.place);
        }
    }

    /// Asks what can plan on the chosen computer, only when the user can see the answer.
    fn check_providers(&mut self) {
        // This computer, or without a daemon of its own the first one that the user connected.
        let here = self.computers.keys().next().copied().flatten();
        if !self.computers.contains_key(&self.place) {
            self.place = here;
        }
        let Some(known) = self.computers.get(&self.create.computer) else {
            // Forgotten, or not there yet.
            return self.start_draft(here);
        };
        let ready = known.up() && known.state.is_some();
        if self.create.asked || !ready || !(self.overview || self.selected.is_none()) {
            return;
        }
        self.create.asked = true;
        let (computer, connect, proxy) = (self.create.computer, known.connect.clone(), self.proxy.clone());
        thread::spawn(move || {
            let result =
                daemon::try_change(&connect, &Request::Planners).and_then(|r| r.map_err(|e| e.message));
            let _ = proxy.send_event(Event::Providers { computer, result });
        });
    }

    /// Opens the new project at its lead. The daemon starts its agents, and the lead waits for the
    /// user, with the first task unsent in its message box.
    fn created(
        &mut self,
        computer: ComputerId,
        project: ProjectId,
        lead: Option<AgentId>,
        proposal: Option<Proposal>,
    ) {
        self.awaited = Some((computer, project));
        self.sections.insert((computer, project), Section::Agents);
        if let Some(lead) = lead {
            self.tabs.insert((computer, project), lead);
            if let Some(proposal) = proposal {
                self.offers.insert(lead, proposal.first_task);
            }
        }
        self.load(computer);
    }

    /// The daemon does not end a CLI that works, so the word of the user waits here for the end of the turn.
    fn go_back(&mut self) {
        let mut waits = std::mem::take(&mut self.returning);
        waits.retain(|&agent, &mut (computer, project)| {
            let Some(known) = self.computers.get_mut(&computer) else { return false };
            let what = Some(agent.to_string());
            if !known.up() || known.waits(project, what.as_deref()) {
                return true;
            }
            let Some(tab) = known.state.iter().flat_map(|s| &s.tabs).find(|t| t.id == agent) else {
                return false;
            };
            let runs = tab.agent.as_ref().is_some_and(|a| a.taken && a.state == AgentState::Running);
            if runs && tab.status.as_ref().is_some_and(|s| s.state == "working") {
                return true;
            }
            known.change(computer, project, what, false, Request::AgentRelease { agent }, &self.proxy);
            false
        });
        self.returning = waits;
    }

    /// Sends a request that can take a minute, so it waits like a change. False: not connected.
    fn ask(
        &self,
        computer: ComputerId,
        request: Request,
        done: impl FnOnce(Result<Reply, String>) -> Event + Send + 'static,
    ) -> bool {
        let Some(owner) = self.computers.get(&computer).filter(|c| c.up()) else { return false };
        let (connect, proxy) = (owner.connect.clone(), self.proxy.clone());
        thread::spawn(move || drop(proxy.send_event(done(daemon::change(&connect, &request)))));
        true
    }

    /// The page of an addon for this computer, unless one is open.
    fn set_up(&mut self, computer: ComputerId, addon: String) {
        let connect = self.computers.get(&computer).map(|c| c.connect.clone());
        let Some(connect) = connect.filter(|_| self.sheet.is_none()) else { return };
        self.last_sheet += 1;
        self.sheet = Some(Sheet::open(
            self.last_sheet,
            computer,
            addon,
            self.closing.take(),
            connect,
            self.proxy.clone(),
        ));
    }

    fn send_recording(&mut self) {
        let Some(recording) = self.recording.as_mut().filter(|recording| !recording.sending) else { return };
        let (computer, agent, id) = recording.aim();
        let Some(known) = self.computers.get(&computer).filter(|c| c.up()) else {
            recording.problem = Some(NOT_SENT.into());
            return;
        };
        let audio = match recording.wav() {
            Ok(audio) => audio,
            Err(e) => return recording.problem = Some(format!("Its file cannot be read: {e}")),
        };
        (recording.sending, recording.problem) = (true, None);
        // With a login of its own, so that nothing else waits behind it.
        let connect =
            known.remote.as_ref().map_or_else(|| known.connect.clone(), |remote| remote.link.alone());
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            let bytes = audio.len();
            // The daemon takes the same id only once, so the user can always try again.
            let result = daemon::try_large(&connect, &Request::Dictate { agent, id, audio }, bytes)
                .and_then(|answer| answer.map_err(|refused| refused.message))
                .map(drop)
                .map_err(|e| format!("Not sent. {e}"));
            let _ = proxy.send_event(Event::Recorded { id, result });
        });
    }

    /// The switch of this device. A phone has no daemon and keeps its own.
    fn notifies(&self) -> bool {
        match self.cli {
            Some(_) => {
                let state = self.computers.get(&None).and_then(|c| c.state.as_ref());
                state.is_some_and(|s| s.notifications)
            }
            None => !self.home.0.join(NOTICES_OFF).exists(),
        }
    }

    /// Reads the notices of the connected computers while the switch is on and the system has answered.
    fn read_notices(&mut self) {
        let on = self.notifies();
        let up = |(id, c): (&ComputerId, &Computer)| {
            (c.state.is_some() && c.up()).then(|| (*id, c.epoch, c.connect.clone()))
        };
        let from: Vec<_> = self.computers.iter().filter(|_| on).filter_map(up).collect();
        if !from.is_empty() && !std::mem::replace(&mut self.notices.asked, true) {
            self.surface.allow_notices();
        }
        let from = if self.notices.allowed.is_some() { from } else { vec![] };
        self.notices.read(from, &notices::folder(&self.home.0), &self.proxy);
    }

    fn notified(
        &mut self,
        computer: ComputerId,
        waited: bool,
        mut notices: Vec<(Notice, Option<PathBuf>)>,
    ) -> anyhow::Result<()> {
        if !waited {
            notices.retain(|(notice, _)| !notice.from.as_ref().is_some_and(|from| self.sees(computer, from)));
        }
        let burst = !waited && notices.len() > notices::BURST;
        let shows = self.notices.allowed == Some(true);
        if !waited && !burst && shows {
            for (notice, image) in notices {
                let id = self.notices.id();
                let (title, text) = (self.notice_title(computer, &notice), notice.text.clone());
                self.notices.shown.insert(id, Some((computer, notice)));
                self.surface.notify(SystemNotice { id, title, text, image })?;
            }
            return Ok(());
        }
        if notices.is_empty() {
            return Ok(());
        }
        if burst && shows {
            let id = self.notices.id();
            self.notices.shown.insert(id, None);
            let text = format!("{} notifications", notices.len());
            self.surface.notify(SystemNotice { id, title: "sw8shop".into(), text, image: None })?;
        }
        self.notices.away |= !waited;
        for (notice, image) in notices {
            let id = self.notices.id();
            self.notices.list.push(Item { id, computer, notice, image, opened: false });
        }
        self.notices.list.sort_by_key(|item| std::cmp::Reverse((item.notice.at, item.id)));
        // Nothing is chosen yet, so the main area is free for them.
        if self.selected.is_none() && self.global == Global::Blank {
            self.global = Global::Notices;
        }
        Ok(())
    }

    /// The chat or terminal of this agent is in front of the user.
    fn sees(&self, computer: ComputerId, from: &NoticeFrom) -> bool {
        self.front
            && !self.listing
            && !self.overview
            && self.selected == Some((computer, from.project))
            && self.section() == Section::Agents
            && self.tab.as_ref().is_some_and(|tab| tab.id == from.agent)
    }

    fn notice_title(&self, computer: ComputerId, notice: &Notice) -> String {
        let mut title = match &notice.from {
            Some(from) => format!("{} · {}", from.name, from.project_name),
            None => "sw8shop".into(),
        };
        if computer.is_some() {
            title.extend([" · ", self.name(computer).unwrap_or("remote sw8shop")]);
        }
        title
    }

    /// An agent that is gone opens nothing.
    fn open_notice(&mut self, computer: ComputerId, notice: &Notice) -> anyhow::Result<()> {
        match &notice.from {
            Some(from) if self.has_agent(computer, from.agent) => {
                self.command(Command::Select { computer, project: from.project, tab: Some(from.agent) })
            }
            None if notice.kind == NoticeKind::Login => {
                self.place = computer;
                self.show_global(Global::Settings);
                self.tell_host("showLogins", &Value::Null)
            }
            _ => Ok(()),
        }
    }

    fn on_call(&self, act: impl Fn(&dyn Surface, Uuid)) -> anyhow::Result<()> {
        if let Some(call) = &self.call {
            act(&*self.surface, call.id);
        }
        Ok(())
    }

    fn has_agent(&self, computer: ComputerId, agent: Uuid) -> bool {
        let state = self.computers.get(&computer).and_then(|c| c.state.as_ref());
        state.is_some_and(|s| s.tabs.iter().any(|tab| tab.id == agent))
    }

    fn form(&self, computer: ComputerId, function: &'static str, request: Request) -> anyhow::Result<()> {
        if self.ask(computer, request, move |result| Event::Form { computer, function, result }) {
            return Ok(());
        }
        self.tell_host(function, &json!({ "Err": NOT_CONNECTED }))
    }

    /// As `form`, and the page knows by `seq` which of its questions this answers.
    fn listed(
        &self,
        function: &'static str,
        seq: u64,
        computer: ComputerId,
        request: Request,
    ) -> anyhow::Result<()> {
        if self.ask(computer, request, move |result| Event::Listed { function, seq, result }) {
            return Ok(());
        }
        self.tell_host(function, &json!({ "seq": seq, "Err": NOT_CONNECTED }))
    }

    /// Once at a time for each computer.
    fn ask_update(&mut self, computer: ComputerId, request: Request) {
        if self.updating.contains(&computer) {
            return;
        }
        if self.ask(computer, request, move |result| Event::Updated { computer, result }) {
            self.updating.insert(computer);
        } else {
            self.notice = Some(NOT_CONNECTED.into());
        }
    }

    /// Downloads the signed list there. Only for a page that the user opens, which shows it.
    fn ask_official(&mut self, computer: ComputerId) {
        let loading = self.official.get(&computer).is_some_and(Option::is_none);
        if !loading
            && self.ask(computer, Request::AddonOfficial, move |result| Event::Official { computer, result })
        {
            self.official.insert(computer, None);
        }
    }

    /// The signed list of that computer for the page, with the newest release of each that is installed.
    fn official(&self, computer: ComputerId) -> Value {
        let state = self.computers.get(&computer).and_then(|c| c.state.as_ref());
        let addon = |o: &OfficialAddon| {
            let installed = state.and_then(|s| s.installed.iter().find(|p| p.id == o.id)).map(|p| &p.version);
            let version = |v: &str| semver::Version::parse(v).ok();
            let mut value = json!(o);
            value["installed"] = json!(installed);
            value["newer"] = json!(installed.is_some_and(|i| version(&o.version) > version(i)));
            value["downloading"] = json!(self.downloading.contains(&(computer, o.id.clone())));
            value
        };
        match self.official.get(&computer) {
            None => Value::Null,
            Some(None) => json!({ "loading": true }),
            Some(Some(Err(error))) => json!({ "error": error }),
            Some(Some(Ok(list))) => json!({ "addons": list.iter().map(addon).collect::<Vec<_>>() }),
        }
    }

    /// Of a new terminal.
    fn start_size(&self) -> Size {
        self.size.unwrap_or(FIRST_SIZE)
    }

    /// Starts the daemon of this computer, if it does not run.
    fn start(&mut self) {
        let Some(cli) = self.cli.clone() else { return };
        if std::mem::replace(&mut self.starting, true) {
            return;
        }
        let (home, proxy) = (self.home.clone(), self.proxy.clone());
        thread::spawn(move || drop(proxy.send_event(Event::Started(daemon::start(&home, &cli)))));
    }

    fn input(&mut self, id: SessionId, input: Input) -> anyhow::Result<()> {
        let attached = self.attached.as_mut().filter(|a| a.id == id);
        if let Input::Submit { text, call } = input {
            // `id`: the result comes later, together with a screen.
            let result = match attached.map(|a| a.session.submit(&text)) {
                Some(Ok(id)) => {
                    // The user sent the first task, or another one instead.
                    if let Some(tab) = &self.tab {
                        self.offers.remove(&tab.id);
                    }
                    json!({ "call": call, "id": id })
                }
                Some(Err(error)) => json!({ "call": call, "error": error }),
                None => {
                    json!({ "call": call, "error": "This terminal is not open any more. Nothing was sent." })
                }
            };
            return self.tell_host("sent", &result);
        }
        let Some(Attached { session, .. }) = attached else { return Ok(()) };
        match input {
            Input::Key { key } => session.key(key),
            Input::Text { text } => session.text(&text),
            Input::Paste { text } => {
                if let Err(message) = session.paste(&text) {
                    self.notice = Some(message);
                }
            }
            Input::Scroll { lines, at } => session.scroll(lines, at),
            Input::Submit { .. } => unreachable!(),
        }
        Ok(())
    }

    /// The one that the user opened. First: the agents, if the project has any.
    fn section(&self) -> Section {
        let Some(selected) = self.selected else { return Section::Addons };
        let has_agents = || self.tabs_of(selected).next().is_some();
        match self.sections.get(&selected) {
            Some(Section::Page) if self.page().is_none() => {}
            Some(section) => return *section,
            None => {}
        }
        if has_agents() { Section::Agents } else { Section::Addons }
    }

    /// The addon whose page is open or opens in the selected project.
    fn page(&self) -> Option<&str> {
        let (computer, project) = self.selected?;
        let addon = self.shown_page((computer, Some(project)))?;
        let state = self.computers.get(&computer)?.shows(project)?;
        state.selection(addon)?.page.as_ref().map(|_| addon)
    }

    /// The addon whose panel is open there, or opens now.
    fn shown_page(&self, place: Place) -> Option<&str> {
        let opening = self.opening.as_ref().filter(|(at, _)| *at == place).map(|(_, addon)| addon.as_str());
        let panel = self.panel.as_ref().filter(|p| (p.computer, p.project) == place);
        opening.or(panel.map(|p| p.addon.as_str()))
    }

    fn tabs_of(&self, (computer, project): (ComputerId, ProjectId)) -> impl Iterator<Item = &Tab> {
        let state = self.computers.get(&computer).and_then(|c| c.state.as_ref());
        state.into_iter().flat_map(|s| &s.tabs).filter(move |t| t.project == project)
    }

    /// Makes the view follow the selected tab, or the agent of the draft in view: attaches to its
    /// terminal, and leaves any other one. It starts nothing.
    fn follow(&mut self) {
        let computer = match self.draft_tab() {
            Some(tab) => {
                self.tab = Some(tab);
                self.create.computer
            }
            None => match self.follow_project() {
                Some(computer) => computer,
                None => {
                    (self.tab, self.attached, self.watching) = (None, None, None);
                    self.read_chat(None);
                    return;
                }
            },
        };
        // A running agent with a chat shows it, unless the user opened its terminal and it has one.
        let chat = self
            .tab
            .as_ref()
            .filter(|t| t.agent.as_ref().is_some_and(|a| a.chat && a.state == AgentState::Running));
        let chat = chat.filter(|t| t.terminal.is_none() || !self.terminal_view.contains(&t.id)).map(|t| t.id);
        self.read_chat(chat.map(|agent| (computer, agent)));
        let terminal = self.tab.as_ref().filter(|_| chat.is_none()).and_then(|t| t.terminal);
        let there = terminal.map(|terminal| (computer, terminal));
        if self.attached.as_ref().map(|a| (a.computer, a.terminal)) == there {
            return;
        }
        // The new terminal of the same tab, as after a restart of its agent, keeps the role of the old one.
        if let Some(old) = self.attached.take().filter(|a| !a.control) {
            self.watching = Some(old.tab);
        }
        let Some((computer, terminal)) = there else {
            // The next look at a terminal shows it again.
            self.watching = None;
            return;
        };
        let (Some(tab), Some(size)) = (self.tab.as_ref().map(|t| t.id), self.size) else { return };
        let mode = if self.watching.take() == Some(tab) { AttachMode::Observe } else { AttachMode::Take };
        let Some(connect) = self.computers.get(&computer).map(|c| c.connect.clone()) else { return };
        self.last_session += 1;
        let (id, proxy) = (self.last_session, self.proxy.clone());
        let wake = move || drop(proxy.send_event(Event::Screen(id)));
        match Session::open(move || connect(), terminal, mode, size, wake) {
            Ok(session) => {
                self.attached = Some(Attached {
                    id,
                    computer,
                    tab,
                    terminal,
                    session,
                    painting: false,
                    ready: true,
                    control: mode == AttachMode::Take,
                });
            }
            Err(message) => self.notice = Some(message),
        }
    }

    /// Reads the chat in view, and no other. Each answer of the daemon waits for something newer.
    fn read_chat(&mut self, wanted: Option<(ComputerId, Uuid)>) {
        if self.reading.as_ref().map(|r| (r.0, r.1)) == wanted {
            return;
        }
        self.reading = None;
        let Some((computer, agent)) = wanted else { return };
        let Some(connect) = self.computers.get(&computer).map(|c| c.connect.clone()) else { return };
        let (stop, proxy) = (Arc::new(AtomicBool::new(false)), self.proxy.clone());
        self.reading = Some((computer, agent, Reader(stop.clone())));
        follow_chat(connect, agent, stop, move |after, result| {
            proxy.send_event(Event::Chat { computer, agent, after, result }).is_ok()
        });
    }

    /// The setup agent of the open draft, while the window shows its conversation.
    fn draft_tab(&self) -> Option<Tab> {
        let open = self.create.open.as_ref().filter(|o| o.talking())?;
        let on_projects = (self.overview || self.selected.is_none()) && self.global == Global::Projects;
        open.agent().filter(|_| on_projects).cloned().map(computer::tab)
    }

    /// Chooses the tab of the selected project. `None`: the view shows no terminal.
    fn follow_project(&mut self) -> Option<ComputerId> {
        let section = self.section();
        let known = |(computer, _)| self.computers.get(&computer).is_some_and(|c| c.state.is_some());
        if let Some(selected) = self.selected.filter(|s| known(*s)) {
            // From now on, changes elsewhere never move the user to another section.
            self.sections.entry(selected).or_insert(section);
        }
        let selected = self.selected.filter(|_| section == Section::Agents && !self.overview)?;
        // Its view shows the problem of its project.json, so no terminal there takes this size.
        let state = self.computers.get(&selected.0).and_then(|c| c.state.as_ref());
        if state.and_then(|s| s.project(selected.1)).is_some_and(|p| p.problem.is_some()) {
            return None;
        }
        let here: Vec<_> = self.tabs_of(selected).cloned().collect();
        // An ended terminal is not in the list any more. Its last screen stays until the user leaves.
        // An agent is listed until it is removed, and then it leaves at once.
        let open = self.tab.as_ref().filter(|t| t.project == selected.1 && t.agent.is_none()).map(|t| t.id);
        let known = |id: Uuid| here.iter().any(|t| t.id == id) || open == Some(id);
        let first = here.iter().find(|t| t.terminal.is_some());
        let first = first.or(here.iter().find(|t| !t.archived())).map(|t| t.id);
        let wanted = self.tabs.get(&selected).copied().filter(|id| known(*id)).or(first);
        if let Some(tab) = here.iter().find(|t| Some(t.id) == wanted) {
            self.tab = Some(tab.clone());
        } else if self.tab.as_ref().map(|t| t.id) != wanted {
            self.tab = None;
        }
        if let Some(id) = wanted {
            self.tabs.insert(selected, id);
        }
        Some(selected.0)
    }

    fn reattach(&self, id: SessionId) {
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            thread::sleep(REATTACH);
            let _ = proxy.send_event(Event::Reattach(id));
        });
    }

    fn paint(&mut self) -> anyhow::Result<()> {
        let Some(attached) = self.attached.as_mut().filter(|a| a.ready && !a.painting) else { return Ok(()) };
        (attached.ready, attached.painting) = (false, true);
        let (id, proxy) = (attached.id, self.proxy.clone());
        let changes = attached.session.take();
        if changes.control != Control::Connecting {
            attached.control = changes.control == Control::Control;
        }
        if changes.offline.is_some() {
            self.reattach(id);
        }
        let changes = serde_json::to_string(&changes)?;
        let done = move |_| drop(proxy.send_event(Event::Painted(id)));
        self.surface.host(&format!("screen({id}, {changes})"), Some(Box::new(done)))
    }

    fn add(&mut self, id: ComputerId, epoch: u64, connect: Connect, remote: Option<Remote>) {
        self.computers.insert(id, Computer::new(id, epoch, connect, remote, self.proxy.clone()));
        self.load(id);
    }

    fn add_remote(&mut self, id: Uuid, epoch: u64, remote: Remote) {
        let connect = remote.link.connector();
        self.add(Some(id), epoch, connect, Some(remote));
    }

    /// Its events carry the `last_epoch` of now. `expected`: the only computer that may answer there.
    fn link(&mut self, target: &SshTarget, expected: Option<Uuid>) -> Box<dyn Line> {
        self.last_epoch += 1;
        let (epoch, proxy) = (self.last_epoch, self.proxy.clone());
        let on_change = move |state| drop(proxy.send_event(Event::Link { epoch, state }));
        let hosts = expected.and_then(|id| self.entries.get(&id)).map_or(&[][..], |e| &e.hosts);
        self.dial.open(target, hosts, expected, Box::new(on_change))
    }

    /// Asks who answers at a target of the user. What discovery says never gets here.
    fn identify(&mut self, computer: ComputerId, target: &str) {
        let target = match SshTarget::new(target) {
            Ok(target) if self.damaged().is_none() => target,
            Ok(_) => return self.refuse("The list of remote sw8shops is damaged, see below.".into()),
            Err(text) => return self.refuse(text),
        };
        let link = self.link(&target, computer);
        self.form = Form::Connecting { epoch: self.last_epoch, target, link };
    }

    fn refuse(&mut self, text: String) {
        self.form = Form::Failed { text };
    }

    fn linked(&mut self, number: u64, state: LinkState) -> anyhow::Result<()> {
        let found = self.computers.iter_mut().find(|(_, c)| c.epoch == number);
        if let Some((id, remote, error)) =
            found.and_then(|(id, c)| Some((*id, c.remote.as_mut()?, &mut c.error)))
        {
            let up = matches!(state, LinkState::Up { .. });
            match &state {
                LinkState::Connecting => {}
                LinkState::Up { .. } => {
                    remote.away = false;
                    remote.asked.clear();
                    // From before the link was there. With it `ask` would refuse.
                    *error = None;
                }
                LinkState::Down { unreachable, .. } => remote.away = *unreachable,
            }
            remote.state = state;
            self.load(id);
            if let Some(id) = id.filter(|_| up) {
                self.ask_reach(id);
            }
            return Ok(());
        }
        if !matches!(&self.form, Form::Connecting { epoch, .. } if *epoch == number) {
            return Ok(());
        }
        match state {
            LinkState::Connecting => {}
            LinkState::Up { id, .. } => {
                let Form::Connecting { target, link, .. } = std::mem::replace(&mut self.form, Form::Idle)
                else {
                    return Ok(());
                };
                self.form = Form::Saving { epoch: number, id, target: target.clone(), link };
                self.keep(id, Some(target))?;
            }
            LinkState::Down { error, .. } => self.form = Form::Failed { text: error },
        }
        Ok(())
    }

    /// Asks a computer that just connected for its name and its other addresses. An older one refuses, and
    /// nothing changes.
    fn ask_reach(&self, id: Uuid) {
        self.ask(Some(id), Request::Reach, move |result| Event::Reached { id, result });
    }

    fn reached(&mut self, id: Uuid, result: Result<Reply, String>) {
        let Some(entry) = self.entries.get(&id) else { return };
        match result {
            Ok(Reply::Reach { name, hosts }) => {
                let told = entry.told(&name, hosts);
                if told == *entry {
                    return;
                }
                if self.cli.is_some() {
                    let name = told.called.unwrap_or_default();
                    let request = Request::MachineReach { id, name, hosts: told.hosts };
                    self.ask(None, request, move |result| Event::Reached { id, result });
                    return;
                }
                self.entries.insert(id, told);
                if let Err(e) = saved::write(&self.home.machines(), &self.entries) {
                    self.notice = Some(format!("{e:#}"));
                }
            }
            Ok(Reply::Machine(machine)) => {
                let Ok(entry) = Entry::of(machine) else { return };
                self.entries.insert(id, entry);
            }
            _ => return,
        }
        self.set_hosts();
    }

    /// Gives each link the addresses that are known now. A connection that is there stays.
    fn set_hosts(&self) {
        for (id, known) in &self.computers {
            let entry = id.and_then(|id| self.entries.get(&id));
            if let (Some(entry), Some(remote)) = (entry, &known.remote) {
                remote.link.set_hosts(entry.hosts.iter().chain(&remote.found).cloned().collect());
            }
        }
    }

    /// Puts a remote sw8shop into the list, or takes it out with `None`. The answer is `kept`.
    fn keep(&mut self, id: Uuid, target: Option<SshTarget>) -> anyhow::Result<()> {
        let result = if let Some(damaged) = &self.unread {
            Err(damaged.clone())
        } else if self.cli.is_none() {
            let mut entries = self.entries.clone();
            match &target {
                Some(target) => entries.insert(id, self.entry(id, target)),
                None => entries.remove(&id),
            };
            saved::write(&self.home.machines(), &entries).map(|()| vec![]).map_err(|e| format!("{e:#}"))
        } else {
            // `MachineConnect` puts one in, so here it is only taken out.
            let done = move |result: Result<Reply, String>| Event::Kept {
                id,
                target: None,
                result: result.map(|reply| match reply {
                    Reply::Notes(notes) => notes,
                    _ => vec![],
                }),
            };
            if self.ask(None, Request::MachineRemove { id }, done) {
                return Ok(());
            }
            Err(NOT_CONNECTED.into())
        };
        self.kept(id, target, result)
    }

    /// Another target of a computer in the list keeps the rest.
    fn entry(&self, id: Uuid, target: &SshTarget) -> Entry {
        let entry = self.entries.get(&id).cloned().unwrap_or_else(|| Entry::new(target.clone()));
        Entry { target: target.clone(), ..entry }
    }

    /// A computer that just answered keeps its link, so there is one login. The page learns in
    /// `forgot` how a removal ended, with the sentences for the user.
    fn kept(
        &mut self,
        id: Uuid,
        target: Option<SshTarget>,
        result: Result<Vec<String>, String>,
    ) -> anyhow::Result<()> {
        let saving = target.is_some() && matches!(&self.form, Form::Saving { id: asked, .. } if *asked == id);
        if target.is_none() {
            let name = self.name(Some(id)).unwrap_or("That computer").to_owned();
            let mut notes = result.clone().unwrap_or_default();
            if std::mem::take(&mut self.staying) {
                notes.push(format!(
                    "{name} did not say that this phone's login is gone. Look there, in its Settings."
                ));
            }
            let problem = result.as_ref().err();
            self.tell_host("forgot", &json!({ "name": name, "notes": notes, "problem": problem }))?;
        }
        match result {
            Err(_) if target.is_none() => {}
            Err(text) if saving => self.refuse(text),
            Err(text) => self.notice = Some(text),
            Ok(_) => {
                match target {
                    Some(target) => self.entries.insert(id, self.entry(id, &target)),
                    None => self.entries.remove(&id),
                };
                if saving
                    && let Form::Saving { epoch, target, link, .. } =
                        std::mem::replace(&mut self.form, Form::Done)
                {
                    let state = LinkState::Up { id, host: target.host().into() };
                    self.add_remote(id, epoch, Remote::new(target, link, state));
                    self.ask_reach(id);
                }
                self.reconcile();
            }
        }
        Ok(())
    }

    /// Why the list of remote sw8shops is not known.
    fn damaged(&self) -> Option<&str> {
        let here = self.computers.get(&None).and_then(|c| c.state.as_ref());
        self.unread.as_deref().or(here.and_then(|state| state.machines_error.as_deref()))
    }

    /// Connects each computer that the user connected before. What discovery finds stays a name in
    /// the list.
    fn reconcile(&mut self) {
        let entries = self.entries.clone();
        self.computers.retain(|id, known| {
            id.is_none_or(|id| {
                entries.get(&id).is_some_and(|e| Some(&e.target) == known.remote.as_ref().map(|r| &r.target))
            })
        });
        if self.call.as_ref().is_some_and(|call| !self.computers.contains_key(&call.computer)) {
            self.hang_up();
        }
        for (id, Entry { target, .. }) in entries {
            if !self.computers.contains_key(&Some(id)) {
                let link = self.link(&target, Some(id));
                self.add_remote(id, self.last_epoch, Remote::new(target, link, LinkState::Connecting));
            }
        }
        self.set_hosts();
    }

    fn peers(&self) -> &[Peer] {
        self.computers.get(&None).and_then(|c| c.state.as_ref()).map_or(&[], |s| &s.peers)
    }

    /// The user's name for that computer, else its own, else its claim in the local network, else the target.
    /// `None`: this one, or it is gone.
    fn name(&self, computer: ComputerId) -> Option<&str> {
        let entry = computer.and_then(|id| self.entries.get(&id));
        let claim = self.peers().iter().find(|p| Some(p.id) == computer).map(|p| p.name.as_str());
        entry
            .and_then(|e| e.name.as_deref().or(e.called.as_deref()))
            .or(claim.filter(|name| !name.is_empty()))
            .or_else(|| {
                let target = entry?.target.as_str();
                let target = target.strip_prefix("ssh://").unwrap_or(target);
                Some(target.strip_suffix(":22").unwrap_or(target))
            })
    }

    /// The computers to choose from. `chosen` stays in the list while it is away.
    fn reachable(&self, chosen: ComputerId) -> Vec<Value> {
        let all = self.computers.iter().filter(|(id, c)| **id == chosen || c.up());
        all.map(|(id, _)| json!({ "id": id, "name": self.name(*id) })).collect()
    }

    /// Where a computer can be, for its row and its page. `host`: the address in use. `unreachable`: none
    /// answered, and from where they lead to it.
    fn addresses(&self, computer: ComputerId) -> Value {
        let entry = computer.and_then(|id| self.entries.get(&id));
        let remote = self.computers.get(&computer).and_then(|c| c.remote.as_ref());
        json!({
            "target": entry.map(|e| e.target.as_str()),
            "hosts": entry.map(|e| &e.hosts),
            "host": remote.and_then(|r| match &r.state {
                LinkState::Up { host, .. } => Some(host),
                _ => None,
            }),
            "unreachable": remote.filter(|r| r.away).zip(entry).map(|(r, e)| e.range(r.found.as_deref())),
        })
    }

    fn load(&self, computer: ComputerId) {
        if let Some(known) = self.computers.get(&computer) {
            known.load(self.selected.filter(|(owner, _)| *owner == computer).map(|(_, project)| project));
        }
    }

    /// Closes a panel whose addon the project or the computer no longer has.
    fn check_panel(&mut self) -> anyhow::Result<()> {
        let gone = |(computer, project): Place, addon: &str| {
            let Some(known) = self.computers.get(&computer) else { return true };
            match project {
                Some(project) => {
                    self.selected != Some((computer, project))
                        || known.shows(project).is_some_and(|s| s.selection(addon).is_none())
                }
                None => known.state.as_ref().is_some_and(|s| s.panel(addon).is_none()),
            }
        };
        let opening = self.opening.as_ref().is_some_and(|(place, addon)| gone(*place, addon));
        if opening || self.panel.as_ref().is_some_and(|p| gone((p.computer, p.project), &p.addon)) {
            self.close()?;
        }
        Ok(())
    }

    /// Tells the page what is new in it. A part that is the same stays, so that an open menu or a
    /// click that is half done is not lost.
    fn draw(&mut self) -> anyhow::Result<()> {
        let row = |id: ComputerId| {
            let known = self.computers.get(&id);
            let update = known.and_then(|c| c.state.as_ref()).and_then(|s| s.update.as_ref());
            let (link, broken, missing) = match known.and_then(|c| c.remote.as_ref()).map(|r| &r.state) {
                None => ("up", None, None),
                Some(LinkState::Connecting) => ("connecting", None, None),
                Some(LinkState::Up { .. }) => ("up", None, None),
                // The page has its own sentences for it.
                Some(LinkState::Down { unreachable: true, missing, .. }) => ("down", None, missing.as_ref()),
                Some(LinkState::Down { missing: Some(missing), .. }) => ("down", None, Some(missing)),
                Some(LinkState::Down { error, .. }) => ("down", Some(error), None),
            };
            // The page shows the error of this computer at the bottom.
            let error = known.filter(|_| id.is_some() && link == "up").and_then(|c| c.error.as_ref());
            json!({
                "id": id,
                "name": self.name(id),
                "at": self.addresses(id),
                "asked": known.is_some(),
                "link": link,
                "projects": known.and_then(|c| c.state.as_ref()).map(|s| &s.projects),
                // Of all its projects, for the sidebar.
                "tabs": known.and_then(|c| c.state.as_ref()).map(|s| &s.tabs),
                "clis": known.and_then(|c| c.state.as_ref()).map(|s| &s.clis),
                "update": update,
                // After the update this client is too old for that computer.
                "outgrows": id.is_some() && update.and_then(|u| u.protocol).is_some_and(|p| p > sw8_protocol::CLIENT_PROTOCOL),
                // This computer has another version already than its open window.
                "reopen": update.filter(|u| id.is_none() && u.version != env!("CARGO_PKG_VERSION")).map(|u| &u.version),
                "error": broken.or(error),
                "missing": missing,
            })
        };
        let mut others: BTreeSet<Uuid> = self.peers().iter().map(|p| p.id).collect();
        others.extend(self.entries.keys());
        let mut others: Vec<_> = others.into_iter().map(Some).collect();
        others.sort_by_key(|id| (self.name(*id).map(str::to_lowercase), *id));
        let local = self.cli.is_some().then_some(None);
        let computers: Vec<_> = local.into_iter().chain(others).map(row).collect();
        let form = match &self.form {
            Form::Idle => Value::Null,
            Form::Connecting { target, .. } | Form::Saving { target, .. } => {
                json!({ "state": "connecting", "target": target.as_str() })
            }
            Form::Failed { text } => json!({ "state": "failed", "text": text }),
            Form::Done => json!({ "state": "done" }),
        };
        let selected =
            self.selected.map(|(computer, project)| json!({ "computer": computer, "project": project }));
        let addons = self.selected.map(|(computer, project)| {
            let known = self.computers.get(&computer);
            let lists = known.and_then(|c| c.shows(project));
            json!({
                "computer": computer,
                "name": self.name(computer),
                "project": known.and_then(|c| c.state.as_ref()).and_then(|s| s.project(project)),
                "connected": known.is_some_and(Computer::up),
                "lists": lists.map(|s| json!({ "installed": s.installed, "selections": s.selections })),
                "official": self.official(computer),
                "foreign": self.foreign.as_ref().filter(|f| computer.is_none() && f.project == project).map(|f| {
                    json!({ "addon": f.addon, "facts": f.facts, "problem": f.problem })
                }),
                "waiting": known.map(|c| json!({ "project": c.waits(project, None), "addons": c.waiting(project) })),
                "id": project,
            })
        });
        // The agent of a draft in view takes the place of the selected project's tabs.
        let drafted = self.create.open.as_ref().filter(|_| self.draft_tab().is_some());
        let here = match drafted {
            Some(open) => Some((open.computer, open.id)),
            None => self.selected,
        };
        let owner = here.and_then(|(computer, _)| self.computers.get(&computer));
        let mut tabs: Vec<_> = match drafted {
            Some(_) => self.tab.iter().collect(),
            None => self.selected.into_iter().flat_map(|here| self.tabs_of(here)).collect(),
        };
        let gone = self.tab.as_ref().filter(|tab| tabs.iter().all(|t| t.id != tab.id));
        tabs.extend(gone);
        let tabs: Vec<_> = tabs
            .into_iter()
            .map(|tab| {
                let mut value = json!(tab);
                value["offer"] = match drafted {
                    Some(open) => json!((!open.unsent.text.is_empty()).then_some(&open.unsent.text)),
                    None => json!(self.offers.get(&tab.id)),
                };
                // The first message goes as soon as the agent takes input.
                value["post"] = json!(drafted.is_some_and(|open| open.posting));
                value["returns"] = self.returning.contains_key(&tab.id).into();
                value["waits"] =
                    owner.is_some_and(|c| c.waits(tab.project, Some(&tab.id.to_string()))).into();
                let replies = self
                    .replies
                    .iter()
                    .filter(|((agent, terminal, _), _)| (*agent, *terminal) == (tab.id, tab.terminal));
                value["replies"] = json!(replies.map(|((_, _, q), r)| (q, r)).collect::<BTreeMap<_, _>>());
                value
            })
            .collect();
        // An agent that waits in two places counts once. `agents`: those in the Agents tab.
        let mut blocked: BTreeMap<_, (usize, usize)> = BTreeMap::new();
        for (computer, known) in self.computers.iter().filter(|(_, known)| known.up()) {
            for (state, tab) in known.state.iter().flat_map(|s| s.tabs.iter().map(move |tab| (s, tab))) {
                let (here, panel) = state.waits(tab);
                if here || panel {
                    let (count, agents) = blocked.entry((*computer, tab.project)).or_default();
                    *count += 1;
                    *agents += usize::from(here);
                }
            }
        }
        let blocked: Vec<_> = blocked
            .into_iter()
            .map(|((computer, project), (count, agents))| {
                json!({ "computer": computer, "project": project, "count": count, "agents": agents })
            })
            .collect();
        let shown = self.selected.and_then(|(_, project)| owner?.shows(project));
        // A tab for each enabled addon with a page. Its code runs only after a click.
        let pages: Vec<_> = shown
            .filter(|_| drafted.is_none())
            .into_iter()
            .flat_map(|s| s.selections.iter().map(move |selection| (s, selection)))
            .filter_map(|(s, selection)| {
                let package = s.installed.iter().find(|p| p.id == selection.id);
                let release = package
                    .and_then(|p| p.releases.iter().find(|r| Some(&r.release) == selection.release.as_ref()));
                let mark =
                    self.selected.and_then(|(_, project)| s.project(project)?.attention.get(&selection.id));
                let mark = mark.filter(|_| owner.is_some_and(Computer::up));
                Some(json!({
                    "addon": selection.id,
                    "title": selection.page.as_ref()?,
                    "publisher": release.map(|r| r.publisher),
                    "waiting": mark.map_or(0, |m| s.tabs.iter().filter(|t| m.agents.contains(&t.id)).count()),
                    "decision": mark.and_then(|m| m.text.as_ref()),
                }))
            })
            .collect();
        let on = |state: &State| {
            let project = self.selected.and_then(|(_, project)| state.project(project));
            project.is_some_and(|p| p.state != ProjectState::Off)
        };
        let terminals = json!({
            "computer": here.map(|(computer, _)| computer),
            "project": here.map(|(_, project)| project),
            "draft": drafted.is_some(),
            "tabs": tabs,
            "tab": self.tab.as_ref().map(|t| t.id),
            "gone": gone.is_some(),
            "away": !owner.is_some_and(Computer::up),
            "section": (!self.overview && self.selected.is_some()).then(|| self.section()),
            "session": self.attached.as_ref().map(|a| a.id),
            // The view shows the chat of this agent.
            "chat": self.reading.as_ref().map(|r| r.1),
            "page": self.page(),
            "pages": pages,
            "blocked": blocked,
            "can_manage": owner.filter(|c| c.up()).and_then(|c| c.state.as_ref())
                .is_some_and(|state| drafted.is_some() || on(state)),
        });
        let draft = self.create.open.as_ref().map(|o| {
            let known = o.known.as_ref();
            json!({
                "draft": o.id,
                "computer": o.computer,
                "local": o.computer.is_none(),
                "title": known.map(|k| &k.title),
                "state": o.state(),
                "talking": o.talking(),
                "posting": o.posting,
                "agent": o.agent().map(|a| &a.name),
                "agent_id": o.agent().map(|a| a.id),
                // Its agent works now, so a new model or effort would cut its answer.
                "working": o.agent().and_then(|a| a.status.as_ref()).is_some_and(|s| s.state == "working"),
                "text": o.unsent.text,
                "restored": o.restored,
                "provider": o.unsent.provider,
                "model": o.unsent.model,
                "effort": o.unsent.effort,
                "proposal": known.and_then(|k| k.proposal.as_ref()),
                // The saved version as the editor takes it.
                "editable": known.and_then(|k| k.proposal.as_ref()).map(Proposal::text),
                "suggestion": known.and_then(|k| k.suggestion.as_ref()),
                "edited": o.edited,
                // For the editor: what could run an agent there, and every addon that is installed.
                "addons": self.computers.get(&o.computer).and_then(|c| c.state.as_ref()).map(|s| s.installed.iter()
                    .map(|a| json!({ "id": a.id, "name": a.name, "agents": a.agents })).collect::<Vec<_>>()),
                "problem": o.problem,
            })
        });
        // Of every computer. One that is away keeps its last list, and the user sees that.
        let mut drafts: Vec<Value> = vec![];
        for (id, known) in &self.computers {
            for entry in known.state.iter().flat_map(|s| &s.drafts) {
                let mut entry = json!(entry);
                (entry["computer"], entry["name"]) = (json!(id), json!(self.name(*id)));
                entry["reachable"] = json!(known.up());
                drafts.push(entry);
            }
        }
        drafts.sort_by_key(|d| std::cmp::Reverse(d["updated"].as_u64()));
        let create = json!({
            "computers": self.reachable(self.create.computer),
            "computer": self.create.computer,
            "providers": self.create.providers,
            "drafts": drafts,
            "dropping": self.create.dropping,
            "draft": draft,
            "official": self.official(self.create.computer),
        });
        let sheet = self.sheet.as_ref().map(|s| s.shown(self.name(s.computer)));
        let globals = (self.overview || self.selected.is_none()).then(|| {
            let known = self.computers.get(&self.place);
            let state = known.and_then(|c| c.state.as_ref());
            json!({
                "view": self.global,
                "page": self.last_addon,
                "pages": state.into_iter().flat_map(|s| &s.installed)
                    .filter_map(|a| Some(json!({ "addon": a.id, "title": a.computer.as_ref()?, "publisher": a.publisher })))
                    .collect::<Vec<_>>(),
                "computer": self.place,
                "computers": self.computers.keys()
                    .map(|id| json!({ "id": id, "name": self.name(*id) })).collect::<Vec<_>>(),
                "addons": state.map(|s| &s.installed),
                "official": self.official(self.place),
                "about": known.map(|_| json!({
                    "version": state.map(|s| &s.version),
                    "projects": state.map(|s| &s.folder),
                    "discovery": state.map(|s| s.discovery),
                    "start_at_login": state.and_then(|s| s.start_at_login),
                    "at": self.addresses(self.place),
                    "error": known.and_then(|c| match c.remote.as_ref().map(|r| &r.state) {
                        Some(LinkState::Down { unreachable: true, .. } | LinkState::Down { missing: Some(_), .. }) => None,
                        Some(LinkState::Down { error, .. }) => Some(error),
                        _ => c.error.as_ref(),
                    }),
                    "missing": known.and_then(|c| match c.remote.as_ref().map(|r| &r.state) {
                        Some(LinkState::Down { missing, .. }) => missing.as_ref(),
                        _ => None,
                    }),
                    "up": known.is_some_and(Computer::up),
                    "update": state.and_then(|s| s.update.as_ref()),
                    "updating": self.updating.contains(&self.place),
                    "window": env!("CARGO_PKG_VERSION"),
                })),
            })
        });
        let local = self.computers.get(&None).and_then(|c| c.error.as_ref());
        let off = self.computers.get(&None).and_then(|c| c.state.as_ref()).is_some_and(|s| !s.discovery);
        let searches = self.cli.is_some() && !off;
        let outdated = self.panel.as_ref().is_some_and(|panel| {
            let Some(owner) = self.computers.get(&panel.computer) else { return false };
            match panel.project {
                Some(project) => owner.shows(project).is_some_and(|state| {
                    state.selection(&panel.addon).and_then(|s| s.release.as_ref()) != Some(&panel.release)
                }),
                None => owner
                    .state
                    .as_ref()
                    .and_then(|s| s.panel(&panel.addon))
                    .is_some_and(|a| a.release != panel.release),
            }
        });
        let damaged = self.damaged().map(|e| format!("The remote sw8shops are not known: {e}"));
        let error = self.notice.as_ref().or(local.filter(|_| !self.starting)).or(damaged.as_ref());
        let noticed: Vec<_> = self
            .notices
            .list
            .iter()
            .map(|item| {
                let from = item.notice.from.as_ref();
                json!({
                    "id": item.id,
                    "title": self.notice_title(item.computer, &item.notice),
                    "at": item.notice.at,
                    "text": item.notice.text,
                    "picture": item.image.is_some(),
                    "agent": from.map(|f| &f.name),
                    "logins": item.notice.kind == NoticeKind::Login,
                    "gone": from.is_some_and(|f| !self.has_agent(item.computer, f.agent)),
                    "opened": item.opened,
                })
            })
            .collect();
        let parts = [
            (
                "computers",
                json!({ "computers": computers, "selected": selected, "searches": searches, "open": self.open }),
            ),
            ("form", form),
            (
                "noticed",
                json!({
                    "away": self.notices.away,
                    "list": noticed,
                    "on": self.notifies(),
                    "blocked": self.notices.allowed == Some(false),
                    "up": self.computers.get(&None).is_none_or(Computer::up),
                }),
            ),
            ("recorded", json!(self.recording.as_ref().map(Recording::shown))),
            ("addons", json!(addons)),
            ("terminals", terminals),
            ("create", create),
            ("globals", json!(globals)),
            ("sheet", json!(sheet)),
            ("outdated", json!(outdated)),
            ("error", json!(error)),
            (
                "platform",
                json!({ "adds_computers": self.adds_computers, "calls": self.surface.calls(), "reveals": self.surface.reveals(), "edits": self.surface.edits() }),
            ),
            ("called", self.call_shown()),
        ];
        for (function, value) in parts {
            let value = value.to_string();
            if self.drawn.get(function) != Some(&value) {
                self.surface.host(&format!("{function}({value})"), None)?;
                self.drawn.insert(function, value);
            }
        }
        Ok(())
    }

    fn open(
        &mut self,
        computer: ComputerId,
        project: Option<ProjectId>,
        addon: String,
        ui: AddonUi,
    ) -> anyhow::Result<()> {
        self.leave_panel()?;
        self.last_panel += 1;
        let id = self.last_panel;
        // `boot.js` offers what these lines name. `reveal` and `edit`: in a window, for a project on its own
        // computer.
        let mut source = ui.source.into_bytes();
        if project.is_none() {
            source.extend(b"\n;const sw8Computer = true;");
        }
        if computer.is_some() && project.is_some() && (self.surface.saves() || !self.adds_computers) {
            source.extend(b"\n;const sw8Download = true;");
        }
        if pairs((computer, project), self.adds_computers) {
            source.extend(b"\n;const sw8Pairs = true;");
        }
        if computer.is_none() && project.is_some() {
            for (name, title) in [("sw8Reveal", self.surface.reveals()), ("sw8Edit", self.surface.edits())] {
                if let Some(title) = title {
                    source
                        .extend(format!("\n;const {name} = {};", serde_json::to_string(title)?).into_bytes());
                }
            }
        }
        // Another page that opened meanwhile takes its place.
        if let Some((_, _, path)) =
            self.awaited_path.take().filter(|(at, id, _)| *at == (computer, project) && *id == addon)
        {
            source.extend(format!("\n;const sw8Path = {};", serde_json::to_string(&path)?).into_bytes());
        }
        self.surface.panel_open(id, source, self.area)?;
        let opened = json!({ "addon": addon, "title": ui.title, "version": ui.version });
        self.panel = Some(Panel {
            id,
            computer,
            project,
            addon,
            release: ui.release,
            running: 0,
            slow: ui.slow,
            stops: vec![],
            parts: 0,
            held: VecDeque::new(),
        });
        self.tell_host("opened", &opened)
    }

    fn close(&mut self) -> anyhow::Result<()> {
        self.opening = None;
        self.leave_panel()?;
        self.tell_host("closed", &Value::Null)
    }

    /// A file of the project of a panel, when it is on this computer. Without a path the project's folder.
    fn panel_path(&self, (computer, project): Place, path: &str) -> Option<PathBuf> {
        let state = self.computers.get(&computer).filter(|_| computer.is_none())?.state.as_ref()?;
        let root = &state.projects.iter().find(|p| Some(p.id) == project)?.root;
        if path.is_empty() { Some(root.clone()) } else { part::inside(root, path) }
    }

    /// `None`: no path of the project.
    fn edit(&self, path: Option<PathBuf>, from: Option<(PanelId, u64)>) {
        let proxy = self.proxy.clone();
        let done = move |result| drop(proxy.send_event(Event::Edited { from, result }));
        match path {
            None => done(Err("The path is not in the project.".into())),
            // VS Code itself opens an empty file then.
            Some(path) if !path.exists() => done(Err("The file is not there any more.".into())),
            Some(path) => self.surface.edit(path, Box::new(done)),
        }
    }

    /// Anybody can have written the address, so only these go out of this client.
    fn browse(&mut self, url: &str) {
        if browsable(url)
            && let Err(e) = self.surface.open_link(url)
        {
            self.notice = Some(format!("The link did not open: {e:#}"));
        }
    }

    fn has_page(&self, (computer, project): Place, addon: &str) -> bool {
        let state = self.computers.get(&computer).filter(|c| c.up());
        project.and_then(|project| state?.shows(project)?.selection(addon)?.page.as_ref()).is_some()
    }

    /// Shows the page of an addon in the same project, and gives it the path.
    fn open_in(&mut self, place: Place, addon: String, path: String) -> anyhow::Result<()> {
        if self.selected.map(|(computer, project)| (computer, Some(project))) != Some(place) || self.overview
        {
            return Ok(());
        }
        let stands = self.panel.as_ref().filter(|p| (p.computer, p.project) == place && p.addon == addon);
        match stands {
            Some(panel) if self.opening.is_none() => {
                let path = serde_json::to_string(&path)?;
                self.surface.panel_script(panel.id, &format!("sw8Open({path})"), None)?;
            }
            _ => self.awaited_path = Some((place, addon.clone(), path)),
        }
        // In its turn, as a click on the tab.
        let _ = self.proxy.send_event(Event::Host(Command::Open { addon, again: false }));
        Ok(())
    }

    /// Reads what the web view of the open panel waits for, a few parts at the same time.
    fn start_parts(&mut self) {
        let Some(open) = self.panel.as_mut() else { return };
        let connect = self.computers.get(&open.computer).filter(|c| c.up()).map(|c| c.connect.clone());
        while open.parts < MOST_PARTS {
            let Some((path, range, done)) = open.held.pop_front() else { break };
            let Some(connect) = connect.clone() else {
                done(Part::failed(503, NOT_CONNECTED));
                continue;
            };
            let Some(ask) = part::Ask::new(&path, range.as_deref()) else {
                done(Part::failed(400, "No such part."));
                continue;
            };
            open.parts += 1;
            let (panel, project, proxy) = (open.id, open.project, self.proxy.clone());
            let (addon, release) = (open.addon.clone(), open.release.clone());
            thread::spawn(move || {
                let part = ask.read(|action, input| {
                    let (addon, action, release) = (addon.clone(), action.into(), Some(release.clone()));
                    match daemon::change(
                        &connect,
                        &Request::AddonRun { project, addon, action, release, input },
                    )? {
                        Reply::AddonOutput(output) => Ok(output.stdout),
                        _ => Err(UNEXPECTED.into()),
                    }
                });
                let _ = proxy.send_event(Event::PartRead { panel, part, done });
            });
        }
    }

    fn tell_saving(&self) -> anyhow::Result<()> {
        let state = self.saving.as_ref().map(|s| {
            let (step, percent, problem) = match &s.step {
                Step::Asked => ("asked", 0, None),
                Step::Runs(percent) => ("runs", *percent, None),
                Step::Saved(_) => ("saved", 100, None),
                Step::Failed(problem) => ("failed", 0, Some(problem)),
            };
            json!({
                "id": s.id, "name": s.wanted.name, "folder": s.wanted.is_folder(), "files": s.wanted.count(),
                "size": s.wanted.size(), "computer": self.name(s.computer), "step": step, "percent": percent,
                "problem": problem, "shows": self.surface.reveals(),
            })
        });
        self.tell_host("drawSaving", &json!(state))
    }

    /// The user's press. The files are read and written by a thread of their own.
    fn start_download(&mut self, id: Uuid) -> anyhow::Result<()> {
        let Some(saving) = self.saving.as_mut().filter(|s| s.id == id) else { return Ok(()) };
        if !matches!(saving.step, Step::Asked | Step::Failed(_)) || saving.wanted.check().is_err() {
            return Ok(());
        }
        let connect = self.computers.get(&saving.computer).filter(|c| c.up()).map(|c| c.connect.clone());
        let to = if self.surface.saves() {
            Some(std::env::temp_dir().join(format!("sw8-download-{id}")))
        } else {
            std::env::home_dir().map(|home| home.join("Downloads"))
        };
        let (Some(connect), Some(to)) = (connect, to) else {
            saving.step = Step::Failed(NOT_CONNECTED.into());
            return self.tell_saving();
        };
        saving.step = Step::Runs(0);
        saving.stop = Arc::default();
        let (stop, wanted, proxy) = (saving.stop.clone(), saving.wanted.clone(), self.proxy.clone());
        let (project, addon, release) = (saving.project, saving.addon.clone(), saving.release.clone());
        thread::spawn(move || {
            let (size, mut told) = (wanted.size().max(1), 0);
            let result = wanted.save(
                &to,
                |action, input| {
                    let (addon, action, release) = (addon.clone(), action.into(), Some(release.clone()));
                    match daemon::change(
                        &connect,
                        &Request::AddonRun { project, addon, action, release, input },
                    )? {
                        Reply::AddonOutput(output) => Ok(output.stdout),
                        _ => Err(UNEXPECTED.into()),
                    }
                },
                |written| {
                    let percent = (written.saturating_mul(100) / size).min(100) as u8;
                    if percent != told {
                        told = percent;
                        let _ = proxy.send_event(Event::Saving { id, percent });
                    }
                    !stop.load(Ordering::Relaxed)
                },
            );
            let _ = proxy.send_event(Event::Saved { id, result: result.map(|name| to.join(name)) });
        });
        self.tell_saving()
    }

    fn saved(&mut self, id: Uuid, result: Result<PathBuf, String>) -> anyhow::Result<()> {
        // Only the folder that was made for this download, in the temporary folder.
        let temp = std::env::temp_dir().join(format!("sw8-download-{id}"));
        let remove = move || drop(std::fs::remove_dir_all(temp));
        let phone = self.surface.saves();
        let Some(saving) = self.saving.as_mut().filter(|s| s.id == id) else {
            // Stopped, but it was done before the thread saw that. In Downloads it stays.
            remove();
            return Ok(());
        };
        match result {
            Ok(path) if phone => {
                self.saving = None;
                self.surface.save(path, Box::new(remove));
            }
            Ok(path) => saving.step = Step::Saved(path),
            Err(e) => {
                saving.step = Step::Failed(e);
                remove();
            }
        }
        self.tell_saving()
    }

    /// The page takes no new action. After its running ones it gives its last action, then its
    /// view goes, which ends its timers and its channel to this client.
    fn leave_panel(&mut self) -> anyhow::Result<()> {
        let Some(left) = self.panel.take() else { return Ok(()) };
        self.tell_host("panelLink", &Value::Null)?;
        // A question of a page that is gone. A download that runs goes on.
        if self.saving.as_ref().is_some_and(|s| s.panel == left.id && matches!(s.step, Step::Asked)) {
            self.saving = None;
            self.tell_saving()?;
        }
        left.stops.iter().for_each(|(_, stop)| stop.stop());
        let asked = self.surface.panel_place(left.id, None).and_then(|()| match left.running {
            0 => left.ask_leave(&*self.surface, &self.proxy),
            _ => Ok(()),
        });
        if let Err(e) = asked {
            // It cannot be asked for its last action, so it goes without.
            self.surface.panel_close(left.id);
            return Err(e);
        }
        self.leaving.push(left);
        Ok(())
    }

    /// The window goes at once. The process waits at most 15 s for the last actions of pages.
    fn quit(&mut self) -> anyhow::Result<()> {
        self.quitting = Some(Instant::now() + Duration::from_secs(15));
        self.hang_up();
        self.tell_host("called", &Value::Null)?;
        self.surface.hide();
        self.close()
    }

    fn layout(&self) -> anyhow::Result<()> {
        match &self.panel {
            Some(panel) => self.surface.panel_place(panel.id, self.area),
            None => Ok(()),
        }
    }

    fn tell_host(&self, function: &str, value: &Value) -> anyhow::Result<()> {
        self.surface.host(&format!("{function}({})", serde_json::to_string(value)?), None)
    }

    /// Gives the paths as the command of `then`.
    fn pick(
        &self,
        files: bool,
        then: impl Fn(Vec<PathBuf>) -> Command + Send + 'static,
    ) -> anyhow::Result<()> {
        let proxy = self.proxy.clone();
        self.surface.pick(files, Box::new(move |paths| drop(proxy.send_event(Event::Host(then(paths))))))
    }
}

/// One document without any address, so it cannot load the files by itself. Only the scripts and styles that
/// carry the number of its policy count, so a text that becomes markup by mistake cannot act.
/// Style attributes are free, because WebKit's own `<select>` sets one.
pub fn page() -> String {
    include_str!("../../../app/ui/host.html")
        .replace("{nonce}", &Uuid::new_v4().simple().to_string())
        .replace("/* tokens.css */", include_str!("../../../app/ui/tokens.css"))
        .replace("/* composer.css */", include_str!("../../../app/ui/composer.css"))
        .replace("/* composer.js */", include_str!("../../../app/ui/composer.js"))
        .replace("/* markdown.js */", include_str!("../../../app/ui/markdown.js"))
}

/// A file of a panel at `addon://panel/`, with its type, or `None` for no such file. `source` is the
/// panel's `main.js`. Serve each with `PANEL_POLICY`.
pub fn panel_file<'a>(path: &str, source: &'a [u8]) -> Option<(&'static str, &'a [u8])> {
    match path {
        "/" => Some(("text/html", PANEL_PAGE.as_bytes())),
        "/main.js" => Some(("text/javascript", source)),
        "/markdown.js" => Some(("text/javascript", include_bytes!("../../../app/ui/markdown.js"))),
        "/boot.js" => Some(("text/javascript", include_bytes!("../../../app/ui/boot.js"))),
        _ => None,
    }
}
