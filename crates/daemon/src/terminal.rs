//! One live terminal and the clients that watch or control it.
//!
//! The thread of the terminal hands its output to `follow`, which puts it in the queue of each client.
//! Nothing waits while the state is locked, and a slow client only loses its own queue.

use crate::{Result, agent::Guard, internal, not_answering, read_frame};
use std::{
    collections::{HashMap, VecDeque},
    io,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use sw8_protocol::{
    Exit, ProgramStatus, ProjectId, Size, TerminalId,
    client::{self, Action, AttachMode, Error, ErrorCode, Event, MOST_SUBMITTED, Rejection, Reply},
    frame::{Frame, Kind},
};
use sw8_terminal::{Order, Output, Spawn};
use tokio::{
    io::AsyncWriteExt,
    sync::{Notify, mpsc, oneshot, watch},
    time::{Instant, timeout},
};

/// Output that may wait for one client. A snapshot does not count.
const CLIENT_LIMIT: usize = 1 << 20;
/// A client that does not read must not collect messages without end.
const CLIENT_FRAMES: usize = 100_000;
const KILL_GRACE: Duration = Duration::from_secs(3);
/// The terminal gives up on processes that survive SIGKILL after 5 s.
const KILL_WAIT: Duration = Duration::from_secs(12);
/// The thread of a terminal never blocks, so it answers at once.
pub const ANSWER_WAIT: Duration = Duration::from_secs(3);
const MAX_SIDE: u16 = 1000;

pub struct Terminal {
    pub id: TerminalId,
    pub project: ProjectId,
    pub argv: Vec<String>,
    /// Only the terminal of an agent has one.
    pub guard: Option<Guard>,
    program: sw8_terminal::Terminal,
    state: Mutex<State>,
    /// Who waits for a `Pong` or a `Text`, by its id. No answer is kept.
    asked: Mutex<HashMap<u64, oneshot::Sender<Option<String>>>>,
    /// Who waits for a `Submitted`, by its id.
    submitted: Mutex<HashMap<u64, oneshot::Sender<Option<Rejection>>>>,
    next_question: AtomicU64,
    /// True when nothing of it runs any more.
    gone: watch::Sender<bool>,
}

struct State {
    size: Size,
    status: Option<ProgramStatus>,
    /// `Exited` arrived. The terminal ends after the last clients have their final screen.
    exit: Option<Exit>,
    ended: bool,
    controller: Option<u64>,
    clients: Vec<Client>,
    next_client: u64,
}

/// After this time without a refused input the next one starts a new burst.
const BURST: Duration = Duration::from_millis(1500);

struct Client {
    id: u64,
    asked_control: bool,
    screen: Screen,
    queue: VecDeque<(Kind, Arc<Vec<u8>>)>,
    /// Size of the `Bytes` frames in `queue`.
    queued: usize,
    /// No more frames will come. Close the connection when the queue is empty.
    last: bool,
    ready: Arc<Notify>,
    /// The last refused input of a controller.
    refused: Option<Instant>,
    /// It was told that a `Resync` comes. The next snapshot is for it too.
    repaint: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Screen {
    /// Waits for its first snapshot. It has not even received `Attached`.
    Attaching,
    Live,
    /// Lost output and needs a resync. `asked` is false until the client has read its queue,
    /// so a slow client gets snapshots only as fast as it reads.
    Stale {
        asked: bool,
    },
}

impl Client {
    fn push(&mut self, kind: Kind, payload: Arc<Vec<u8>>) {
        self.queue.push_back((kind, payload));
        self.ready.notify_one();
    }

    fn json(&mut self, msg: &impl serde::Serialize) {
        self.push(Kind::Json, Arc::new(Frame::json(msg).payload));
    }

    fn event(&mut self, event: &Event) {
        // `Attached` will contain the current facts.
        if self.screen == Screen::Attaching {
            return;
        }
        self.json(event);
        if self.queue.len() > CLIENT_FRAMES {
            self.queue.clear();
            self.last = true;
        }
    }

    fn bytes(&mut self, data: &Arc<Vec<u8>>) {
        if self.screen != Screen::Live {
            return;
        }
        if self.queued + data.len() > CLIENT_LIMIT {
            self.drop_output();
            self.screen = Screen::Stale { asked: false };
            self.ready.notify_one();
        } else {
            self.queued += data.len();
            self.push(Kind::Bytes, data.clone());
        }
    }

    fn paint(&mut self, snapshot: &Arc<Vec<u8>>) {
        self.drop_output();
        self.screen = Screen::Live;
        self.resync(snapshot);
    }

    fn resync(&mut self, snapshot: &Arc<Vec<u8>>) {
        self.repaint = false;
        self.push(Kind::Resync, snapshot.clone());
    }

    fn drop_output(&mut self) {
        self.queue.retain(|(kind, _)| *kind == Kind::Json);
        self.queued = 0;
    }
}

impl State {
    fn client(&mut self, id: u64) -> Option<&mut Client> {
        self.clients.iter_mut().find(|c| c.id == id)
    }

    fn submitted(&mut self, id: u64, seq: u64, refused: Option<Rejection>) {
        if let Some(c) = self.client(id) {
            c.event(&Event::Submitted { seq, refused });
        }
    }
}

enum Next {
    Frame(Kind, Arc<Vec<u8>>),
    Wait,
    End,
}

impl Terminal {
    /// Starts the program. The caller runs `follow` with the returned output.
    pub fn start(
        id: TerminalId,
        project: ProjectId,
        spawn: Spawn,
        guard: Option<Guard>,
    ) -> io::Result<(Arc<Terminal>, mpsc::UnboundedReceiver<Output>)> {
        let (size, argv) = (spawn.size, spawn.argv.clone());
        let (tx, output) = mpsc::unbounded_channel();
        let program = sw8_terminal::spawn(spawn, move |out| {
            let _ = tx.send(out);
        })?;
        let terminal = Terminal {
            id,
            project,
            argv,
            guard,
            program,
            state: Mutex::new(State {
                size,
                status: None,
                exit: None,
                ended: false,
                controller: None,
                clients: vec![],
                next_client: 0,
            }),
            asked: Mutex::default(),
            submitted: Mutex::default(),
            next_question: AtomicU64::new(0),
            gone: watch::Sender::new(false),
        };
        Ok((Arc::new(terminal), output))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn info(&self) -> client::Terminal {
        self.describe(&self.state())
    }

    fn describe(&self, s: &State) -> client::Terminal {
        let controlled = s.controller.is_some();
        client::Terminal {
            id: self.id,
            project: self.project,
            argv: self.argv.clone(),
            size: s.size,
            child_pid: self.program.child_pid,
            status: s.status.clone(),
            controlled,
            observers: s.clients.len() as u32 - controlled as u32,
        }
    }

    /// Distributes the output until the terminal ended.
    pub async fn follow(&self, output: &mut mpsc::UnboundedReceiver<Output>) -> Exit {
        while let Some(out) = output.recv().await {
            if let Some(exit) = self.distribute(out) {
                return exit;
            }
        }
        // The thread of the terminal is gone without a word.
        Exit { code: None, signal: None }
    }

    fn distribute(&self, out: Output) -> Option<Exit> {
        let mut s = self.state();
        let event = match out {
            Output::Bytes(data) => {
                let data = Arc::new(data);
                s.clients.iter_mut().for_each(|c| c.bytes(&data));
                return None;
            }
            Output::Snapshot(screen) => {
                let screen = Arc::new(screen);
                let (info, controller) = (self.describe(&s), s.controller);
                for c in &mut s.clients {
                    match c.screen {
                        // It has lost no output, so it keeps what waits in its queue.
                        Screen::Live => {
                            if c.repaint {
                                c.resync(&screen);
                            }
                        }
                        Screen::Attaching => {
                            c.json(&Reply::Attached(info.clone()));
                            c.paint(&screen);
                            if c.asked_control && controller != Some(c.id) {
                                c.event(&Event::ControlLost);
                            }
                        }
                        Screen::Stale { .. } => c.paint(&screen),
                    }
                }
                return s.exit;
            }
            Output::Resized(size) => {
                s.size = size;
                // The program draws again for the new size, so every screen gets painted again.
                s.clients.iter_mut().filter(|c| c.screen == Screen::Live).for_each(|c| c.repaint = true);
                self.program.order(Order::Snapshot);
                Event::Resized { size }
            }
            Output::Status(status) => {
                s.status = status.clone();
                if let Some(guard) = &self.guard {
                    guard.reports(status.clone());
                }
                Event::Status { status }
            }
            Output::Pong { id, title } => {
                // Too late if nobody waits any more.
                if let Some(answer) = self.asked.lock().unwrap().remove(&id) {
                    let _ = answer.send(title);
                }
                return None;
            }
            Output::Text { id, text } => {
                if let Some(answer) = self.asked.lock().unwrap().remove(&id) {
                    let _ = answer.send(Some(text));
                }
                return None;
            }
            Output::Submitted { id, refused } => {
                if let Some(answer) = self.submitted.lock().unwrap().remove(&id) {
                    let _ = answer.send(refused);
                }
                return None;
            }
            Output::Exited(exit) => {
                if s.clients.iter().all(|c| c.screen == Screen::Live) {
                    return Some(exit);
                }
                // The others still need the final screen.
                s.exit = Some(exit);
                self.program.order(Order::Snapshot);
                return None;
            }
        };
        s.clients.iter_mut().for_each(|c| c.event(&event));
        None
    }

    /// Tells the clients. New ones are refused from now on.
    pub fn end(&self, exit: Exit) {
        let mut s = self.state();
        s.ended = true;
        s.exit = Some(exit);
        // No answer comes any more.
        self.asked.lock().unwrap().clear();
        self.submitted.lock().unwrap().clear();
        for c in &mut s.clients {
            if c.screen == Screen::Attaching {
                c.json(&Reply::Error(self.not_found()));
            } else {
                c.event(&Event::Exited { exit });
            }
            c.last = true;
        }
    }

    /// Until nothing of it runs any more.
    pub async fn until_gone(&self) {
        let _ = self.gone.subscribe().wait_for(|gone| *gone).await;
    }

    pub fn set_gone(&self) {
        self.gone.send_replace(true);
    }

    pub fn ended(&self) -> bool {
        self.state().ended
    }

    /// How it ended, for a message.
    pub fn last_exit(&self) -> String {
        match self.state().exit {
            Some(Exit { code: Some(code), .. }) => format!("with code {code}"),
            Some(Exit { signal: Some(signal), .. }) => format!("by signal {signal}"),
            _ => "in an unknown way".into(),
        }
    }

    /// Asks the terminal and waits for the answer to this question. Afterwards the state contains
    /// everything that the terminal knew when it answered, because it sends in order. The answer is
    /// the title of the terminal at that moment, if it has one. It can be private, so do not log it.
    pub async fn refresh(&self, wait: Duration) -> Option<Option<String>> {
        self.ask(wait, Order::Ping).await
    }

    async fn ask(&self, wait: Duration, question: impl FnOnce(u64) -> Order) -> Option<Option<String>> {
        let id = self.next_question.fetch_add(1, Ordering::Relaxed);
        let (tx, answer) = oneshot::channel();
        {
            let mut asked = self.asked.lock().unwrap();
            asked.retain(|_, tx| !tx.is_closed());
            asked.insert(id, tx);
        }
        // Checked after the insert, because `end` removes only the questions that it sees.
        if self.ended() {
            return None;
        }
        self.program.order(question(id));
        timeout(wait, answer).await.ok()?.ok()
    }

    /// The last lines as plain text.
    pub async fn read(&self, lines: u32) -> Result<String> {
        let text = self.ask(ANSWER_WAIT, |id| Order::Read { id, lines }).await;
        text.flatten().ok_or_else(|| not_answering(self.id))
    }

    /// Sends a message to the agent in here, also while it works. The inner error says why not, and
    /// then nothing was sent. After `NotAnswering` nobody knows. The answer is `Guard::allow_message`.
    pub async fn send(&self, text: String) -> Result<std::result::Result<u64, String>> {
        let guard = self.guard.as_ref().ok_or_else(|| internal("the terminal has no agent"))?;
        // The status that we have can be old.
        self.refresh(ANSWER_WAIT).await.ok_or_else(|| not_answering(self.id))?;
        let (turns, answer) = {
            let s = self.state();
            let turns = match guard.allow_message(text.as_bytes()) {
                Ok(turns) => turns,
                Err(reason) => return Ok(Err(reason)),
            };
            // A dialog can open until the terminal has it, so the terminal looks again.
            (turns, self.submit(&s, text, &["blocked"]))
        };
        let refused = match answer {
            None => Some(Rejection::Ended),
            Some(answer) => match timeout(ANSWER_WAIT, answer).await {
                Ok(Ok(refused)) => refused,
                _ => return Err(not_answering(self.id)),
            },
        };
        Ok(match refused {
            None => Ok(turns),
            Some(reason) => {
                guard.not_sent();
                Err(match reason {
                    Rejection::Blocked => "it shows a dialog".into(),
                    Rejection::NotReading => "it does not read its input".into(),
                    _ => "it ended".into(),
                })
            }
        })
    }

    /// Input as from the controller, without attaching. The error says why nothing was sent.
    pub fn type_in(&self, input: Vec<u8>) -> std::result::Result<(), Rejection> {
        let s = self.state();
        if s.ended {
            return Err(Rejection::Ended);
        }
        if let Some(guard) = &self.guard {
            guard.allow(&input, false)?;
        }
        self.program.order(Order::Input(input));
        Ok(())
    }

    pub async fn kill(&self) -> Result<()> {
        self.program.order(Order::Terminate { grace: KILL_GRACE });
        self.wait_gone().await
    }

    pub async fn wait_gone(&self) -> Result<()> {
        match timeout(KILL_WAIT, self.until_gone()).await {
            Ok(_) => Ok(()),
            Err(_) => Err(internal("the terminal did not end in time")),
        }
    }

    /// Serves one attached client until it leaves or the terminal ends. An error before the
    /// stream starts leaves the connection usable for other requests.
    pub async fn attach(
        &self,
        stream: &mut sw8_platform::Stream,
        mode: AttachMode,
        size: Size,
    ) -> Result<()> {
        let (id, ready) = self.join(mode, size)?;
        let (mut reader, mut writer) = stream.split();
        // Both sides only end together with the connection, so it does not matter that the
        // loser stops in the middle of a frame.
        let _: io::Result<()> = tokio::select! {
            r = self.read_client(id, &mut reader) => r,
            r = self.write_client(id, &ready, &mut writer) => r,
        };
        let mut s = self.state();
        s.clients.retain(|c| c.id != id);
        s.controller.take_if(|c| *c == id);
        Ok(())
    }

    fn join(&self, mode: AttachMode, size: Size) -> Result<(u64, Arc<Notify>)> {
        let mut s = self.state();
        if s.ended {
            return Err(self.not_found());
        }
        if mode == AttachMode::Control && s.controller.is_some() {
            return Err(Error::new(ErrorCode::Controlled, "another client controls this terminal"));
        }
        let id = s.next_client;
        s.next_client += 1;
        let asked_control = mode != AttachMode::Observe;
        if asked_control {
            if let Some(old) = s.controller.replace(id)
                && let Some(old) = s.client(old)
            {
                old.event(&Event::ControlLost);
            }
            self.resize(size);
        }
        let ready = Arc::new(Notify::new());
        s.clients.push(Client {
            id,
            asked_control,
            screen: Screen::Attaching,
            queue: VecDeque::new(),
            queued: 0,
            last: false,
            ready: ready.clone(),
            refused: None,
            repaint: false,
        });
        self.program.order(Order::Snapshot);
        Ok((id, ready))
    }

    async fn read_client(&self, id: u64, r: &mut (impl tokio::io::AsyncRead + Unpin)) -> io::Result<()> {
        while let Some(frame) = read_frame(r).await? {
            let (resize, seq, input) = match frame.kind {
                Kind::Bytes => (None, None, frame.payload),
                _ => match frame.parse() {
                    Ok(Action::Resize { size }) => (Some(size), None, vec![]),
                    Ok(Action::Submit { seq, text }) => (None, Some(seq), text.into_bytes()),
                    // A newer client can have more actions.
                    Err(_) => continue,
                },
            };
            if let Some(seq) = seq {
                // An event cannot come before `Attached`, and a submission without an answer is worse.
                if self.state().client(id).is_none_or(|c| c.screen == Screen::Attaching) {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "submitted before attached"));
                }
                if input.len() > MOST_SUBMITTED {
                    self.state().submitted(id, seq, Some(Rejection::TooLarge));
                    continue;
                }
            }
            let mut sent = None;
            {
                // Under the lock, so nothing from an old controller arrives after `Take`.
                let mut s = self.state();
                let allowed = match &self.guard {
                    _ if s.controller != Some(id) => Err(Rejection::NotController),
                    Some(guard) if resize.is_none() => guard.allow(&input, seq.is_some()),
                    _ => Ok(()),
                };
                match (allowed, seq, resize) {
                    (Err(reason), Some(seq), _) => s.submitted(id, seq, Some(reason)),
                    (Err(reason), None, _) => self.refuse(&mut s, id, reason),
                    (Ok(()), _, Some(size)) => self.resize(size),
                    (Ok(()), None, None) => self.program.order(Order::Input(input)),
                    (Ok(()), Some(seq), None) => {
                        let unless: &[&str] = if self.guard.is_some() { &["blocked"] } else { &[] };
                        match self.submit(&s, String::from_utf8(input).expect("it came as text"), unless) {
                            None => s.submitted(id, seq, Some(Rejection::Ended)),
                            Some(answer) => sent = Some((seq, answer)),
                        }
                    }
                }
            }
            // The next input of this client waits behind it.
            let Some((seq, answer)) = sent else { continue };
            match timeout(ANSWER_WAIT, answer).await {
                Ok(Ok(refused)) => self.state().submitted(id, seq, refused),
                // The terminal ended. The client still gets `Exited`, and then the connection ends.
                Ok(Err(_)) => {}
                // The terminal can still take it, so only the end of the connection is a true answer.
                Err(_) => return Err(io::ErrorKind::TimedOut.into()),
            }
        }
        Ok(())
    }

    /// `None`: it was not sent, because the terminal ended.
    fn submit(
        &self,
        s: &State,
        text: String,
        unless: &[&str],
    ) -> Option<oneshot::Receiver<Option<Rejection>>> {
        if s.ended {
            return None;
        }
        let (id, (tx, answer)) = (self.next_question.fetch_add(1, Ordering::Relaxed), oneshot::channel());
        let mut submitted = self.submitted.lock().unwrap();
        submitted.retain(|_, tx| !tx.is_closed());
        submitted.insert(id, tx);
        let unless = unless.iter().map(|s| (*s).to_owned()).collect();
        self.program.order(Order::Submit { id, text, unless });
        Some(answer)
    }

    /// Asks for at most one snapshot in a burst, and never for a second one before the first came.
    fn refuse(&self, s: &mut State, id: u64, reason: Rejection) {
        let Some(c) = s.client(id) else { return };
        let mut repaint = false;
        if reason != Rejection::NotController {
            let now = Instant::now();
            let first = c.refused.replace(now).is_none_or(|last| now - last > BURST);
            repaint = first && !c.repaint && c.screen != Screen::Attaching;
        }
        c.event(&Event::Rejected { reason, repaint });
        if repaint {
            c.repaint = true;
            // A stale one gets its `Resync` anyway, as soon as it has read its queue.
            if c.screen == Screen::Live {
                self.program.order(Order::Snapshot);
            }
        }
    }

    async fn write_client(
        &self,
        id: u64,
        ready: &Notify,
        w: &mut (impl tokio::io::AsyncWrite + Unpin),
    ) -> io::Result<()> {
        let mut painted = false;
        loop {
            match self.next_frame(id) {
                Next::Wait => ready.notified().await,
                Next::End => return Ok(()),
                Next::Frame(mut kind, payload) => {
                    if matches!(kind, Kind::Snapshot | Kind::Resync) {
                        // The first one is the answer to `Attach`, whatever the terminal called it.
                        kind = if painted { Kind::Resync } else { Kind::Snapshot };
                        painted = true;
                    }
                    w.write_all(&Frame::header(kind, payload.len())).await?;
                    w.write_all(&payload).await?;
                }
            }
        }
    }

    fn next_frame(&self, id: u64) -> Next {
        let mut s = self.state();
        let Some(c) = s.client(id) else { return Next::End };
        if let Some((kind, payload)) = c.queue.pop_front() {
            if kind == Kind::Bytes {
                c.queued -= payload.len();
            }
            return Next::Frame(kind, payload);
        }
        if c.last {
            return Next::End;
        }
        if c.screen == (Screen::Stale { asked: false }) {
            c.screen = Screen::Stale { asked: true };
            self.program.order(Order::Snapshot);
        }
        Next::Wait
    }

    fn resize(&self, size: Size) {
        if let Some(size) = usable(size) {
            self.program.order(Order::Resize(size));
        }
    }

    fn not_found(&self) -> Error {
        Error::new(ErrorCode::NotFound, format!("no live terminal {}", self.id))
    }
}

/// `None` for an empty size, which a PTY without a window reports. The terminal has the same maximum.
pub fn usable(size: Size) -> Option<Size> {
    (size.cols > 0 && size.rows > 0)
        .then(|| Size { cols: size.cols.min(MAX_SIDE), rows: size.rows.min(MAX_SIDE) })
}
