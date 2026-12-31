//! Agents: start, stop, messages, and the rules that protect a conversation.

use crate::{
    Daemon, Result,
    adapter::{Controlled, Events, Extra, Launch},
    chat::Chat,
    db::Db,
    internal,
    package::{ChatMode, Release},
    process,
    terminal::{ANSWER_WAIT, Terminal},
};
use std::{
    collections::{BTreeMap, HashSet},
    fs::DirBuilder,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, atomic::Ordering},
    time::Duration,
};
use sw8_platform::Private;
use sw8_protocol::{
    AgentId, ProgramStatus, ProjectId, Size, TerminalId,
    client::{
        self, Agent, AgentState, Answer, ChatStatus, Conversation, Error, ErrorCode, MOST_SUBMITTED,
        Provider, QuestionPart, Rejection,
    },
};
use tokio::{
    sync::OwnedRwLockReadGuard,
    time::{Instant, sleep},
};
use uuid::Uuid;

/// For the first session event. Later ones still count.
const CONFIRM_WAIT: Duration = Duration::from_secs(10);
/// Of a start that no window asked for. The first window that attaches changes it.
pub const FIRST_SIZE: Size = Size { cols: 80, rows: 24 };
/// A CLI that ends by itself sooner is not started again, so a broken one cannot loop.
const LEAST_RUN: Duration = Duration::from_secs(30);
/// Between two looks at the events of a launch. Each is one `stat` for each running agent.
const LOOK_AGAIN: Duration = Duration::from_millis(50);
const TELL_AGAIN: Duration = Duration::from_secs(1);
/// After Enter. A CLI that does not work by then took it as something else, for example a command.
const TAKEN: Duration = Duration::from_secs(5);
/// The text goes in one frame.
const MOST_LINES: u32 = 5000;
const STATES: [&str; 7] = ["idle", "working", "done", "blocked", "error", "stopped", "limit"];
/// With these its CLI waits for a message.
pub const WAITS: [&str; 3] = ["idle", "done", "error"];

/// An agent as the folder of its project and the database have it.
pub struct AgentRow {
    pub agent: Agent,
    /// The conversation that the last start must open.
    pub expected: Option<String>,
    /// What its provider says about a dialog before that.
    pub setup: Option<String>,
    /// The conversation can have content, so a blank one must not replace it.
    pub used: bool,
    pub unsent_input: bool,
    /// See `Session::copied`.
    pub copied: bool,
    /// It had options here, but for another conversation than it has now.
    pub lost_options: bool,
}

/// For the name that a user gives an agent or a project, in words for the field where they typed it.
/// Commands find it by its name. It is shown in terminals and goes into messages, where a control
/// character would press a key.
pub fn check_name(name: &str) -> Result<()> {
    let problem = match name {
        _ if name.trim().is_empty() => "Type a name.",
        _ if name.contains(char::is_control) => "A name has one line.",
        _ => return Ok(()),
    };
    Err(Error::new(ErrorCode::InvalidRequest, problem))
}

/// Decides about input to an agent's terminal.
pub struct Guard {
    pub agent: AgentId,
    db: Arc<Mutex<Db>>,
    /// Of its provider. Its CLI can use the files of it, so they stay while it runs.
    pub release: Arc<Release>,
    state: Mutex<GuardState>,
    /// Since its CLI started.
    since: Instant,
}

struct GuardState {
    expected: Option<String>,
    /// Why the conversation is not confirmed. `None`: it is.
    unconfirmed: Option<String>,
    /// The confirmed conversation, as recorded.
    session: Option<String>,
    setup: Option<String>,
    stopping: bool,
    /// The same two values as in the database.
    used: bool,
    unsent_input: bool,
    /// When the last input ended with Enter.
    entered: Option<Instant>,
    events: Events,
    /// What the program tells its terminal. It counts more than the events.
    reported: Option<ProgramStatus>,
    /// Its chat says that work is open beside the turns, see `ChatStatus::background`.
    background: bool,
    works: bool,
    turns: u64,
}

impl GuardState {
    fn status(&self) -> Option<&ProgramStatus> {
        self.reported.as_ref()
    }

    fn is(&self, state: &str) -> bool {
        self.status().is_some_and(|s| s.state == state)
    }

    /// A dialog of the CLI stands before the conversation.
    fn asks_first(&self) -> bool {
        !self.stopping && self.unconfirmed.is_some() && self.is("blocked")
    }

    fn is_waiting(&self) -> bool {
        WAITS.iter().any(|state| self.is(state))
    }

    /// Why its conversation is not open, if so.
    fn opened(&self) -> std::result::Result<(), String> {
        match self.open() {
            Err(Rejection::Stopping) => Err("it stops".into()),
            Err(_) => Err("its conversation is not open yet".into()),
            Ok(()) => Ok(()),
        }
    }

    /// Why its CLI does not wait with its conversation open, if so.
    fn waiting(&self) -> std::result::Result<(), String> {
        self.opened()?;
        match self.status() {
            Some(_) if self.is_waiting() => Ok(()),
            Some(status) => Err(format!("its status is {}", described(status))),
            None => Err("it reports no status".into()),
        }
    }

    /// Why a message into its terminal would go wrong or nowhere, if so. A CLI that works takes it during
    /// its turn. A dialog would take it as its answer, and it would join a line that somebody types.
    fn takes_message(&self) -> std::result::Result<(), String> {
        self.opened()?;
        match self.status() {
            Some(status) if status.state == "blocked" => {
                return Err(format!("its status is {}", described(status)));
            }
            Some(_) => {}
            None => return Err("it reports no status".into()),
        }
        match self.unsent_input && self.entered.is_none_or(|at| at.elapsed() < TAKEN) {
            true => Err("there may be unsent input in its terminal".into()),
            false => Ok(()),
        }
    }

    /// The turns before a message that goes in now: a CLI that works takes it in the turn that runs.
    fn turns_before(&self) -> u64 {
        self.turns - u64::from(self.works)
    }

    fn open(&self) -> std::result::Result<(), Rejection> {
        match (self.stopping, &self.unconfirmed) {
            (true, _) => Err(Rejection::Stopping),
            (false, Some(_)) => Err(Rejection::Unconfirmed),
            (false, None) => Ok(()),
        }
    }
}

fn described(status: &ProgramStatus) -> String {
    let kind = status.kind.as_deref().map_or(String::new(), |kind| format!(" ({kind})"));
    format!("{}{kind}", status.state)
}

impl Guard {
    pub fn new(row: &AgentRow, db: Arc<Mutex<Db>>, release: Arc<Release>) -> Guard {
        Guard {
            agent: row.agent.id,
            db,
            release,
            since: Instant::now(),
            state: Mutex::new(GuardState {
                expected: row.expected.clone(),
                unconfirmed: Some("its provider has not reported the conversation yet".into()),
                session: None,
                setup: row.setup.clone(),
                stopping: false,
                used: row.used,
                unsent_input: row.unsent_input,
                entered: None,
                events: Events::default(),
                works: false,
                reported: None,
                background: false,
                turns: 0,
            }),
        }
    }

    /// For a chat that runs the CLI alone. Its program names the conversation, and only a terminal can hold
    /// unsent input.
    pub fn for_chat(row: &AgentRow, db: Arc<Mutex<Db>>, release: Arc<Release>) -> Guard {
        let guard = Guard::new(row, db, release);
        {
            let mut s = guard.state();
            (s.expected, s.unsent_input) = (None, false);
        }
        guard
    }

    fn state(&self) -> MutexGuard<'_, GuardState> {
        self.state.lock().unwrap()
    }

    /// The chat's program names the conversation at its start, and again when it changes.
    pub fn chat_session(&self, id: &str) {
        let mut s = self.state();
        let first = s.unconfirmed.is_some();
        let db = self.db.lock().unwrap();
        let record = || -> Result<bool> {
            db.saw_origin(self.agent, id).map_err(internal)?;
            // A later one is a new conversation in the same CLI.
            db.saw_session(self.agent, id, !first)?;
            db.used(self.agent)
        };
        match record() {
            Ok(used) => {
                (s.expected, s.unconfirmed, s.used) = (Some(id.into()), None, used);
                s.session = Some(id.into());
            }
            Err(e) if first => s.unconfirmed = Some(format!("cannot record its conversation: {}", e.message)),
            Err(e) => eprintln!("agent {}: cannot record its conversation: {}", self.agent, e.message),
        }
    }

    /// What the chat's program says about the CLI, under the names of a terminal's status.
    pub fn chat_status(&self, status: &ChatStatus) {
        let (state, kind) = match &status.state[..] {
            "working" | "thinking" => ("working", None),
            "waiting" => ("blocked", Some("question".to_owned())),
            other => (other, None),
        };
        let mut s = self.state();
        // The CLI keeps the conversation from its first turn on, not before.
        if state == "working" && !s.used {
            s.used = self.db.lock().unwrap().set_used(self.agent).is_ok();
        }
        s.background = status.background;
        s.reported = Some(ProgramStatus { state: state.into(), kind });
        self.look_at_status(&mut s);
    }

    /// The turns before a message to the chat, or why the agent cannot take one now. The chat's program gives
    /// it to the CLI in any turn and beside any question.
    pub fn allow_chat(&self) -> std::result::Result<u64, String> {
        let s = self.state();
        s.opened()?;
        Ok(s.turns_before())
    }

    /// Records the input before it reaches the CLI. An error: it must not.
    pub fn allow(&self, input: &[u8], submitted: bool) -> std::result::Result<(), Rejection> {
        let mut s = self.state();
        if !submitted && s.asks_first() {
            return if is_setup_key(input) { Ok(()) } else { Err(Rejection::Unconfirmed) };
        }
        s.open()?;
        if submitted && s.is("blocked") {
            return Err(Rejection::Blocked);
        }
        match is_typing(input) {
            true => self.typed(&mut s, input),
            false => Ok(()),
        }
    }

    fn typed(&self, s: &mut GuardState, input: &[u8]) -> std::result::Result<(), Rejection> {
        let db = self.db.lock().unwrap();
        let record = || -> Result<()> {
            if !s.used {
                db.set_used(self.agent)?;
            }
            if !s.unsent_input {
                db.set_unsent(self.agent, true).map_err(internal)?;
            }
            Ok(())
        };
        if let Err(e) = record() {
            eprintln!("agent {}: input refused, cannot record it: {e}", self.agent);
            return Err(Rejection::NotRecorded);
        }
        (s.used, s.unsent_input) = (true, true);
        let enter = [&b"\r"[..], b"\n", b"\x1b[13u"].iter().any(|enter| input.ends_with(enter));
        s.entered = enter.then(Instant::now);
        Ok(())
    }

    /// Records a message that nobody typed. The turns before it, or why the agent cannot take it now.
    pub fn allow_message(&self, text: &[u8]) -> std::result::Result<u64, String> {
        let mut s = self.state();
        s.takes_message()?;
        self.typed(&mut s, text).map_err(|_| "cannot record the message".to_owned())?;
        // A CLI that works took it with the Enter. One that waits shows that when it begins to work.
        if s.works {
            self.sent(&mut s);
        }
        Ok(s.turns_before())
    }

    /// The terminal did not take the message.
    pub fn not_sent(&self) {
        self.sent(&mut self.state());
    }

    fn sent(&self, s: &mut GuardState) {
        // If this fails it only looks unsent for longer.
        s.unsent_input = self.db.lock().unwrap().set_unsent(self.agent, false).is_err();
    }

    pub fn reports(&self, status: Option<ProgramStatus>) {
        let mut s = self.state();
        s.reported = status;
        self.look_at_status(&mut s);
    }

    fn look_at_status(&self, s: &mut GuardState) {
        let works = s.is("working");
        if works && !s.works {
            s.turns += 1;
            // It took what was entered.
            if s.unsent_input && s.entered.is_some() {
                self.sent(s);
            }
        }
        s.works = works;
    }

    /// The whole content of the events file until now.
    fn learn(&self, events: Events) {
        let mut s = self.state();
        match absorb(&self.db.lock().unwrap(), self.agent, s.expected.as_deref(), &events) {
            Ok(used) => {
                s.used = used;
                s.unconfirmed = None;
                s.session = events.last.clone();
            }
            // Confirmed is confirmed. Only the record waits for the next event.
            Err(reason) if s.unconfirmed.is_none() => eprintln!("agent {}: {reason}", self.agent),
            Err(reason) => s.unconfirmed = Some(reason),
        }
        s.events = events;
        self.look_at_status(&mut s);
    }

    /// No more input from now on.
    pub fn stop(&self) {
        self.state().stopping = true;
    }

    /// Closes the input if the CLI waits and nobody has typed. Stricter than for a message: a restart
    /// would lose the text for good.
    fn pause(&self) -> std::result::Result<(), String> {
        let mut s = self.state();
        s.waiting()?;
        if s.background || s.events.background {
            return Err("work of its CLI is open in the background".into());
        }
        if s.unsent_input {
            return Err("there may be unsent input in its terminal".into());
        }
        s.stopping = true;
        Ok(())
    }

    /// Closes the input unless the CLI works, whatever was typed. For the user's own change to structured mode:
    /// nobody can see the CLI's input line, and the user chose to lose a half-typed one. A CLI that starts or
    /// shows a dialog has nothing to lose, and the chat opens the conversation of this start.
    fn leave(&self) -> std::result::Result<(), String> {
        let mut s = self.state();
        if s.unconfirmed.is_none() && s.is("working") {
            return Err("it works".into());
        }
        s.stopping = true;
        Ok(())
    }

    /// Opens the input again.
    pub fn go_on(&self) {
        self.state().stopping = false;
    }

    /// What the CLI asks the user and waits for, if so.
    pub fn asks(&self) -> Option<String> {
        let s = self.state();
        let question = s.events.questions.last();
        let asks = !s.stopping && (s.is("blocked") || question.is_some());
        asks.then(|| match (question, s.status().and_then(|status| status.kind.as_deref())) {
            (Some(q), _) if q.parts.iter().any(|part| part.secret) => "Asks for a password.".into(),
            // The text can be a whole plan, and a question of several parts has none.
            (Some(q), _) => {
                let texts = std::iter::once(&q.text).chain(q.parts.first().map(|part| &part.text));
                let short = |text: &&String| !text.is_empty() && text.len() <= 400;
                texts.take_while(|text| text.len() <= 400).find(short).unwrap_or(&q.header).clone()
            }
            (None, Some("permission")) => "Asks for a permission.".into(),
            (None, Some("auth")) => "Asks you to sign in.".into(),
            (None, _) => "Asks you something.".into(),
        })
    }

    pub fn works(&self) -> bool {
        self.state().works
    }

    /// The limits that the CLI reached in this run, after the first `known` ones.
    pub fn limits(&self, known: usize) -> Vec<(String, Option<u64>)> {
        self.state().events.limits.iter().skip(known).cloned().collect()
    }

    /// Of its CLI, if its addon says it.
    pub fn version(&self) -> Option<String> {
        self.state().events.version.clone()
    }

    pub fn waits(&self) -> bool {
        self.state().is_waiting()
    }

    fn describe(&self, agent: &mut Agent) {
        let s = self.state();
        agent.state = match (s.stopping, &s.unconfirmed) {
            (true, _) => AgentState::Stopping,
            (_, Some(_)) => AgentState::Starting,
            _ => AgentState::Running,
        };
        // The caller read the agent before this state, and the conversation can be confirmed in between.
        if s.session.is_some() {
            agent.native_session = s.session.clone();
        }
        agent.status = s.status().cloned();
        agent.turns = s.turns;
        agent.setup = s.asks_first().then(|| {
            s.setup.clone().unwrap_or_else(|| "It asks something before it opens the conversation".into())
        });
        show(&s.events, agent);
        agent.questions = s.events.questions.clone();
    }
}

/// Until it drops, its agent shows `Starting`, also before the start has a terminal.
struct Queued(Arc<Daemon>, AgentId);

impl Drop for Queued {
    fn drop(&mut self) {
        let mut queued = self.0.queued.lock().unwrap();
        if let Some(at) = queued.iter().position(|id| *id == self.1) {
            queued.swap_remove(at);
        }
    }
}

/// A change of an agent's run. Each, also a stop, takes the agent's lock first and sets its mark under it,
/// so that the changes of one agent happen in the order they came and the last one wins. Nothing waits
/// for the project's permit under an agent's lock: a project that goes on or off waits for an action,
/// which holds a permit and can wait for that lock to stop the agent.
#[derive(Clone, Copy)]
pub enum Run {
    /// The daemon's own: only while nobody stopped the agent and its project or draft is on.
    ByItself,
    /// Also after a stop by hand. A draft's setup agent turns its draft on. `new`: see
    /// `Request::AgentStart`.
    ByHand { new: bool },
    /// Ends the CLI, then starts it like a start by hand.
    Restart,
}

/// What runs an agent's CLI: a terminal, or a chat whose program runs the CLI alone.
#[derive(Clone)]
pub enum Runner {
    Terminal(Arc<Terminal>),
    Chat(Arc<Chat>),
}

impl Runner {
    pub fn guard(&self) -> Option<&Guard> {
        match self {
            Runner::Terminal(t) => t.guard.as_ref(),
            Runner::Chat(chat) => chat.guard.as_ref(),
        }
    }

    pub fn terminal(&self) -> Option<&Arc<Terminal>> {
        match self {
            Runner::Terminal(t) => Some(t),
            Runner::Chat(_) => None,
        }
    }

    /// Of its folder in the runtime.
    pub fn id(&self) -> TerminalId {
        match self {
            Runner::Terminal(t) => t.id,
            Runner::Chat(chat) => chat.launch,
        }
    }

    pub fn project(&self) -> ProjectId {
        match self {
            Runner::Terminal(t) => t.project,
            Runner::Chat(chat) => chat.project,
        }
    }

    pub fn same(&self, other: &Runner) -> bool {
        self.id() == other.id()
    }

    pub fn ended(&self) -> bool {
        match self {
            Runner::Terminal(t) => t.ended(),
            Runner::Chat(chat) => chat.ended(),
        }
    }

    pub fn size(&self) -> Size {
        self.terminal().map_or(FIRST_SIZE, |t| t.info().size)
    }

    pub async fn kill(&self) -> Result<()> {
        match self {
            Runner::Terminal(t) => t.kill().await,
            Runner::Chat(chat) => chat.kill().await,
        }
    }

    async fn wait_gone(&self) -> Result<()> {
        match self {
            Runner::Terminal(t) => t.wait_gone().await,
            Runner::Chat(chat) => chat.wait_gone().await,
        }
    }

    fn last_exit(&self) -> String {
        match self {
            Runner::Terminal(t) => t.last_exit(),
            Runner::Chat(chat) => chat.last_exit(),
        }
    }
}

fn show(events: &Events, agent: &mut Agent) {
    agent.signals = events.signals.values().cloned().collect();
    agent.missing = events.conversation_missing;
    if let Some(ids) = &events.controls {
        let all = std::mem::take(&mut agent.controls);
        agent.controls = ids.iter().filter_map(|id| all.iter().find(|c| c.id == *id).cloned()).collect();
    }
}

/// Records what the events of a launch say about the conversation. The error says why they do not
/// confirm it. The answer says if the conversation can have content.
fn absorb(
    db: &Db,
    agent: AgentId,
    expected: Option<&str>,
    events: &Events,
) -> std::result::Result<bool, String> {
    let (Some(first), Some(last)) = (&events.first, &events.last) else {
        return Err("its provider has not reported the conversation yet".into());
    };
    if expected.is_none() || Some(&first[..]) != expected && events.from.as_deref() != expected {
        return Err(format!("it opened the conversation {first:?}, not {:?}", expected.unwrap_or_default()));
    }
    let store = || -> Result<bool> {
        db.saw_origin(agent, first).map_err(internal)?;
        // One that began inside the CLI is empty until something happens in it.
        db.saw_session(agent, last, first != last)?;
        if events.used {
            db.set_used(agent)?;
        }
        db.used(agent)
    };
    store().map_err(|e| format!("cannot record its conversation: {e}"))
}

/// Removes one key from the start of `input`, if it is one of `keys`.
fn strip<'a>(input: &'a [u8], keys: &[&str]) -> Option<&'a [u8]> {
    keys.iter().find_map(|key| input.strip_prefix(key.as_bytes()))
}

/// What a terminal sends without a key: focus changes and mouse reports.
fn strip_report(input: &[u8]) -> Option<&[u8]> {
    if let Some(rest) = strip(input, &["\x1b[I", "\x1b[O"]) {
        return Some(rest);
    }
    let rest = input.strip_prefix(b"\x1b[<")?;
    let digits = rest.iter().take_while(|b| b.is_ascii_digit() || **b == b';').count();
    matches!(rest.get(digits), Some(b'M' | b'm')).then(|| &rest[digits + 1..])
}

fn is_typing(mut input: &[u8]) -> bool {
    while let Some(rest) = strip_report(input) {
        input = rest;
    }
    !input.is_empty()
}

/// Single keys that can answer a dialog. Never text: this is before anybody knows the conversation.
fn is_setup_key(mut input: &[u8]) -> bool {
    const ARROWS: [&str; 8] =
        ["\x1b[A", "\x1b[B", "\x1b[C", "\x1b[D", "\x1bOA", "\x1bOB", "\x1bOC", "\x1bOD"];
    const KEYS: [&str; 4] = ["\r", "\t", "\x1b[13u", "\x1b[27u"];
    while !input.is_empty() {
        input = match strip_report(input).or_else(|| strip(input, &ARROWS)).or_else(|| strip(input, &KEYS)) {
            Some(rest) => rest,
            // Escape alone. Before anything else it is the start of another key.
            None => return input == b"\x1b",
        };
    }
    true
}

/// What somebody sends to an agent. Other control characters could press keys in a terminal.
fn message(text: &str, from: Option<&str>) -> Result<String> {
    let invalid = |m: String| Err(Error::new(ErrorCode::InvalidRequest, m));
    // The CLI starts no turn for it, so it would look lost.
    if text.trim().is_empty() {
        return invalid("the message is empty".into());
    }
    if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return invalid("the message has control characters".into());
    }
    let from = from.map_or(String::new(), |name| format!("[{name}] "));
    Ok(format!("{from}{text}"))
}

/// A message as one paste and Enter.
fn pasted(text: &str) -> Result<String> {
    let invalid = |m: String| Err(Error::new(ErrorCode::InvalidRequest, m));
    let all = format!("\x1b[200~{text}\x1b[201~\r");
    match all.len() > MOST_SUBMITTED {
        true => invalid(format!("the message has more than {MOST_SUBMITTED} bytes")),
        false => Ok(all),
    }
}

fn joined_by_chat(guard: &Guard) -> bool {
    guard.release.manifest.agent.as_ref().and_then(|adapter| adapter.chat) == Some(ChatMode::Beside)
}

/// Nothing reaches an archived agent, see `Request::AgentArchive`.
pub fn not_archived(agent: &Agent) -> Result<()> {
    if !agent.archived {
        return Ok(());
    }
    let (name, id) = (&agent.name, agent.id);
    let message = format!("{name} is archived, bring it back with: sw8shop agent unarchive {id}");
    Err(Error::new(ErrorCode::NotEnabled, message))
}

fn not_ready(name: &str, reason: &str) -> Error {
    Error::new(ErrorCode::NotReady, format!("the agent {name:?} got nothing: {reason}"))
}

impl Daemon {
    pub fn agents(&self) -> Result<Vec<Agent>> {
        Ok(self.rows()?.into_iter().map(|row| self.with_state(row.agent)).collect())
    }

    pub fn rows(&self) -> Result<Vec<AgentRow>> {
        let running: HashSet<AgentId> = self.runners.lock().unwrap().keys().copied().collect();
        self.db.lock().unwrap().agents(&running).map_err(internal)
    }

    pub fn agent(&self, id: AgentId) -> Result<AgentRow> {
        let rows = self.rows()?;
        let found = rows.into_iter().find(|row| row.agent.id == id);
        found.ok_or_else(|| Error::new(ErrorCode::NotFound, format!("no agent {id}")))
    }

    pub fn agent_now(&self, id: AgentId) -> Result<Agent> {
        Ok(self.with_state(self.agent(id)?.agent))
    }

    /// Its own addon takes its calls.
    pub fn has_own_calls(&self, id: AgentId) -> Result<bool> {
        let row = self.agent(id)?.agent;
        let release = match self.agent_runner(id).as_ref().and_then(|runner| runner.guard()) {
            Some(guard) => guard.release.clone(),
            None => self.release_of(row.project, &row.provider)?,
        };
        Ok(release.manifest.agent.as_ref().is_some_and(|adapter| adapter.calls.is_some()))
    }

    fn with_state(&self, mut agent: Agent) -> Agent {
        let selected = self.release_of(agent.project, &agent.provider).ok();
        if let Some(release) = &selected
            && let Some(adapter) = &release.manifest.agent
        {
            agent.controls = adapter.controls.clone();
            agent.chat = adapter.chat.is_some();
            (agent.compacts, agent.auto_compacts, agent.clones) =
                (adapter.compact, adapter.auto_compact, adapter.clone);
            agent.compacts_text = adapter.compact_text;
            agent.sends_now = adapter.send_now;
            agent.calls = adapter.calls.clone();
            // The project can have another release than this computer, and only that one has a page.
            let here = self.catalog.lock().unwrap().release(&agent.provider);
            let page = here.is_ok_and(|release| release.manifest.setup.is_some());
            agent.controls.iter_mut().for_each(|control| control.setup &= page);
        }
        if let Some(mut limit) = agent.limit {
            limit.goes_on = self.goes_on(&agent);
            agent.limit = Some(limit);
        }
        agent.call = self.open_call(agent.id);
        agent.context = self.chat_that_runs(agent.id).and_then(|chat| chat.context());
        let pending = self.pending.lock().unwrap().get(&agent.id).copied();
        agent.pending = pending.map(|(what, _)| what.into());
        agent.pending_runs = pending.is_some_and(|(_, runs)| runs);
        if let Some(runner) = self.agent_runner(agent.id) {
            if let Some(guard) = runner.guard() {
                guard.describe(&mut agent);
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let holds = agent.limit.is_some_and(|limit| limit.resets.is_none_or(|at| at > now));
                if let Some(status) = &mut agent.status
                    && holds
                    && !["working", "blocked"].contains(&&status.state[..])
                {
                    *status = ProgramStatus { state: "limit".into(), kind: None };
                }
                let relimit = self.relimit.lock().unwrap();
                if let Some(old) = relimit.get(&agent.id).filter(|r| r.launch == runner.id()) {
                    agent.auto_compact_waits =
                        Some(sw8_protocol::client::LimitWaits { tokens: agent.auto_compact });
                    agent.auto_compact = old.old;
                }
                drop(relimit);
                agent.sends_now = guard.release.manifest.agent.as_ref().is_some_and(|a| a.send_now);
                agent.compacts_text = guard.release.manifest.agent.as_ref().is_some_and(|a| a.compact_text);
                let adapter = guard.release.manifest.agent.as_ref();
                agent.chat = adapter.is_some_and(|a| a.chat.is_some());
                agent.compacts = adapter.is_some_and(|a| a.compact);
                agent.auto_compacts = adapter.is_some_and(|a| a.auto_compact);
                agent.clones = adapter.is_some_and(|a| a.clone);
                agent.calls = adapter.and_then(|a| a.calls.clone());
                agent.taken =
                    runner.terminal().is_some() && adapter.is_some_and(|a| a.chat == Some(ChatMode::Alone));
                let other = selected.filter(|release| release.digest != guard.release.digest);
                agent.next_version = other.map(|release| release.manifest.version.clone());
            }
            if runner.ended() {
                agent.state = AgentState::Stopping;
            }
            agent.terminal = runner.terminal().map(|t| t.id);
            (agent.runs_as, agent.runs_in) = self.runs_as(&agent, runner.id());
        } else {
            agent.terminal = None;
            if self.queued.lock().unwrap().contains(&agent.id) {
                agent.state = AgentState::Starting;
            }
            if let Some(events) = self.failed_launches.lock().unwrap().get(&agent.id) {
                show(events, &mut agent);
            }
            agent.problem = self.start_problems.lock().unwrap().get(&agent.id).cloned();
        }
        if agent.chat
            && agent.calls.is_none()
            && let Some((calls, missing)) = self.voice_of(agent.project)
        {
            (agent.calls, agent.calls_need) = (Some(calls), missing);
        }
        agent
    }

    /// See `Agent::runs_as` and `Agent::runs_in`.
    fn runs_as(&self, agent: &Agent, launch: TerminalId) -> (Option<String>, Option<String>) {
        let started = self.started_as.lock().unwrap().get(&agent.id).filter(|s| s.launch == launch).cloned();
        let Some(started) = started else { return (None, None) };
        let project = self.db.lock().unwrap().project(agent.project).ok().flatten();
        let now = project.map(|project| crate::adapter::names(&project.name, &agent.name));
        let runs_as = now.is_some_and(|now| now != started.names).then_some(started.names);
        let runs_in = (started.folder != agent.folder).then(|| started.folder.unwrap_or_else(|| ".".into()));
        (runs_as, runs_in)
    }

    /// See `AgentRename`.
    pub fn rename_agent(&self, id: AgentId, name: &str) -> Result<Agent> {
        let invalid = |m: String| Error::new(ErrorCode::InvalidRequest, m);
        let project = self.project(self.agent(id)?.agent.project)?;
        if self.drafts.lock().unwrap().contains_key(&project.id) {
            return Err(invalid("the setup agent of a draft keeps its name".into()));
        }
        check_name(name)?;
        if !self.db.lock().unwrap().rename_agent(project.id, id, name)? {
            return Err(invalid(format!("{} already has an agent named {name}.", project.name)));
        }
        self.agent_now(id)
    }

    pub fn favorite_agent(&self, id: AgentId, favorite: bool) -> Result<Agent> {
        self.db.lock().unwrap().change_agent(id, |settings| settings.favorite = favorite)?;
        self.agent_now(id)
    }

    pub fn move_agent(&self, id: AgentId, before: Option<AgentId>) -> Result<Agent> {
        let project = self.agent(id)?.agent.project;
        if !self.db.lock().unwrap().move_agent(project, id, before)? {
            let message = "an agent moves only among the agents of its project";
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        self.agent_now(id)
    }

    pub fn providers(&self, project: ProjectId) -> Result<Vec<Provider>> {
        self.project(project)?;
        let all = self.addons(project)?;
        let releases = all.iter().filter_map(|addon| self.release_of(project, addon).ok());
        let providers = releases.filter(|release| release.manifest.agent.is_some());
        Ok(providers.map(|r| Provider { id: r.manifest.id.clone(), name: r.manifest.name.clone() }).collect())
    }

    pub fn add_agent(
        &self,
        project: ProjectId,
        name: String,
        provider: String,
        [model, effort]: [Option<String>; 2],
        folder: Option<String>,
        conversation: Option<Conversation>,
    ) -> Result<Agent> {
        let invalid = |m: String| Error::new(ErrorCode::InvalidRequest, m);
        let named = self.project(project)?.name;
        check_name(&name)?;
        if self.release_of(project, &provider)?.manifest.agent.is_none() {
            return Err(invalid(format!("the addon {provider:?} has no agents")));
        }
        let began = conversation.as_ref().and_then(|c| c.folder.to_str()).map(String::from);
        let folder = self.own_folder(project, &provider, folder.or(began).as_deref())?;
        // They are shown in terminals.
        if model.iter().chain(&effort).any(|text| text.contains(char::is_control)) {
            return Err(invalid("a model or effort must be one line".into()));
        }
        let agent = Agent {
            model,
            effort,
            folder,
            native_session: conversation.map(|c| c.id),
            ..Agent::stopped(Uuid::new_v4(), project, name, provider)
        };
        if !self.db.lock().unwrap().add_agent(&agent)? {
            return Err(invalid(format!("{named} already has an agent named {}.", agent.name)));
        }
        Ok(self.with_state(agent))
    }

    /// See `AgentFolder`.
    pub fn set_folder(&self, id: AgentId, folder: Option<&str>) -> Result<Agent> {
        let agent = self.agent(id)?.agent;
        if self.drafts.lock().unwrap().contains_key(&agent.project) {
            let message = "the setup agent of a draft starts in the draft's folder";
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        let folder = self.own_folder(agent.project, &agent.provider, folder)?;
        self.db.lock().unwrap().change_agent(id, |settings| settings.folder = folder)?;
        self.agent_now(id)
    }

    /// What somebody typed as an agent's folder, as its project keeps it. `None`: the project's folder.
    /// Links are followed here, once: the CLI's trust and the addon's links into the project go by the real
    /// path, so that is what the project keeps.
    fn own_folder(&self, project: ProjectId, provider: &str, typed: Option<&str>) -> Result<Option<String>> {
        let Some(typed) = typed else { return Ok(None) };
        let invalid = |m: String| Error::new(ErrorCode::InvalidRequest, m);
        let root = self.project(project)?.root;
        let root = sw8_platform::canonical(&root).map_err(|e| crate::at(&root, e))?;
        let real =
            sw8_platform::canonical(&root.join(typed)).map_err(|e| invalid(format!("{typed}: {e}")))?;
        let Ok(inside) = real.strip_prefix(&root) else {
            return Err(invalid(format!(
                "{typed} is outside the project. An agent starts in the project's folder or in a folder inside it."
            )));
        };
        if !real.is_dir() {
            return Err(invalid(format!("{typed} is not a folder")));
        }
        let parts: Option<Vec<&str>> = inside.iter().map(|part| part.to_str()).collect();
        // It is shown in terminals.
        let Some(folder) = parts.map(|parts| parts.join("/")).filter(|all| !all.contains(char::is_control))
        else {
            return Err(invalid(format!("{typed:?} has a name that cannot be shown")));
        };
        if folder.is_empty() {
            return Ok(None);
        }
        let release = self.release_of(project, provider)?;
        crate::adapter::knows_folders(&release)?;
        Ok(Some(folder))
    }

    /// Where the agent's CLI starts. A folder of its own must still be a real folder of the project, see
    /// `own_folder`: the project can come from another computer, and a folder can become a link.
    pub fn start_folder(&self, agent: &Agent) -> Result<PathBuf> {
        let root = self.project(agent.project)?.root;
        let Some(folder) = &agent.folder else { return Ok(root) };
        let wrong = |why: &dyn std::fmt::Display| {
            let (name, word) = (&agent.name, agent.word());
            let message = format!(
                "{name} cannot start in its folder {folder}: {why}. Make the folder, or change it with: \
                 sw8shop agent set {word} --folder PATH"
            );
            Error::new(ErrorCode::InvalidRequest, message)
        };
        let real_root = sw8_platform::canonical(&root).map_err(|e| crate::at(&root, e))?;
        let start = root.join(folder);
        match sw8_platform::canonical(&start) {
            Ok(real) if real == real_root.join(folder) && real.is_dir() => Ok(start),
            Ok(_) => Err(wrong(&"it is a link or no folder")),
            Err(e) => Err(wrong(&e)),
        }
    }

    pub fn agent_runner(&self, id: AgentId) -> Option<Runner> {
        self.runners.lock().unwrap().get(&id).cloned()
    }

    pub fn agent_terminal(&self, id: AgentId) -> Option<Arc<Terminal>> {
        self.agent_runner(id).and_then(|runner| runner.terminal().cloned())
    }

    pub fn agent_lock(&self, id: AgentId) -> Arc<tokio::sync::Mutex<()>> {
        self.agent_locks.lock().unwrap().entry(id).or_default().clone()
    }

    /// Returns after the CLI confirmed the conversation, or when the user must answer its setup
    /// first. Starts at the same time share one terminal.
    pub async fn start_agent(self: &Arc<Self>, id: AgentId, size: Size, run: Run) -> Result<Agent> {
        self.start_queued(self.queue(id), size, run).await
    }

    /// The folder of the agent's project, while it is as `ProjectCreate` made it: only sw8shop wrote into it.
    fn made_folder(&self, id: AgentId) -> Option<PathBuf> {
        let root = self.project(self.agent(id).ok()?.agent.project).ok()?.root;
        if !self.made_folders.lock().unwrap().contains(&root) {
            return None;
        }
        let mut entries = std::fs::read_dir(&root).ok()?;
        entries.all(|entry| entry.is_ok_and(|e| e.file_name() == crate::portable::FOLDER)).then_some(root)
    }

    async fn start_queued(self: &Arc<Self>, queued: Queued, size: Size, run: Run) -> Result<Agent> {
        let id = queued.1;
        let made = self.new_folders.lock().unwrap().remove(&id).or_else(|| self.made_folder(id));
        let started = self.confirmed_start(queued, size, made, run).await;
        match &started {
            Ok(_) => drop(self.start_problems.lock().unwrap().remove(&id)),
            Err(e) => self.start_failed(id, e),
        }
        started
    }

    /// The window offers to start it again with this reason.
    pub fn start_failed(&self, id: AgentId, e: &Error) {
        // It runs, read-only or with its conversation. And one that is off, or of a project that is
        // off, needs no reason.
        if !matches!(e.code, ErrorCode::Unconfirmed | ErrorCode::Conflict)
            && self.agent(id).is_ok_and(|row| self.keeps_up(row.agent.project))
            && !self.is_off(id)
        {
            self.start_problems.lock().unwrap().insert(id, e.message.clone());
        }
    }

    /// `made`: the folder that the approval of its project created.
    /// `queued` ends when the start has its terminal, which says the state from then on.
    /// A start by hand that waits for the install of its CLI lets the agent run from now on, so that a stop
    /// that comes meanwhile wins.
    async fn ready_to_start(&self, id: AgentId, run: Run) -> Result<OwnedRwLockReadGuard<()>> {
        let row = self.agent(id)?;
        not_archived(&row.agent)?;
        if let Some(ready) = self.cli_ready_now(&row.agent.provider) {
            return Ok(ready);
        }
        let by_hand = !matches!(run, Run::ByItself);
        if by_hand {
            self.power_draft(row.agent.project, true)?;
            self.set_off(row.agent.project, id, false)?;
        }
        let ready = self.cli_ready(&row.agent.provider).await;
        if by_hand && (self.is_off(id) || !self.keeps_up(row.agent.project)) {
            let message = format!("{} was stopped before it started", row.agent.name);
            return Err(Error::new(ErrorCode::NotEnabled, message));
        }
        Ok(ready)
    }

    async fn confirmed_start(
        self: &Arc<Self>,
        queued: Queued,
        size: Size,
        made: Option<PathBuf>,
        run: Run,
    ) -> Result<Agent> {
        let id = queued.1;
        let runner = {
            let _ready = self.ready_to_start(id, run).await?;
            let lock = self.agent_lock(id);
            let mut only_one = lock.lock().await;
            let agent = self.agent(id)?.agent;
            not_archived(&agent)?;
            let project = agent.project;
            if let Run::ByHand { .. } | Run::Restart = run {
                if let Run::Restart = run {
                    self.stop_running(id).await?;
                }
                self.power_draft(project, true)?;
                self.set_off(project, id, false)?;
            }
            let permit = loop {
                if let Some(permit) = self.try_start(project) {
                    break Arc::new(permit?);
                }
                drop(only_one);
                drop(self.may_start(project).await);
                only_one = lock.lock().await;
            };
            // A start by itself, or one that a stop overtook while it waited for the permit.
            not_archived(&self.agent(id)?.agent)?;
            if self.is_off(id) || !self.keeps_up(project) {
                let agent = self.agent(id)?.agent;
                let message =
                    format!("{} is stopped, start it with: sw8shop agent start {}", agent.name, agent.word());
                return Err(Error::new(ErrorCode::NotEnabled, message));
            }
            if let Run::ByHand { new: true } = run {
                if self.agent_runner(id).is_some_and(|runner| !runner.ended()) {
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        "the agent runs, so it keeps its conversation",
                    ));
                }
                // What its last CLI reported would bring the stored one back.
                if let Some(last) = self.agent(id)?.agent.terminal {
                    let _ = std::fs::remove_dir_all(self.home.launch(last));
                }
                self.db.lock().unwrap().forget_session(id)?;
            }
            let runner = self.agent_process(id, size, permit, made).await?;
            drop(queued);
            runner
        };
        let guard = runner.guard().ok_or_else(|| internal("the terminal has no agent"))?;
        let deadline = Instant::now() + CONFIRM_WAIT;
        loop {
            if runner.ended() {
                let message =
                    format!("the CLI ended {} instead of opening the conversation", runner.last_exit());
                return Err(conversation_failed(message));
            }
            let (reason, setup) = {
                let s = guard.state();
                (s.unconfirmed.clone(), s.asks_first())
            };
            let Some(reason) = reason.filter(|_| !setup) else { return self.agent_now(id) };
            if Instant::now() > deadline {
                let agent = self.agent(id)?.agent;
                let message = format!(
                    "{} is still starting: {reason}. Wait with: sw8shop agent wait {}",
                    agent.name,
                    agent.word()
                );
                return Err(Error::new(ErrorCode::Unconfirmed, message));
            }
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// In the background. A failure leaves the agent stopped with its problem.
    pub fn start_soon(self: &Arc<Self>, agents: Vec<AgentId>, size: Size) {
        for id in agents {
            let daemon = self.clone();
            let queued = self.queue(id);
            tokio::spawn(async move {
                if let Err(e) = daemon.start_queued(queued, size, Run::ByItself).await {
                    eprintln!("agent {id} did not start by itself: {}", e.message);
                }
            });
        }
    }

    fn queue(self: &Arc<Self>, id: AgentId) -> Queued {
        self.queued.lock().unwrap().push(id);
        Queued(self.clone(), id)
    }

    /// Without the agents that are archived or stopped by hand.
    pub fn team(&self, project: ProjectId) -> Result<Vec<AgentId>> {
        let all = self.rows()?.into_iter().filter(|row| row.agent.project == project);
        Ok(all.map(|row| row.agent.id).filter(|id| !self.is_off(*id)).collect())
    }

    /// Archived, or stopped by hand.
    fn is_off(&self, agent: AgentId) -> bool {
        let stopped = self.db.lock().unwrap().is_agent_off(agent).unwrap_or(false);
        stopped || self.agent(agent).is_ok_and(|row| row.agent.archived)
    }

    /// `false`: a start by hand, which also lets the daemon start it again by itself.
    pub fn set_off(&self, project: ProjectId, agent: AgentId, off: bool) -> Result<()> {
        self.db.lock().unwrap().set_agent_off(project, agent, off).map_err(internal)
    }

    /// Its agents run while it is on. A draft has its own switch.
    pub fn keeps_up(&self, project: ProjectId) -> bool {
        if let Some(draft) = self.drafts.lock().unwrap().get(&project) {
            return draft.on();
        }
        self.project(project).is_ok_and(|p| p.state != client::ProjectState::Off)
    }

    /// Of every project and draft that is on.
    pub fn start_projects(self: &Arc<Self>) {
        let start = || {
            self.place_drafts()?;
            let projects = self.db.lock().unwrap().projects().map_err(internal)?;
            projects.iter().for_each(|project| crate::portable::ignore_data(&project.root));
            for project in projects.into_iter().filter(|p| self.keeps_up(p.id)) {
                self.start_soon(self.team(project.id)?, FIRST_SIZE);
            }
            Ok::<_, Error>(())
        };
        if let Err(e) = start() {
            eprintln!("cannot start the agents of the projects that are on: {}", e.message);
        }
    }

    /// A draft's setup agent turns the draft off. Any other stays stopped until a start by hand. See `Run`
    /// for the order.
    pub async fn end_agent(self: &Arc<Self>, id: AgentId) -> Result<Agent> {
        let project = self.agent(id)?.agent.project;
        let lock = self.agent_lock(id);
        let _only_one = lock.lock().await;
        let draft = self.drafts.lock().unwrap().contains_key(&project);
        match draft {
            true => self.power_draft(project, false)?,
            false => self.set_off(project, id, true)?,
        }
        self.start_problems.lock().unwrap().remove(&id);
        self.taken.lock().unwrap().remove(&id);
        self.stop_running(id).await?;
        self.agent_now(id)
    }

    /// See `Request::AgentArchive`.
    pub async fn archive_agent(&self, id: AgentId) -> Result<Agent> {
        let project = self.agent(id)?.agent.project;
        let lock = self.agent_lock(id);
        let _only_one = lock.lock().await;
        if self.drafts.lock().unwrap().contains_key(&project) {
            let message = "a draft keeps its setup agent, delete the draft instead";
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        self.db.lock().unwrap().change_agent(id, |settings| settings.archived = true)?;
        self.start_problems.lock().unwrap().remove(&id);
        self.taken.lock().unwrap().remove(&id);
        self.stop_running(id).await?;
        self.agent_now(id)
    }

    /// See `Request::AgentUnarchive`.
    pub async fn unarchive_agent(self: &Arc<Self>, id: AgentId, name: Option<String>) -> Result<Agent> {
        let lock = self.agent_lock(id);
        let _only_one = lock.lock().await;
        let agent = self.agent(id)?.agent;
        if !agent.archived {
            return Err(Error::new(ErrorCode::InvalidRequest, format!("{} is not archived", agent.name)));
        }
        let name = name.unwrap_or(agent.name);
        check_name(&name)?;
        self.db.lock().unwrap().unarchive_agent(agent.project, id, &name)?;
        if !self.is_off(id) && self.keeps_up(agent.project) {
            self.start_soon(vec![id], FIRST_SIZE);
        }
        self.agent_now(id)
    }

    /// The CLI of the agent ended.
    pub fn ended(self: &Arc<Self>, runner: &Runner) {
        let Some(guard) = runner.guard() else { return };
        let (stopped, confirmed) = {
            let s = guard.state();
            (s.stopping, s.unconfirmed.is_none())
        };
        if stopped
            || self.stopping.load(Ordering::SeqCst)
            || !self.keeps_up(runner.project())
            || self.is_off(guard.agent)
        {
            return;
        }
        let ran = guard.since.elapsed();
        if confirmed && ran >= LEAST_RUN {
            return self.start_soon(vec![guard.agent], runner.size());
        }
        let problem = format!(
            "its CLI ended by itself {} after {} s, so it was not started again",
            runner.last_exit(),
            ran.as_secs()
        );
        self.start_problems.lock().unwrap().entry(guard.agent).or_insert(problem);
    }

    /// The chat that ran the CLI alone ended.
    pub fn chat_ended(self: &Arc<Self>, chat: &Chat, runner: &Runner) {
        self.session_ended(runner.id());
        let Some(guard) = runner.guard() else { return };
        let (stopped, confirmed) = {
            let s = guard.state();
            (s.stopping, s.unconfirmed.is_none())
        };
        if !confirmed && let Ok(events) = Events::read(&self.home.agent_events(runner.id())) {
            // The addon can say here what the user must do, for example sign in.
            self.failed_launches.lock().unwrap().insert(guard.agent, events);
        }
        let asks = !stopped && chat.problem().is_some_and(|problem| problem.terminal);
        if asks
            && !self.stopping.load(Ordering::SeqCst)
            && self.keeps_up(chat.project)
            && !self.is_off(guard.agent)
        {
            // The CLI asks something in its terminal first, and the chat goes on after it.
            self.taken.lock().unwrap().insert(guard.agent, false);
            return self.start_soon(vec![guard.agent], FIRST_SIZE);
        }
        self.ended(runner)
    }

    /// The running process of the agent, or a new one. The caller has the agent's lock.
    pub async fn agent_process(
        self: &Arc<Self>,
        id: AgentId,
        size: Size,
        permit: impl Send + 'static,
        made: Option<PathBuf>,
    ) -> Result<Runner> {
        if let Some(runner) = self.agent_runner(id) {
            if !runner.ended() && runner.guard().is_none_or(|guard| !guard.state().stopping) {
                return Ok(runner);
            }
            runner.wait_gone().await?;
        }
        let row = self.agent(id)?;
        let release = self.release_of(row.agent.project, &row.agent.provider)?;
        // The last process may have changed the conversation while no daemon was there to see it.
        self.read_last_events(&row).map_err(conversation_failed)?;
        let row = self.agent(id)?;
        let alone = release.manifest.agent.as_ref().and_then(|adapter| adapter.chat) == Some(ChatMode::Alone);
        if alone && !self.taken.lock().unwrap().contains_key(&id) {
            return self.start_alone(&row, release, made, permit).await;
        }

        let terminal = Uuid::new_v4();
        let runtime = self.home.launch(terminal);
        DirBuilder::new().private().create(&runtime).map_err(|e| crate::at(&runtime, e))?;
        let started = async {
            let launch: Launch = self
                .ask_adapter(&release, &["launch"], &row, Some((terminal, made)), Extra::None, permit)
                .await?;
            if launch.session.is_empty() {
                return Err(conversation_failed("the addon named no conversation"));
            }
            let mut env = launch.env;
            env.insert("SW8SHOP_AGENT".into(), id.to_string());
            self.db.lock().unwrap().store_agent(&row).map_err(internal)?;
            let agent = Some(Start { agent: id, expected: launch.session, setup: launch.setup, release });
            self.start_terminal(terminal, row.agent.project, launch.argv, size, env, agent).await
        }
        .await;
        self.failed_launches.lock().unwrap().remove(&id);
        match &started {
            Ok(_) => {
                if let Some(last) = row.agent.terminal {
                    let _ = std::fs::remove_dir_all(self.home.launch(last));
                }
            }
            Err(_) => {
                // The addon can say here what the user must do, for example sign in.
                if let Ok(events) = Events::read(&self.home.agent_events(terminal)) {
                    self.failed_launches.lock().unwrap().insert(id, events);
                }
                let _ = std::fs::remove_dir_all(&runtime);
            }
        }
        started.map(Runner::Terminal)
    }

    pub fn read_last_events(&self, row: &AgentRow) -> std::result::Result<(), String> {
        let Some(last) = row.agent.terminal else { return Ok(()) };
        let events = Events::read(&self.home.agent_events(last))?;
        // Without a confirmation nothing of it belongs to the agent.
        let _ = absorb(&self.db.lock().unwrap(), row.agent.id, row.expected.as_deref(), &events);
        Ok(())
    }

    /// For the time when nothing of the project runs: its folder can move now.
    pub fn settle_agents(&self, project: ProjectId) -> Result<()> {
        let rows = self.rows()?;
        rows.iter()
            .filter(|row| row.agent.project == project)
            .try_for_each(|row| self.read_last_events(row).map_err(internal))
    }

    /// Follows what the provider reports until the terminal ends.
    /// A terminal that the CLI took by itself goes back to the chat once its conversation is open and it waits.
    pub async fn watch_events(self: &Arc<Self>, runner: &Runner) {
        let Some(guard) = runner.guard() else { return };
        let path = self.home.agent_events(runner.id());
        let mut seen = 0;
        let mut back = false;
        let mut told = crate::notices::Seen::default();
        loop {
            // First, so the last look is after the end.
            let ended = runner.ended();
            let size = size_of(&path);
            if size != seen {
                match Events::read(&path) {
                    Ok(events) => guard.learn(events),
                    Err(e) => {
                        eprintln!("agent {}: {e}", guard.agent);
                        let mut s = guard.state();
                        if s.unconfirmed.is_some() {
                            s.unconfirmed = Some(e);
                        }
                    }
                }
                seen = size;
            }
            if ended {
                told.end(self, guard.agent);
                return;
            }
            told.look(self, guard);
            let taken_by_itself = self.taken.lock().unwrap().get(&guard.agent) == Some(&false);
            if !back && taken_by_itself && runner.terminal().is_some() {
                let s = guard.state();
                back = s.unconfirmed.is_none() && s.is_waiting();
                if back {
                    self.release_soon(guard.agent);
                }
            }
            sleep(LOOK_AGAIN).await;
        }
    }

    pub async fn stop_agent(&self, id: AgentId) -> Result<Agent> {
        let lock = self.agent_lock(id);
        let _only_one = lock.lock().await;
        self.stop_running(id).await?;
        self.agent_now(id)
    }

    /// The caller has the agent's lock.
    pub async fn stop_running(&self, id: AgentId) -> Result<()> {
        let row = self.agent(id)?;
        if let Some(runner) = self.agent_runner(id) {
            if let Some(guard) = runner.guard() {
                guard.stop();
            }
            runner.kill().await?;
            self.read_last_events(&row).map_err(internal)?;
        }
        Ok(())
    }

    /// The terminal of a running agent. When its CLI runs alone in a chat, the chat ends at once, and
    /// a terminal runs the CLI in the same conversation until `release_agent`.
    pub async fn take_agent(self: &Arc<Self>, id: AgentId, size: Size) -> Result<client::Terminal> {
        let row = self.agent(id)?;
        not_archived(&row.agent)?;
        let _ready = self.cli_ready(&row.agent.provider).await;
        let permit = self.may_start(row.agent.project).await?;
        let lock = self.agent_lock(id);
        let _only_one = lock.lock().await;
        let name = &row.agent.name;
        let chat = match self.agent_runner(id).filter(|runner| !runner.ended()) {
            Some(Runner::Terminal(t)) => return Ok(t.info()),
            Some(Runner::Chat(chat)) => chat,
            None => {
                let word = row.agent.word();
                let message = format!("{name} does not run, start it with: sw8shop agent start {word}");
                return Err(Error::new(ErrorCode::NotReady, message));
            }
        };
        // Whatever it does: a turn or a question ends here and goes on in the terminal, where the user sees it.
        chat.guard.as_ref().ok_or_else(|| internal("the chat runs no agent"))?.stop();
        self.taken.lock().unwrap().insert(id, true);
        chat.kill().await?;
        let started = self.agent_process(id, size, permit, None).await;
        let runner = started.inspect_err(|e| self.start_failed(id, e))?;
        runner.terminal().map(|t| t.info()).ok_or_else(|| internal("the agent runs in its chat again"))
    }

    /// In the background, until nothing stands in the way.
    fn release_soon(self: &Arc<Self>, id: AgentId) {
        let daemon = self.clone();
        tokio::spawn(async move {
            while let Err(e) = daemon.release_agent(id).await {
                eprintln!("agent {id}: it stays in its terminal: {}", e.message);
                if e.code != ErrorCode::NotReady {
                    return;
                }
                sleep(TELL_AGAIN).await;
            }
        });
    }

    /// Back to the chat after `take_agent`. Refused while its CLI works.
    pub async fn release_agent(self: &Arc<Self>, id: AgentId) -> Result<Agent> {
        let row = self.agent(id)?;
        let _ready = self.cli_ready(&row.agent.provider).await;
        let permit = self.may_start(row.agent.project).await?;
        let lock = self.agent_lock(id);
        let _only_one = lock.lock().await;
        if !self.taken.lock().unwrap().contains_key(&id) {
            return self.agent_now(id);
        }
        let Some(runner) = self.agent_runner(id).filter(|runner| !runner.ended()) else {
            self.taken.lock().unwrap().remove(&id);
            return self.agent_now(id);
        };
        let left = async {
            if let Some(terminal) = runner.terminal() {
                // One that does not answer hangs, and ends too.
                let _ = terminal.refresh(ANSWER_WAIT).await;
            }
            runner.guard().ok_or("it runs no agent")?.leave()
        };
        left.await.map_err(|reason: String| {
            let name = &row.agent.name;
            let message =
                format!("{name} stays in its terminal: {reason}. Finish that first, then try again.");
            Error::new(ErrorCode::NotReady, message)
        })?;
        self.taken.lock().unwrap().remove(&id);
        runner.kill().await?;
        self.read_last_events(&row).map_err(internal)?;
        let started = self.agent_process(id, FIRST_SIZE, permit, None).await;
        started.inspect_err(|e| self.start_failed(id, e))?;
        self.agent_now(id)
    }

    /// The provider keeps the conversation.
    pub async fn remove_agent(&self, id: AgentId) -> Result<()> {
        let lock = self.agent_lock(id);
        let _only_one = lock.lock().await;
        let row = self.agent(id)?;
        let project = row.agent.project;
        if self.drafts.lock().unwrap().contains_key(&project) {
            let message = "a draft keeps its setup agent, delete the draft instead";
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        if let Some(terminal) = self.agent_terminal(id) {
            if let Some(guard) = &terminal.guard {
                guard.stop();
            }
            terminal.kill().await?;
        }
        if let Err(e) = self.db.lock().unwrap().remove_agent(project, id) {
            // It stays in its project, so the user sees why it does not run and can start it again.
            let problem = format!("it ended, but it was not removed: {}", e.message);
            self.start_problems.lock().unwrap().insert(id, problem);
            return Err(e);
        }
        if let Some(last) = row.agent.terminal {
            let _ = std::fs::remove_dir_all(self.home.launch(last));
        }
        self.forget_message(id);
        self.forget_files(project, id);
        Ok(())
    }

    /// The terminal and its guard, if the agent runs.
    fn running(&self, row: &AgentRow) -> Result<Runner> {
        not_archived(&row.agent)?;
        let running = self.agent_runner(row.agent.id).filter(|runner| !runner.ended());
        running.ok_or_else(|| {
            let name = &row.agent.name;
            let message = match self.queued.lock().unwrap().contains(&row.agent.id) {
                true => format!(
                    "the agent {name:?} is still starting, wait for it with: sw8shop agent wait {}",
                    row.agent.word()
                ),
                false => format!("the agent {name:?} does not run, start it first"),
            };
            Error::new(ErrorCode::NotReady, message)
        })
    }

    /// `from`: the agent that sends it.
    /// Sends an addon's message as soon as the agent waits for one. A later CLI of the agent gets
    /// nothing: what the message is about belonged to the session that ended.
    pub fn tell_agent(self: &Arc<Self>, id: AgentId, text: String, from: String) -> Result<()> {
        message(&text, Some(&from))?;
        let Some(runner) = self.agent_runner(id) else { return Ok(()) };
        let daemon = self.clone();
        tokio::spawn(async move {
            let same = || daemon.agent_runner(id).is_some_and(|now| now.same(&runner));
            while same() {
                match daemon.prompt_agent(id, &text, vec![], Some(&from)).await {
                    Err(e) if e.code == ErrorCode::NotReady => {
                        let _ = daemon.wait_for_agent(id, &[], None, u64::MAX).await;
                        // It can wait and still take nothing, for example with a dialog open.
                        sleep(TELL_AGAIN).await;
                    }
                    _ => return,
                }
            }
        });
        Ok(())
    }

    /// Gives the message to its CLI now, also in a turn, or says why that would go wrong or nowhere.
    pub async fn prompt_agent(
        self: &Arc<Self>,
        id: AgentId,
        text: &str,
        paths: Vec<PathBuf>,
        from: Option<&str>,
    ) -> Result<Agent> {
        crate::chat::check_no_note(text)?;
        for path in &paths {
            crate::files::check(path)?;
        }
        let text = message(text, from)?;
        let row = self.agent(id)?;
        let paths = self.readable(id, paths).await?;
        let _restarted = self.take_limit(id).await?;
        let _permit = self.may_start(row.agent.project).await?;
        let turns = self.send(&row, text, Some(paths)).await?;
        Ok(Agent { turns, ..self.agent_now(id)? })
    }

    /// The turns before it.
    /// `files`: those of a message. A chat gets it where the addon has one, and a terminal as one paste and Enter.
    /// `None`: `text` goes to the terminal as it is.
    async fn send(
        self: &Arc<Self>,
        row: &AgentRow,
        text: String,
        files: Option<Vec<PathBuf>>,
    ) -> Result<u64> {
        let sent = match (self.running(row)?, files) {
            (Runner::Terminal(t), Some(files)) if t.guard.as_ref().is_some_and(joined_by_chat) => {
                self.tell_beside(row.agent.id, &t, text, files).await?
            }
            (Runner::Terminal(t), Some(files)) => {
                let files = files.iter().map(|file| format!("\n{}", file.display()));
                t.send(pasted(&std::iter::once(text).chain(files).collect::<String>())?).await?
            }
            (Runner::Terminal(t), None) => t.send(text).await?,
            (Runner::Chat(chat), files) => chat.prompt(text, files.unwrap_or_default())?,
        };
        sent.map_err(|reason| not_ready(&row.agent.name, &reason))
    }

    /// A message for a CLI whose chat joins it: the chat gives it to the turn that runs, and it never joins
    /// a line that somebody types in the terminal.
    async fn tell_beside(
        self: &Arc<Self>,
        id: AgentId,
        terminal: &Terminal,
        text: String,
        files: Vec<PathBuf>,
    ) -> Result<std::result::Result<u64, String>> {
        let guard = terminal.guard.as_ref().ok_or_else(|| internal("the terminal has no agent"))?;
        // The status that we have can be old, and the turns before the message depend on it.
        if terminal.refresh(ANSWER_WAIT).await.is_none() {
            return Ok(Err("its terminal does not answer".into()));
        }
        let turns = match guard.allow_chat() {
            Ok(turns) => turns,
            Err(reason) => return Ok(Err(reason)),
        };
        Ok(self.chat(id, None).await?.message(text, files).await?.map(|()| turns))
    }

    /// Keys go to a terminal. An agent whose CLI runs alone in its chat has none, and only the user moves it.
    pub async fn type_in_agent(&self, id: AgentId, input: String) -> Result<()> {
        let row = self.agent(id)?;
        let _permit = self.may_start(row.agent.project).await?;
        let terminal = self.running(&row)?.terminal().cloned();
        let terminal = terminal.ok_or_else(|| {
            let (name, word) = (&row.agent.name, row.agent.word());
            let message = format!(
                "{name} runs in structured mode and takes no keys there. Send it a message with: sw8shop agent prompt \
                 {word} TEXT. Only for keys that no message can send: sw8shop agent mode {word} terminal. That turns \
                 the user's chat with {name} into a terminal until: sw8shop agent mode {word} structured"
            );
            Error::new(ErrorCode::NotReady, message)
        })?;
        let refused = terminal.type_in(input.into_bytes()).err();
        let reason = match refused {
            None => return Ok(()),
            Some(Rejection::Unconfirmed) => "its conversation is not verified yet",
            Some(Rejection::Stopping) => "it stops",
            Some(Rejection::NotRecorded) => "cannot record the input",
            Some(_) => "it ended",
        };
        Err(not_ready(&row.agent.name, reason))
    }

    pub async fn read_agent(&self, id: AgentId, lines: u32) -> Result<client::Text> {
        let lines = lines.clamp(1, MOST_LINES);
        let text = match self.running(&self.agent(id)?)? {
            Runner::Terminal(t) => t.read(lines).await?,
            Runner::Chat(chat) => chat.text(lines),
        };
        Ok(client::Text { text })
    }

    pub async fn wait_for_agent(
        &self,
        id: AgentId,
        until: &[String],
        after_turn: Option<u64>,
        timeout_ms: u64,
    ) -> Result<Agent> {
        if let Some(wrong) = until.iter().find(|state| !STATES.contains(&&state[..])) {
            let message = format!("no status {wrong:?}, use one of: {}", STATES.join(", "));
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        let wanted = |state: &str| match until.is_empty() {
            true => state != "working",
            false => until.iter().any(|one| one == state),
        };
        // `None`: later than a clock can say.
        let deadline = Instant::now().checked_add(Duration::from_millis(timeout_ms));
        loop {
            let agent = self.agent_now(id)?;
            let reached = match (agent.state, &agent.status) {
                (AgentState::Stopped, _) if wanted("stopped") => true,
                (AgentState::Stopped, _) => return Err(not_ready(&agent.name, "it does not run")),
                // A CLI can show its prompt before its provider reports the conversation, and until
                // then it takes no input. Only a dialog before the conversation counts.
                (AgentState::Starting, Some(status)) if status.state != "blocked" => false,
                (_, Some(status)) => {
                    (wanted(&status.state) || status.state == "limit")
                        && after_turn.is_none_or(|before| agent.turns > before)
                }
                (_, None) => false,
            };
            if reached {
                // The event of a limit can come just after the status that ends the turn.
                sleep(2 * LOOK_AGAIN).await;
                return self.agent_now(id);
            }
            if deadline.is_some_and(|deadline| Instant::now() > deadline) {
                let state = agent.status.map_or("unknown".into(), |s| s.state);
                let goal = match until.is_empty() {
                    true => "finish its turn".to_owned(),
                    false => format!("reach {}", until.join(" or ")),
                };
                let (name, waited) = (&agent.name, timeout_ms / 1000);
                let message = format!(
                    "{name} did not {goal} in {waited} s, its status is {state}. Wait again with: sw8shop agent \
                     wait {name}"
                );
                return Err(Error::new(ErrorCode::Timeout, message));
            }
            sleep(LOOK_AGAIN).await;
        }
    }

    /// Gives the CLI the user's answer to its open question. The CLI decides if it still counts.
    pub async fn answer_question(
        &self,
        id: AgentId,
        question: &str,
        answers: &BTreeMap<String, Answer>,
    ) -> Result<()> {
        let runner = self.agent_runner(id).filter(|runner| !runner.ended());
        let guard = runner.as_ref().and_then(|runner| runner.guard());
        let open = guard.and_then(|g| g.state().events.questions.iter().find(|q| q.id == question).cloned());
        let (Some(runner), Some(open)) = (runner, open) else {
            return Err(Error::new(ErrorCode::Conflict, "This question is no longer open."));
        };
        if !open.answerable {
            return Err(Error::new(ErrorCode::InvalidRequest, "Answer it in the terminal."));
        }
        let fits = |part: &QuestionPart| match answers.get(&part.id) {
            Some(Answer::Option(id)) => part.options.iter().any(|o| o.id == *id),
            Some(Answer::Text(_)) => part.other,
            None => false,
        };
        if answers.len() != open.parts.len() || !open.parts.iter().all(fits) {
            let message = "each part of the question needs one answer that fits it";
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        let row = self.agent(id)?;
        let release = self.release_of(row.agent.project, &row.agent.provider)?;
        let launch = Some((runner.id(), None));
        let asked = self.ask_adapter::<serde_json::Value>(
            &release,
            &["answer"],
            &row,
            launch,
            Extra::Answer(question, answers),
            (),
        );
        match asked.await {
            Err(e) if e.code == ErrorCode::ConversationFailed => {
                Err(Error::new(ErrorCode::Conflict, e.message))
            }
            other => other.map(drop),
        }
    }

    /// `None`: there is no terminal to show.
    pub async fn control_agent(
        self: &Arc<Self>,
        id: AgentId,
        control: &str,
        size: Size,
    ) -> Result<Option<client::Terminal>> {
        let row = self.agent(id)?;
        not_archived(&row.agent)?;
        let _ready = self.cli_ready(&row.agent.provider).await;
        let permit = Arc::new(self.may_start(row.agent.project).await?);
        let lock = self.agent_lock(id);
        let _only_one = lock.lock().await;
        let row = self.agent(id)?;
        let release = self.release_of(row.agent.project, &row.agent.provider)?;
        let all: Vec<_> =
            release.manifest.agent.iter().flat_map(|a| &a.controls).map(|c| &c.id[..]).collect();
        if !all.contains(&control) {
            let offered = self.agent_now(id)?.controls;
            let has = match offered.is_empty() {
                true => "none".to_string(),
                false => offered.iter().map(|c| &c.id[..]).collect::<Vec<_>>().join(", "),
            };
            let message =
                format!("the addon {:?} has no control {control:?}, it has: {has}", row.agent.provider);
            return Err(Error::new(ErrorCode::NotFound, message));
        }
        let project = row.agent.project;
        let runner = self.agent_runner(id).filter(|runner| !runner.ended());
        let signals = runner.as_ref().and_then(|runner| runner.guard());
        let signals = signals.map(|guard| guard.state().events.signals.clone()).unwrap_or_default();
        let launch = runner.as_ref().map(|runner| (runner.id(), None));
        let verb = ["control", control];
        let answer: Controlled =
            self.ask_adapter(&release, &verb, &row, launch, Extra::Signals(&signals), permit.clone()).await?;
        if let Some(runner) = &runner {
            if let Some(input) = answer.input {
                self.send(&row, input, None).await?;
            }
            if answer.restart {
                self.may_restart(id, runner).await.map_err(|reason| {
                    let message = format!(
                        "the agent {:?} was not restarted and nothing changed: {reason}. Finish that first, \
                         then use this again.",
                        row.agent.name
                    );
                    Error::new(ErrorCode::NotReady, message)
                })?;
            }
        }
        if !answer.options.is_empty() {
            let mut row = row;
            for (name, value) in answer.options {
                match value {
                    Some(value) => drop(row.agent.options.insert(name, value)),
                    None => drop(row.agent.options.remove(&name)),
                }
            }
            self.db.lock().unwrap().store_agent(&row).map_err(internal)?;
        }
        if let Some(runner) = runner.filter(|_| answer.restart) {
            runner.kill().await?;
            let started = self.agent_process(id, runner.size(), permit, None).await;
            started.inspect_err(|e| self.start_failed(id, e))?;
        }
        let Some(plain) = answer.terminal else { return Ok(None) };
        let started =
            self.start_terminal(Uuid::new_v4(), project, plain.argv, size, BTreeMap::new(), None).await?;
        Ok(Some(started.info()))
    }
}

impl Daemon {
    /// Closes the input if a restart loses nothing, also no call.
    pub async fn may_restart(&self, id: AgentId, runner: &Runner) -> std::result::Result<(), String> {
        match self.open_call(id) {
            Some(_) => Err("it is in a call".into()),
            None => may_restart(runner).await,
        }
    }
}

/// Closes the input if a restart loses nothing: no work, no dialog, no unsent text and no program
/// that the CLI started. What nobody can know is a reason against it.
async fn may_restart(runner: &Runner) -> std::result::Result<(), String> {
    let guard = runner.guard().ok_or("it runs no agent")?;
    // In a chat the CLI runs programs only during a turn, and its status shows the turn.
    let Some(terminal) = runner.terminal() else { return guard.pause() };
    let silent = || "its terminal does not answer".to_owned();
    terminal.refresh(ANSWER_WAIT).await.ok_or_else(silent)?;
    guard.pause()?;
    let look = async {
        let all = process::list().await.map_err(|e| format!("cannot see its processes: {e}"))?;
        // The addon's own programs, such as a link beside the CLI, end with it and come again. Windows
        // has only the name of a program.
        let folder = guard.release.folder.to_string_lossy();
        let adapter =
            guard.release.manifest.agent.as_ref().and_then(|a| Path::new(&a.command[0]).file_stem());
        let own = |command: &str| {
            command.starts_with(&*folder)
                || adapter.is_some_and(|name| Path::new(command).file_stem() == Some(name))
        };
        let left: Vec<_> = process::below(terminal.info().child_pid, &all)
            .iter()
            .filter(|p| !own(&p.command))
            // Only the program: its arguments can be private.
            .map(|p| format!("{} (pid {})", p.command.split(' ').next().unwrap_or_default(), p.pid))
            .collect();
        if !left.is_empty() {
            let left = left.join(", ");
            return Err(format!(
                "it still runs {left}, and a helper like caffeinate ends by itself in a minute"
            ));
        }
        // Another client of the provider can have started a turn meanwhile.
        terminal.refresh(ANSWER_WAIT).await.ok_or_else(silent)?;
        if guard.waits() { Ok(()) } else { Err("it works or shows a dialog".into()) }
    };
    look.await.inspect_err(|_| guard.go_on())
}

/// What a start of an agent records together with its terminal.
pub struct Start {
    pub agent: AgentId,
    pub expected: String,
    pub setup: Option<String>,
    pub release: Arc<Release>,
}

fn size_of(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |info| info.len())
}

fn conversation_failed(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::ConversationFailed, e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_and_mouse_are_not_typing() {
        for quiet in ["", "\x1b[I", "\x1b[O\x1b[I", "\x1b[<64;10;5M\x1b[<0;1;1m"] {
            assert!(!is_typing(quiet.as_bytes()), "{quiet:?}");
        }
        for typed in ["a", "\r", "\x1b[A", "\x1b[Ia", "\x1b[<64;10", "\x1b"] {
            assert!(is_typing(typed.as_bytes()), "{typed:?}");
        }
    }

    #[test]
    fn a_setup_takes_keys_and_no_text() {
        for key in ["\r", "\x1b", "\x1b[B\x1b[B\r", "\x1bOA", "\x1b[I", "\x1b[<0;1;1m", "\t"] {
            assert!(is_setup_key(key.as_bytes()), "{key:?}");
        }
        for text in
            ["yes", "y", "1", "a", "/", "\x1b[200~\r\x1b[201~", "\x1bx", "\x1b\x1b1", "\x03", " ", "\n"]
        {
            assert!(!is_setup_key(text.as_bytes()), "{text:?}");
        }
    }

    #[test]
    fn a_message_presses_no_other_key() {
        assert_eq!(pasted(&message("a\n\tb", Some("x")).unwrap()).unwrap(), "\x1b[200~[x] a\n\tb\x1b[201~\r");
        for wrong in ["", " \n", "a\x1b[201~\r", "a\rb", "\x03"] {
            assert_eq!(message(wrong, None).unwrap_err().code, ErrorCode::InvalidRequest, "{wrong:?}");
        }
        assert!(pasted(&"a".repeat(MOST_SUBMITTED)).is_err());
    }
}
