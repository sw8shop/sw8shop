//! The chat of an agent whose addon has one, see `sw8_contract::chat`. A program of the addon runs it, and
//! the daemon keeps its newest items in memory: a reader gets them at once and then waits for what changes.
//! A chat beside a terminal joins the CLI of the agent's terminal, and runs while somebody reads it. A chat
//! that runs the CLI alone is what runs the agent, see `Runner`.

use crate::{
    Daemon, Result,
    action::Group,
    adapter::Extra,
    agent::{AgentRow, Guard, Runner, Start},
    internal,
    package::{ChatMode, Release},
    terminal::Terminal,
    usage::Usages,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::DirBuilder,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use sw8_contract::{
    agent::{Items, Read},
    chat::{ChatIn, ChatOut},
    dictation::{Said, Writer},
};
use sw8_platform::Private;
use sw8_protocol::{
    AgentId, ProjectId, TerminalId,
    client::{
        self, Call, CallState, ChatItem, ChatMark, ChatProblem, ChatSettings, ChatStatus, Context, Error,
        ErrorCode, PlanLimit, UsageWindow, Withdrawn,
    },
    frame::MAX_PAYLOAD,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{Notify, mpsc, oneshot, watch},
    time::{Instant, sleep, sleep_until, timeout},
};
use uuid::Uuid;

/// The items of one answer stay far below a frame of 16 MiB.
const MOST_KEPT: usize = 4 << 20;
/// Of one line of the program, which can be a whole item. A program that writes without a newline must not
/// fill the memory.
const LONGEST_LINE: u64 = 4 << 20;
/// Lines that the program has not read yet, so that they cannot fill the memory.
const MOST_WAITING: usize = 16;
/// A read with a mark waits this long for something newer.
const LONGEST_READ: Duration = Duration::from_secs(20);
/// Changes close together go in one answer, so that a reader gets at most about 10 answers a second.
const GATHER: Duration = Duration::from_millis(100);
/// A window that is gone does not read. After this time without a read the chat ends.
const UNREAD: Duration = Duration::from_secs(120);
/// Of a file for a client: its base64 and the reply around it must fit one frame.
const LARGEST_FILE: u64 = (MAX_PAYLOAD as u64 - 4096) / 4 * 3;
/// While a message waits in the program for the CLI to take it, see `ChatItem::state`.
const LOOK_FOR_TAKEN: Duration = Duration::from_secs(1);
/// For the program's answer to `History`.
const HISTORY_WAIT: Duration = Duration::from_secs(10);
/// For the program's answer to `Interrupt`. Claude confirms a stop within milliseconds.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// For the first item of a message, which says if the CLI took it. A CLI answers that within moments.
const TAKEN_WAIT: Duration = Duration::from_secs(5);
/// For the program's answer to `Set`. Codex can wait for its server that long.
const SET_WAIT: Duration = Duration::from_secs(40);
/// A compaction is a call of the model over the whole conversation.
const COMPACT_WAIT: Duration = Duration::from_secs(600);
/// The first version of the contract whose program answers a `Set`, and knows the empty value there.
const ANSWERS_SETS: i64 = 9;
/// The first version of the contract whose program answers an interrupt.
const CONFIRMS_STOPS: i64 = 8;
/// The items that a chat keeps, besides the turn that runs, and what a new chat shows at once. Earlier ones
/// come from the CLI's store when a client asks, so that a long conversation does not fill the memory.
const NEWEST: usize = 20;
/// After its input closed. Claude ends within a tenth of a second, also with a question open.
const CLOSE_WAIT: Duration = Duration::from_secs(3);
/// For a stop: the close, and then the end by force.
const GONE_WAIT: Duration = Duration::from_secs(10);

/// Around a text of sw8shop for the agent, at the start of a message. The CLI stores it with the message, and
/// the chat cuts it off again.
const NOTE: (&str, &str) = ("<sw8shop-note>\n", "\n</sw8shop-note>\n\n");

/// Items of the CLI's store, and whether it has earlier ones.
/// Items, whether there are older ones, and with `around` or `after` whether there are newer ones.
type Page = (Vec<ChatItem>, bool, bool);

/// Why the CLI refused a `Set`, and if it has the values only at its next start.
type SetAnswer = (Option<String>, bool);

/// A chat whose program runs, and the lines for it.
type Spawned = (Arc<Chat>, Child, Group, mpsc::Receiver<Vec<u8>>);

/// By agent, with one start at a time for each.
pub type Chats = Mutex<HashMap<AgentId, Arc<tokio::sync::Mutex<Option<Arc<Chat>>>>>>;

pub struct Chat {
    id: Uuid,
    pub project: ProjectId,
    /// The terminal that it joined. `None`: it runs the CLI alone.
    terminal: Option<TerminalId>,
    /// Of the agent whose CLI runs alone in it.
    pub guard: Option<Guard>,
    /// Its folder in the runtime, as a launch has one.
    pub launch: TerminalId,
    stop: Notify,
    kept: Mutex<Kept>,
    /// Of the last change of `kept`.
    revision: watch::Sender<u64>,
    lines: mpsc::Sender<Vec<u8>>,
    /// One `History` at a time, because its answer names no request.
    history: tokio::sync::Mutex<()>,
    answer: Mutex<Option<oneshot::Sender<Page>>>,
    /// The same for `Interrupt`. `None`: its program answers none.
    stops: Option<tokio::sync::Mutex<()>>,
    stopped: Mutex<Option<oneshot::Sender<Vec<Withdrawn>>>>,
    /// The same for `Set`.
    sets: Option<tokio::sync::Mutex<()>>,
    set: Mutex<Option<oneshot::Sender<SetAnswer>>>,
    usage: Arc<Usages>,
    /// The id of its addon.
    provider: String,
    tells_usage: AtomicBool,
    /// Waits for `ChatOut::Compacted`.
    compacted: Mutex<Option<oneshot::Sender<Compaction>>>,
    /// The call whose `CallStart` waits for its answer.
    dialing: Mutex<Option<(Uuid, oneshot::Sender<CallAnswer>)>>,
    /// A note for the next message, after a call.
    note: Mutex<Option<String>>,
    /// See `portable::files`.
    files: PathBuf,
}

/// `text` with a note of sw8shop for the agent.
fn noted(note: &str, text: &str) -> String {
    match note.is_empty() {
        true => text.to_owned(),
        false => format!("{}{note}{}{text}", NOTE.0, NOTE.1),
    }
}

/// Without the notes. A CLI can make one item of several messages, so a note can also stand in the middle.
/// `files`: see `portable::files`.
fn shown(mut item: ChatItem, files: &Path) -> ChatItem {
    for path in &mut item.paths {
        if let Some(here) = crate::files::moved(files, path) {
            *path = here;
        }
    }
    while item.kind == "user"
        && let Some((before, rest)) = item.text.split_once(NOTE.0)
        && let Some((_, after)) = rest.split_once(NOTE.1)
    {
        item.text = format!("{before}{after}");
    }
    crate::resume::notice(&mut item);
    // For a client that does not know the kind and shows its text.
    if let ("turn", true, Some(took)) = (item.kind.as_str(), item.text.is_empty(), item.took) {
        let thought = item.thought.filter(|thought| *thought > 0);
        item.text = match (item.state.as_deref(), thought) {
            (Some("stopped"), _) => format!("Stopped after {}", duration(took)),
            (_, None) => format!("Worked {}", duration(took)),
            (_, Some(thought)) => format!("Worked {}, thought {}", duration(took), duration(thought)),
        };
    }
    item
}

fn duration(seconds: u64) -> String {
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, m, 0) => format!("{m} min"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, 0, _) => format!("{h} h"),
        (h, m, _) => format!("{h} h {m} min"),
    }
}

/// For a message of a user or an agent: neither can hide something from the chat with a note of its own.
pub fn check_no_note(text: &str) -> Result<()> {
    let mark = NOTE.0.trim_end();
    match text.contains(mark) {
        true => Err(Error::new(ErrorCode::InvalidRequest, format!("a message cannot have {mark}"))),
        false => Ok(()),
    }
}

/// The provider's SDP, or a problem for the user.
type CallAnswer = std::result::Result<String, String>;

/// `before`, `after` and the problem of `ChatOut::Compacted`.
type Compaction = (Option<u64>, Option<u64>, Option<String>);

struct Kept {
    /// Oldest first.
    items: VecDeque<Entry>,
    size: usize,
    more: bool,
    /// The paths of every item that it gave: the only files that a client gets.
    named: HashSet<PathBuf>,
    status: Option<ChatStatus>,
    settings: Option<ChatSettings>,
    /// Those that the daemon started, also after their end.
    calls: Vec<Call>,
    /// The messages of calls.
    spoken: HashSet<String>,
    /// The confirmed stops, and how often the agent began to work.
    stops: u64,
    begun: u64,
    limit: Option<PlanLimit>,
    context: Option<Context>,
    problem: Option<ChatProblem>,
    ended: bool,
    read: Instant,
}

struct Entry {
    /// Of its last change.
    revision: u64,
    /// About its size in an answer.
    size: usize,
    item: ChatItem,
}

impl Kept {
    fn put(&mut self, revision: u64, mut item: ChatItem) {
        item.spoken |= self.spoken.contains(&item.id);
        self.named.extend(item.paths.iter().cloned());
        let size = serde_json::to_vec(&item).map_or(0, |json| json.len());
        self.size += size;
        match self.items.iter_mut().rev().find(|entry| entry.item.id == item.id) {
            Some(old) => {
                self.size -= old.size;
                *old = Entry { revision, size, item };
            }
            None => self.items.push_back(Entry { revision, size, item }),
        }
        self.trim();
    }

    fn append(&mut self, revision: u64, id: &str, text: &str) {
        let Some(entry) = self.items.iter_mut().rev().find(|entry| entry.item.id == id) else { return };
        // One item must fit an answer.
        if entry.size + text.len() > MOST_KEPT {
            return;
        }
        entry.item.text.push_str(text);
        (entry.size, entry.revision) = (entry.size + text.len(), revision);
        self.size += text.len();
        self.trim();
    }

    /// From the CLI's store: those before the first item that the chat gave.
    fn seed(&mut self, revision: u64, items: Vec<ChatItem>, more: bool) {
        let known = |item: &ChatItem| self.items.iter().any(|entry| entry.item.id == item.id);
        let older: Vec<_> = items.into_iter().filter(|item| !known(item)).collect();
        for item in older.into_iter().rev() {
            let size = serde_json::to_vec(&item).map_or(0, |json| json.len());
            self.size += size;
            self.items.push_front(Entry { revision, size, item });
        }
        self.more |= more;
        self.trim();
    }

    fn trim(&mut self) {
        let mut first = self.items.len().saturating_sub(NEWEST);
        // The turn that runs stays whole, from the user's message on.
        if self.status.as_ref().is_some_and(|status| status.state != "idle")
            && let Some(turn) = self.items.iter().rposition(|entry| entry.item.kind == "user")
        {
            first = first.min(turn);
        }
        let mut gone = 0;
        while (gone < first || self.size > MOST_KEPT) && self.items.len() > 1 {
            self.size -= self.items.pop_front().expect("more than one").size;
            self.more = true;
            gone += 1;
        }
    }
}

impl Chat {
    /// What changed after the mark, or the newest items without one.
    pub async fn read(&self, after: Option<ChatMark>) -> client::Chat {
        let since = after.filter(|mark| mark.chat == self.id).map(|mark| mark.revision);
        if let Some(since) = since {
            let mut revision = self.revision.subscribe();
            let newer = timeout(LONGEST_READ, revision.wait_for(|now| *now > since)).await;
            if newer.is_ok_and(|seen| seen.is_ok()) {
                sleep(GATHER).await;
            }
        }
        let mut kept = self.kept.lock().unwrap();
        kept.read = Instant::now();
        let changed = |entry: &&Entry| since.is_none_or(|since| entry.revision > since);
        client::Chat {
            chat: self.id,
            revision: *self.revision.borrow(),
            items: kept.items.iter().filter(changed).map(|entry| entry.item.clone()).collect(),
            more: kept.more,
            status: kept.status.clone(),
            settings: kept.settings.clone(),
            limit: kept.limit.clone(),
            problem: kept.problem.clone(),
            message_box: Default::default(),
            cleared: None,
        }
    }

    /// What the user and the agent wrote last, at most `most`, the newest last.
    pub fn said(&self, most: usize) -> Vec<Said> {
        let kept = self.kept.lock().unwrap();
        let said = kept.items.iter().rev().filter_map(|entry| {
            let from = match entry.item.kind.as_str() {
                "user" => Writer::User,
                "agent" => Writer::Agent,
                _ => return None,
            };
            Some(Said { from, text: entry.item.text.clone() })
        });
        let mut said: Vec<_> = said.take(most).collect();
        said.reverse();
        said
    }

    pub fn tell(&self, line: &ChatIn) -> Result<()> {
        let mut line = serde_json::to_vec(line).map_err(internal)?;
        line.push(b'\n');
        let busy = |_| Error::new(ErrorCode::NotReady, "the chat does not take it now, try again");
        self.lines.try_send(line).map_err(busy)
    }

    pub fn has(&self, id: &str) -> bool {
        self.kept.lock().unwrap().items.iter().any(|entry| entry.item.id == id)
    }

    pub fn send(&self, id: String, text: String, paths: Vec<PathBuf>) -> Result<()> {
        let text = self.with_note(text)?;
        self.tell(&ChatIn::Send { id, text, paths })
    }

    fn with_note(&self, text: String) -> Result<String> {
        check_no_note(&text)?;
        Ok(noted(&self.note.lock().unwrap().take().unwrap_or_default(), &text))
    }

    pub fn before_next(&self, note: Option<String>) {
        *self.note.lock().unwrap() = note;
    }

    /// What the user said in a call: the id of the message, and all that the CLI gets.
    pub fn speak(&self, text: &str, note: &str) -> Result<(String, String)> {
        let (id, text) = (Uuid::new_v4().to_string(), noted(note, text));
        self.note.lock().unwrap().take();
        self.kept.lock().unwrap().spoken.insert(id.clone());
        self.tell(&ChatIn::Send { id: id.clone(), text: text.clone(), paths: vec![] })?;
        Ok((id, text))
    }

    /// A message that a stop withdrew, as it was.
    pub fn send_again(&self, Withdrawn { text, paths }: Withdrawn) -> Result<()> {
        self.tell(&ChatIn::Send { id: Uuid::new_v4().to_string(), text, paths })
    }

    /// The newest, oldest first.
    pub fn items<T>(&self, read: impl FnOnce(&mut dyn Iterator<Item = &ChatItem>) -> T) -> T {
        read(&mut self.kept.lock().unwrap().items.iter().map(|entry| &entry.item))
    }

    /// See `ChatStatus::state`.
    pub fn state(&self) -> Option<String> {
        self.kept.lock().unwrap().status.as_ref().map(|status| status.state.clone())
    }

    /// The confirmed stops, and how often the agent began to work.
    pub fn turns(&self) -> (u64, u64) {
        let kept = self.kept.lock().unwrap();
        (kept.stops, kept.begun)
    }

    pub fn changes(&self) -> watch::Receiver<u64> {
        self.revision.subscribe()
    }

    /// A message of sw8shop for a CLI that this chat joins. The first item with its id says what the CLI did:
    /// the user's item, it took the message. A notice, it did not, and the inner error is its text.
    pub async fn message(
        &self,
        text: String,
        paths: Vec<PathBuf>,
    ) -> Result<std::result::Result<(), String>> {
        let id = Uuid::new_v4().to_string();
        let text = self.with_note(text)?;
        let mut revision = self.revision.subscribe();
        self.tell(&ChatIn::Send { id: id.clone(), text, paths })?;
        // A program before version 8 writes the item only when the CLI reads the message, maybe much later.
        if self.stops.is_none() {
            return Ok(Ok(()));
        }
        let first = async {
            loop {
                {
                    let kept = self.kept.lock().unwrap();
                    if let Some(entry) = kept.items.iter().rev().find(|entry| entry.item.id == id) {
                        return Some((entry.item.kind == "notice").then(|| entry.item.text.clone()));
                    }
                    if kept.ended {
                        return None;
                    }
                }
                revision.changed().await.ok()?;
            }
        };
        match timeout(TAKEN_WAIT, first).await {
            Ok(Some(refused)) => Ok(refused.map_or(Ok(()), Err)),
            _ => Err(Error::new(
                ErrorCode::NotAnswering,
                "its chat did not say if the CLI took the message, so nobody knows if it arrived",
            )),
        }
    }

    /// Those before the item `before`, or the newest, from the CLI's store.
    pub async fn history(
        &self,
        before: Option<String>,
        count: u32,
        around: Option<String>,
        after: Option<String>,
    ) -> Result<Page> {
        let _alone = self.history.lock().await;
        let (answer, answered) = oneshot::channel();
        *self.answer.lock().unwrap() = Some(answer);
        self.tell(&ChatIn::History { before, count, around, after })?;
        match timeout(HISTORY_WAIT, answered).await {
            Ok(Ok(page)) => {
                let paths = page.0.iter().flat_map(|item| item.paths.iter().cloned());
                self.kept.lock().unwrap().named.extend(paths);
                Ok(page)
            }
            _ => Err(Error::new(ErrorCode::NotReady, "the chat did not give its history in time")),
        }
    }

    /// Stops the running turn. The answer: the messages that the CLI had not taken and dropped with the stop.
    pub async fn interrupt(&self, keep: bool) -> Result<Vec<Withdrawn>> {
        let Some(stops) = &self.stops else {
            self.tell(&ChatIn::Interrupt { keep })?;
            return Ok(vec![]);
        };
        let _alone = stops.lock().await;
        let (answer, answered) = oneshot::channel();
        *self.stopped.lock().unwrap() = Some(answer);
        self.tell(&ChatIn::Interrupt { keep })?;
        match timeout(STOP_WAIT, answered).await {
            Ok(Ok(withdrawn)) => Ok(withdrawn),
            _ => Err(Error::new(ErrorCode::NotReady, "the CLI did not confirm the stop")),
        }
    }

    pub fn context(&self) -> Option<Context> {
        self.kept.lock().unwrap().context.clone()
    }

    /// See `ChatIn::Compact`. The caller saw the agent idle and is the only one who compacts it now.
    pub async fn compact(
        &self,
        instructions: Option<String>,
        by: Option<String>,
    ) -> Result<(Option<u64>, Option<u64>)> {
        let (answer, answered) = oneshot::channel();
        *self.compacted.lock().unwrap() = Some(answer);
        self.tell(&ChatIn::Compact { instructions, by })?;
        match timeout(COMPACT_WAIT, answered).await {
            Ok(Ok((before, after, None))) => Ok((before, after)),
            Ok(Ok((.., Some(problem)))) => Err(Error::new(ErrorCode::ActionFailed, problem)),
            _ => Err(Error::new(ErrorCode::NotAnswering, "the CLI did not say if it compacted")),
        }
    }

    /// Gives the CLI new values. `true`: it has them now, and otherwise at its next start.
    async fn set(
        &self,
        model: Option<String>,
        effort: Option<String>,
        permission: Option<String>,
        auto_compact: Option<String>,
    ) -> Result<bool> {
        let Some(sets) = &self.sets else {
            let known = |value: Option<String>| value.filter(|value| !value.is_empty());
            let now = [&model, &effort, &permission].into_iter().flatten().all(|value| !value.is_empty());
            let (model, effort, permission) = (known(model), known(effort), known(permission));
            self.tell(&ChatIn::Set { model, effort, permission, auto_compact: None })?;
            return Ok(now);
        };
        let _alone = sets.lock().await;
        let (answer, answered) = oneshot::channel();
        *self.set.lock().unwrap() = Some(answer);
        self.tell(&ChatIn::Set { model, effort, permission, auto_compact })?;
        match timeout(SET_WAIT, answered).await {
            Ok(Ok((None, later))) => Ok(!later),
            Ok(Ok((Some(problem), _))) => Err(Error::new(ErrorCode::InvalidRequest, problem)),
            _ => Err(Error::new(ErrorCode::NotAnswering, "the CLI did not say if it took the change")),
        }
    }

    /// A new chat shows the newest items of the CLI's store at once. Without an answer in time it shows what
    /// comes, and a client can ask for the earlier ones.
    async fn seed(&self) {
        match self.history(None, NEWEST as u32, None, None).await {
            Ok((items, more, _)) => self.change(|kept, revision| kept.seed(revision, items, more)),
            Err(_) => self.change(|kept, _| kept.more = true),
        }
    }

    /// A file that one of its items named, or `known` to be one for the user: its size and its bytes in base64.
    pub async fn file(&self, path: &Path, known: bool) -> Result<(u64, String)> {
        if !known && !self.kept.lock().unwrap().named.contains(path) {
            return Err(Error::new(ErrorCode::NotFound, "no item of this chat names that file"));
        }
        let file = path.to_owned();
        // Apart: a file on a slow volume must not hold a worker.
        let read = tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut bytes = Vec::new();
            // One byte over the most is enough to refuse it, also when the file grows meanwhile.
            std::fs::File::open(&file)?.take(LARGEST_FILE + 1).read_to_end(&mut bytes)?;
            Ok::<_, std::io::Error>(bytes)
        });
        let bytes = read.await.map_err(internal)?.map_err(|e| crate::at(path, e))?;
        if bytes.len() as u64 > LARGEST_FILE {
            let message = format!("the file has more than {LARGEST_FILE} bytes, the most that a chat gives");
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        Ok((bytes.len() as u64, STANDARD.encode(bytes)))
    }

    /// A message of sw8shop, such as `agent prompt`, also in a turn. The inner error says why not.
    pub fn prompt(&self, text: String, paths: Vec<PathBuf>) -> Result<std::result::Result<u64, String>> {
        let guard = self.guard.as_ref().ok_or_else(|| internal("the chat runs no agent"))?;
        let turns = match guard.allow_chat() {
            Ok(turns) => turns,
            Err(reason) => return Ok(Err(reason)),
        };
        let text = self.with_note(text)?;
        self.tell(&ChatIn::Send { id: Uuid::new_v4().to_string(), text, paths })?;
        Ok(Ok(turns))
    }

    /// The newest items as plain lines, at most `lines`.
    pub fn text(&self, lines: u32) -> String {
        let kept = self.kept.lock().unwrap();
        let all: Vec<String> = kept
            .items
            .iter()
            .flat_map(|entry| {
                let item = &entry.item;
                let state = item.state.as_deref().map_or(String::new(), |state| format!(" ({state})"));
                let head = format!("{}{state}:", item.kind);
                std::iter::once(head).chain(item.text.lines().map(|line| format!("  {line}")))
            })
            .collect();
        all[all.len().saturating_sub(lines as usize)..].join("\n")
    }

    pub fn ended(&self) -> bool {
        self.kept.lock().unwrap().ended
    }

    pub fn problem(&self) -> Option<ChatProblem> {
        self.kept.lock().unwrap().problem.clone()
    }

    /// How it ended, for a message.
    pub fn last_exit(&self) -> String {
        self.problem()
            .map_or("in an unknown way".into(), |problem| format!("with the message {:?}", problem.text))
    }

    /// Closes the input of its program, which then ends.
    pub async fn kill(&self) -> Result<()> {
        self.stop.notify_one();
        self.wait_gone().await
    }

    pub async fn wait_gone(&self) -> Result<()> {
        let mut revision = self.revision.subscribe();
        let gone = async { while !self.ended() && revision.changed().await.is_ok() {} };
        timeout(GONE_WAIT, gone).await.map_err(|_| internal("the chat did not end in time"))
    }

    fn finish(&self, why: Option<String>) {
        let text = format!("the chat ended: {}", why.as_deref().unwrap_or("nobody read it"));
        self.change(|kept, _| {
            kept.ended = true;
            for call in kept.calls.iter_mut().filter(|call| call.state == CallState::On) {
                (call.state, call.reason) = (CallState::Ended, Some("The agent stopped.".into()));
            }
            kept.problem.get_or_insert(ChatProblem { text, ..ChatProblem::default() });
        });
    }

    /// Changes what it keeps, with a new revision.
    fn change(&self, change: impl FnOnce(&mut Kept, u64)) {
        let mut kept = self.kept.lock().unwrap();
        let revision = *self.revision.borrow() + 1;
        change(&mut kept, revision);
        self.revision.send_replace(revision);
    }

    pub fn call(&self, id: Uuid) -> Option<Call> {
        self.kept.lock().unwrap().calls.iter().find(|call| call.id == id).cloned()
    }

    pub fn limit(&self) -> Option<PlanLimit> {
        self.kept.lock().unwrap().limit.clone()
    }

    pub fn add_call(&self, call: Call) {
        self.change(|kept, _| kept.calls.push(call));
    }

    /// Of a call that is on: one that ended stays so, with its first reason.
    fn set_call(&self, call: Call) {
        self.change(|kept, _| {
            let mut on = kept.calls.iter_mut().filter(|last| last.state == CallState::On);
            if let Some(last) = on.find(|last| last.id == call.id) {
                *last = call;
            }
        });
    }

    /// Whoever waited for an older answer gets none.
    pub fn dial(&self, id: Uuid, offer: String) -> Result<oneshot::Receiver<CallAnswer>> {
        let (answers, answer) = oneshot::channel();
        *self.dialing.lock().unwrap() = Some((id, answers));
        self.tell(&ChatIn::CallStart { id, offer })?;
        Ok(answer)
    }

    /// Ends a call that is on, also while it still waits for its answer. For the client it ends here at once,
    /// also when the program hangs: then its sound and its microphone close, and a new call can start.
    pub fn hang_up(&self, id: Uuid, reason: Option<String>, replaced: bool) {
        if self.call(id).is_none_or(|call| call.state != CallState::On) {
            return;
        }
        if let Err(e) = self.tell(&ChatIn::CallEnd { id }) {
            eprintln!("the program of a chat did not take the end of a call: {}", e.message);
        }
        self.close_call(id, reason, replaced);
        self.dialing.lock().unwrap().take_if(|(asked, _)| *asked == id);
    }

    /// The program of the chat does not learn it: a call through another addon.
    pub fn close_call(&self, id: Uuid, reason: Option<String>, replaced: bool) {
        let Some(call) = self.call(id).filter(|call| call.state == CallState::On) else { return };
        self.set_call(Call { state: CallState::Ended, reason, replaced, ..call });
    }

    /// Something outside its program changed that a read gives too.
    pub fn wake(&self) {
        self.change(|_, _| {});
    }

    fn take(&self, out: ChatOut) {
        match out {
            ChatOut::Item(item) => {
                let item = shown(item, &self.files);
                self.change(|kept, revision| kept.put(revision, item));
            }
            ChatOut::Append { id, text } => self.change(|kept, revision| kept.append(revision, &id, &text)),
            ChatOut::Status(status) => {
                if let Some(guard) = &self.guard {
                    guard.chat_status(&status);
                }
                self.change(|kept, _| {
                    let rests = |status: &ChatStatus| status.state == "idle";
                    kept.begun += u64::from(!rests(&status) && kept.status.as_ref().is_none_or(rests));
                    kept.status = Some(status);
                    kept.trim();
                });
            }
            ChatOut::Settings(settings) => self.change(|kept, _| kept.settings = Some(settings)),
            ChatOut::Problem(problem) => self.change(|kept, _| kept.problem = Some(problem)),
            ChatOut::History { items, more, later } => {
                if let Some(answer) = self.answer.lock().unwrap().take() {
                    let _ = answer.send((
                        items.into_iter().map(|item| shown(item, &self.files)).collect(),
                        more,
                        later,
                    ));
                }
            }
            ChatOut::Interrupted { withdrawn } => {
                self.change(|kept, _| kept.stops += 1);
                if let Some(answer) = self.stopped.lock().unwrap().take() {
                    let _ = answer.send(withdrawn);
                }
            }
            ChatOut::Set { problem, later } => {
                if let Some(answer) = self.set.lock().unwrap().take() {
                    let _ = answer.send((problem, later));
                }
            }
            ChatOut::Session { id } => {
                if let Some(guard) = &self.guard {
                    guard.chat_session(&id);
                }
            }
            ChatOut::CallAnswer { id, answer, problem } => {
                let mut dialing = self.dialing.lock().unwrap();
                if let Some((_, waits)) = dialing.take_if(|(asked, _)| *asked == id) {
                    let no_reason = || "the addon gave no answer to the call".into();
                    let _ = waits.send(answer.ok_or_else(|| problem.unwrap_or_else(no_reason)));
                }
            }
            ChatOut::Call(call) => self.set_call(call),
            ChatOut::Limit(limit) => {
                // A program before version 17 tells only this one window.
                if !self.tells_usage.load(Ordering::Relaxed) {
                    let used = 100u8.saturating_sub(limit.left);
                    let window =
                        UsageWindow { name: limit.window.clone(), used: Some(used), resets: limit.resets };
                    self.usage.tell(&self.provider, None, vec![window]);
                }
                self.change(|kept, _| kept.limit = Some(limit));
            }
            ChatOut::Usage { account, windows } => {
                self.tells_usage.store(true, Ordering::Relaxed);
                self.usage.tell(&self.provider, account, windows);
            }
            ChatOut::Context(context) => self.change(|kept, _| kept.context = Some(context)),
            ChatOut::Compacted { before, after, problem } => {
                if let Some(answer) = self.compacted.lock().unwrap().take() {
                    let _ = answer.send((before, after, problem));
                }
                // The next `Context` says what it has now.
                if let Some(after) = after {
                    self.change(|kept, _| kept.context.get_or_insert_default().tokens = Some(after));
                }
            }
            ChatOut::Other => {}
        }
    }

    /// Passes the lines until the program ends, a stop, or for a chat beside a terminal, until the terminal
    /// ends or nobody reads. `None`: nobody needs it.
    async fn run(
        &self,
        child: &mut Child,
        mut lines: mpsc::Receiver<Vec<u8>>,
        terminal: Option<&Terminal>,
    ) -> Option<String> {
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Some("the addon has no pipes".into());
        };
        let mut out = BufReader::new(stdout);
        let why = self.pass(&mut lines, &mut stdin, &mut out, terminal).await;
        drop(stdin);
        // The CLI ends when its input does, and then its output ends too. Its group is ended by force only
        // after that, while its pid still holds the group's id.
        let _ = timeout(CLOSE_WAIT, tokio::io::copy(&mut out, &mut tokio::io::sink())).await;
        why
    }

    async fn pass(
        &self,
        lines: &mut mpsc::Receiver<Vec<u8>>,
        stdin: &mut tokio::process::ChildStdin,
        out: &mut BufReader<tokio::process::ChildStdout>,
        terminal: Option<&Terminal>,
    ) -> Option<String> {
        let write = async {
            while let Some(line) = lines.recv().await {
                if stdin.write_all(&line).await.is_err() {
                    break;
                }
            }
            std::future::pending::<()>().await
        };
        let read = async {
            loop {
                let mut line = vec![];
                match (&mut *out).take(LONGEST_LINE).read_until(b'\n', &mut line).await {
                    Ok(_) if line.ends_with(b"\n") => {}
                    Ok(n) if n as u64 == LONGEST_LINE => return "the addon said too much at once".to_owned(),
                    _ => return "the addon has finished".to_owned(),
                }
                match serde_json::from_slice(&line) {
                    Ok(out) => self.take(out),
                    Err(e) => return format!("the addon gave a wrong line: {e}"),
                }
            }
        };
        let unread = async {
            loop {
                let end = {
                    let kept = self.kept.lock().unwrap();
                    // Only the program knows a message that the CLI has not taken yet, and a stop must
                    // still name it.
                    let queued = kept.items.iter().any(|entry| entry.item.state.as_deref() == Some("queued"));
                    // The end of the program ends a call, also one that nobody watches now.
                    match queued || kept.calls.iter().any(|call| call.state == CallState::On) {
                        true => Instant::now() + LOOK_FOR_TAKEN,
                        false => kept.read + UNREAD,
                    }
                };
                if end <= Instant::now() {
                    break;
                }
                sleep_until(end).await;
            }
        };
        let beside = async {
            match terminal {
                Some(terminal) => tokio::select! {
                    () = unread => {}
                    () = terminal.until_gone() => {}
                },
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            why = read => Some(why),
            () = write => unreachable!("it never ends"),
            () = beside => None,
            () = self.stop.notified() => None,
        }
    }
}

impl Daemon {
    /// The chat of a running agent. It starts when there is none, or when the one there ended and the caller
    /// does not read that one: `known`.
    pub async fn chat(self: &Arc<Self>, agent: AgentId, known: Option<Uuid>) -> Result<Arc<Chat>> {
        if let Some(Runner::Chat(chat)) = self.agent_runner(agent) {
            return Ok(chat);
        }
        let row = self.agent(agent)?;
        crate::agent::not_archived(&row.agent)?;
        let name = &row.agent.name;
        let not_running = || Error::new(ErrorCode::NotReady, format!("the agent {name:?} does not run"));
        let terminal = self.agent_terminal(agent).filter(|t| !t.ended()).ok_or_else(not_running)?;
        let release =
            terminal.guard.as_ref().ok_or_else(|| internal("an agent without a guard"))?.release.clone();
        match release.manifest.agent.as_ref().and_then(|adapter| adapter.chat) {
            Some(ChatMode::Beside) => {}
            Some(ChatMode::Alone) => {
                let message = format!(
                    "{name} runs in its terminal now, back to its structured mode with: sw8shop agent mode {} \
                     structured",
                    row.agent.word()
                );
                return Err(Error::new(ErrorCode::NotReady, message));
            }
            None => {
                return Err(Error::new(
                    ErrorCode::InvalidRequest,
                    format!("the addon of {name:?} has no chat"),
                ));
            }
        }
        let slot = self.chats.lock().unwrap().entry(agent).or_default().clone();
        let mut chat = slot.lock().await;
        if let Some(chat) = &*chat
            && chat.terminal == Some(terminal.id)
            && (!chat.ended() || known == Some(chat.id))
        {
            return Ok(chat.clone());
        }
        let started = self.start_chat(&row, &terminal, release, slot.clone()).await?;
        *chat = Some(started.clone());
        Ok(started)
    }

    fn searches(&self, agent: AgentId) -> Result<bool> {
        let row = self.agent(agent)?;
        let release = self.release_of(row.agent.project, &row.agent.provider)?;
        Ok(release.manifest.agent.as_ref().is_some_and(|adapter| adapter.search))
    }

    /// See `Request::ChatHistory`.
    pub async fn chat_history(
        self: &Arc<Self>,
        agent: AgentId,
        before: Option<String>,
        count: u32,
        around: Option<String>,
        after: Option<String>,
    ) -> Result<Page> {
        if (around.is_some() || after.is_some()) && !self.searches(agent)? {
            let message =
                "this agent's addon cannot start a chat around an item, update it with: sw8shop addon update";
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        if self.agent_runner(agent).is_some_and(|runner| !runner.ended()) {
            return self.chat(agent, None).await?.history(before, count, around, after).await;
        }
        let row = self.agent(agent)?;
        let (project, provider) = (self.project(row.agent.project)?, &row.agent.provider);
        let release = self.release_of(project.id, provider)?;
        if !release.manifest.agent.as_ref().is_some_and(|adapter| adapter.read) {
            let message = format!(
                "{} {} cannot show the chat of an agent that does not run. Update it with: sw8shop addon update",
                release.manifest.name, release.manifest.version
            );
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        let Some(session) = row.agent.native_session else { return Ok((vec![], false, false)) };
        let data = crate::portable::data(&project.root, provider)?;
        let folder = project.root.join(row.agent.folder.as_deref().unwrap_or_default());
        let ask = Read { contract: 1, folder, data, session, before, count, around, after };
        let answer = self.ask_alone(&release, &["read"], &ask, crate::action::LONGEST_RUN).await?;
        let wrong = |e| Error::new(ErrorCode::ActionFailed, format!("{provider} gave a wrong answer: {e}"));
        let Items { items, more, later } = serde_json::from_value(answer).map_err(wrong)?;
        let files = crate::portable::files(&project.root)?;
        Ok((items.into_iter().map(|item| shown(item, &files)).collect(), more, later))
    }

    /// Starts the program of a chat. The caller runs it.
    fn spawn_chat(
        &self,
        row: &AgentRow,
        release: &Arc<Release>,
        launch: (TerminalId, Option<PathBuf>),
        terminal: Option<TerminalId>,
        guard: Option<Guard>,
    ) -> Result<Spawned> {
        let (mut ask, command) =
            self.adapter_call(release, &["chat"], row, Some(launch.clone()), Extra::None)?;
        let mut command = Command::from(command);
        // The commands of its CLI are the agent's, as in a terminal.
        command.env("SW8SHOP_TERMINAL", launch.0.to_string());
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let child = command.spawn().map_err(|e| Error::new(ErrorCode::SpawnFailed, e))?;
        let group = Group::of(&child)?;
        let (lines, waiting) = mpsc::channel(MOST_WAITING);
        ask.push(b'\n');
        lines.try_send(ask).map_err(internal)?;
        let chat = Arc::new(Chat {
            id: Uuid::new_v4(),
            project: row.agent.project,
            terminal,
            guard,
            launch: launch.0,
            stop: Notify::new(),
            kept: Mutex::new(Kept {
                items: VecDeque::new(),
                size: 0,
                more: false,
                named: HashSet::new(),
                status: None,
                settings: None,
                calls: vec![],
                spoken: HashSet::new(),
                stops: 0,
                begun: 0,
                limit: None,
                context: None,
                problem: None,
                ended: false,
                read: Instant::now(),
            }),
            revision: watch::Sender::new(0),
            lines,
            history: tokio::sync::Mutex::new(()),
            answer: Mutex::new(None),
            stops: (release.manifest.manifest_version >= CONFIRMS_STOPS).then(Default::default),
            stopped: Mutex::new(None),
            sets: (release.manifest.manifest_version >= ANSWERS_SETS).then(Default::default),
            set: Mutex::new(None),
            compacted: Mutex::new(None),
            usage: self.usage.clone(),
            provider: release.manifest.id.clone(),
            tells_usage: AtomicBool::new(false),
            dialing: Mutex::new(None),
            note: Mutex::new(None),
            files: crate::portable::files(&self.project(row.agent.project)?.root)?,
        });
        Ok((chat, child, group, waiting))
    }

    async fn start_chat(
        &self,
        row: &AgentRow,
        terminal: &Arc<Terminal>,
        release: Arc<Release>,
        slot: Arc<tokio::sync::Mutex<Option<Arc<Chat>>>>,
    ) -> Result<Arc<Chat>> {
        let launch = (terminal.id, None);
        let (chat, mut child, group, waiting) =
            self.spawn_chat(row, &release, launch, Some(terminal.id), None)?;
        let (running, terminal) = (chat.clone(), terminal.clone());
        tokio::spawn(async move {
            let why = running.run(&mut child, waiting, Some(&terminal)).await;
            drop(group);
            let _ = child.wait().await;
            let unneeded = why.is_none();
            running.finish(why);
            let mut kept = slot.lock().await;
            if unneeded && kept.as_ref().is_some_and(|chat| Arc::ptr_eq(chat, &running)) {
                *kept = None;
            }
        });
        chat.seed().await;
        Ok(chat)
    }

    /// Runs the agent's CLI in a chat, without a terminal. The caller has the agent's lock.
    pub async fn start_alone(
        self: &Arc<Self>,
        row: &AgentRow,
        release: Arc<Release>,
        made: Option<PathBuf>,
        permit: impl Send + 'static,
    ) -> Result<Runner> {
        let id = row.agent.id;
        let launch = Uuid::new_v4();
        let runtime = self.home.launch(launch);
        DirBuilder::new().private().create(&runtime).map_err(|e| crate::at(&runtime, e))?;
        let start = Start { agent: id, expected: String::new(), setup: None, release: release.clone() };
        let recorded = {
            let db = self.db.lock().unwrap();
            db.store_agent(row).and_then(|()| db.start(launch, &start)).map_err(internal)
        };
        let spawned = recorded.and_then(|()| {
            let guard = Guard::for_chat(row, self.db.clone(), release.clone());
            self.spawn_chat(row, &release, (launch, made), None, Some(guard))
        });
        let (chat, mut child, group, waiting) = match spawned {
            Ok(spawned) => spawned,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&runtime);
                return Err(e);
            }
        };
        self.failed_launches.lock().unwrap().remove(&id);
        if let Some(last) = row.agent.terminal {
            let _ = std::fs::remove_dir_all(self.home.launch(last));
        }
        let runner = Runner::Chat(chat.clone());
        self.runners.lock().unwrap().insert(id, runner.clone());
        drop(permit);
        let (daemon, watched) = (self.clone(), runner.clone());
        tokio::spawn(async move { daemon.watch_events(&watched).await });
        // Apart from the caller, who holds the agent's lock.
        let seeded = chat.clone();
        let notice = row.lost_options.then(|| ChatItem {
            id: Uuid::new_v4().to_string(),
            kind: "notice".into(),
            text: format!(
                "The conversation of {name} was changed outside this sw8shop, so {name} works with the default \
                 permission again. Choose it anew in the menu.",
                name = row.agent.name
            ),
            at: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            ..Default::default()
        });
        tokio::spawn(async move {
            seeded.seed().await;
            if let Some(notice) = notice {
                seeded.change(|kept, revision| kept.put(revision, notice));
            }
        });
        let (daemon, ran) = (self.clone(), runner.clone());
        tokio::spawn(async move {
            let why = chat.run(&mut child, waiting, None).await;
            drop(group);
            let _ = child.wait().await;
            {
                let mut runners = daemon.runners.lock().unwrap();
                if runners.get(&id).is_some_and(|runner| runner.same(&ran)) {
                    runners.remove(&id);
                }
            }
            chat.finish(why);
            daemon.chat_ended(&chat, &ran);
        });
        Ok(runner)
    }

    /// Only the user can let an agent work without questions. So another agent can choose only a level of which
    /// the addon says now that it asks.
    pub async fn check_agent_may_set(self: &Arc<Self>, agent: AgentId, permission: &str) -> Result<()> {
        let settings = match self.chat(agent, None).await {
            Ok(chat) => chat.kept.lock().unwrap().settings.clone(),
            Err(_) => None,
        };
        let asks = settings.is_some_and(|settings| {
            settings.permissions.iter().any(|level| level.id == permission)
                && !settings.unasked.iter().any(|level| level == permission)
        });
        match asks {
            true => Ok(()),
            false => {
                let name = self.agent(agent)?.agent.name;
                Err(Error::new(
                    ErrorCode::InvalidRequest,
                    format!("Only the user can give {name} this permission, in the menu of its chat."),
                ))
            }
        }
    }

    /// Changes them in the CLI, if its chat runs, and for the next start. `true`: the CLI has them now. The
    /// model and effort in the project, the permission only on this computer, like the options of a
    /// control.
    pub async fn set_chat(
        self: &Arc<Self>,
        agent: AgentId,
        model: Option<String>,
        effort: Option<String>,
        permission: Option<String>,
        auto_compact: Option<String>,
    ) -> Result<bool> {
        let auto_compact = auto_compact.map(|text| tokens(&text)).transpose()?;
        if auto_compact.is_some() && !self.agent_now(agent)?.auto_compacts {
            let name = self.agent(agent)?.agent.name;
            let message = format!("the CLI of {name} has no limit for its own compaction");
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        // They are shown in terminals and go to the CLI's command line.
        if [&model, &effort, &permission].into_iter().flatten().any(|text| text.contains(char::is_control)) {
            return Err(Error::new(
                ErrorCode::InvalidRequest,
                "a model, effort or permission must be one line",
            ));
        }
        let text = auto_compact.map(|tokens| tokens.map_or(String::new(), |tokens| tokens.to_string()));
        let now = match self.chat(agent, None).await {
            Ok(chat) => chat.set(model.clone(), effort.clone(), permission.clone(), text).await?,
            // It does not run, or runs in its terminal, where only its user can change it.
            Err(e) if matches!(e.code, ErrorCode::NotReady | ErrorCode::InvalidRequest) => false,
            Err(e) => return Err(e),
        };
        let change = |kept: &mut Option<String>, value: Option<String>| {
            if let Some(value) = value {
                *kept = Some(value).filter(|value| !value.is_empty());
            }
        };
        let before = self.agent(agent)?.agent.auto_compact;
        if model.is_some() || effort.is_some() || auto_compact.is_some() {
            self.db.lock().unwrap().change_agent(agent, |settings| {
                settings.auto_compact = auto_compact.unwrap_or(settings.auto_compact);
                change(&mut settings.model, model);
                change(&mut settings.effort, effort);
            })?;
        }
        if let Some(permission) = permission {
            let mut row = self.agent(agent)?;
            match permission.is_empty() {
                true => drop(row.agent.options.remove("permission")),
                false => drop(row.agent.options.insert("permission".into(), permission)),
            }
            self.db.lock().unwrap().store_agent(&row).map_err(internal)?;
        }
        if let Some(limit) = auto_compact {
            self.relimit(agent, before, limit, now);
        }
        Ok(now)
    }
}

impl Daemon {
    /// The chat of the agent if one runs. It starts none.
    pub fn chat_that_runs(&self, agent: AgentId) -> Option<Arc<Chat>> {
        if let Some(Runner::Chat(chat)) = self.agent_runner(agent) {
            return Some(chat);
        }
        // Held only while a chat starts, which then has nothing to tell yet.
        let slot = self.chats.lock().unwrap().get(&agent).cloned()?;
        slot.try_lock().ok()?.clone().filter(|chat| !chat.ended())
    }
}

/// See `Request::ChatSet`: `None` for the empty text, the CLI's default.
fn tokens(text: &str) -> Result<Option<u64>> {
    if text.is_empty() {
        return Ok(None);
    }
    let (number, unit) = match text.strip_suffix(['k', 'K']) {
        Some(number) => (number, 1_000),
        None => text.strip_suffix(['m', 'M']).map_or((text, 1), |number| (number, 1_000_000)),
    };
    let tokens = number.parse::<u64>().ok().and_then(|number| number.checked_mul(unit));
    tokens.filter(|tokens| *tokens > 0).map(Some).ok_or_else(|| {
        let message = format!("{text:?} is no number of tokens, such as 215000, 215k or 1m");
        Error::new(ErrorCode::InvalidRequest, message)
    })
}

#[cfg(test)]
mod note_tests {
    use super::*;

    #[test]
    fn no_note_shows_also_in_joined_messages() {
        let text = format!("{}\n{}\nend", noted("a", "one"), noted("b", "two"));
        let item = |kind: &str| serde_json::json!({"id": "1", "kind": kind, "text": text});
        let shown = |kind| shown(serde_json::from_value(item(kind)).unwrap(), Path::new("")).text;
        assert_eq!((shown("user"), shown("agent")), ("one\ntwo\nend".into(), text.clone()));
        let turn =
            serde_json::json!({"id": "2", "kind": "turn", "state": "done", "took": 134, "thought": 38});
        let turn = super::shown(serde_json::from_value(turn).unwrap(), Path::new(""));
        assert_eq!(turn.text, "Worked 2 min 14 s, thought 38 s");
        assert!(check_no_note(&text).is_err() && check_no_note("a <note>").is_ok());
    }
}
