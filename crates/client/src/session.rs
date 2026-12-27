//! One open terminal tab: an attached connection and the screen that its output paints.
//!
//! ```text
//! socket reader --frames--+
//!                         +--> owner (connection, emulator) --> latest changes --> `take`
//! `key`, `submit`, ... ---+                                          `wake` -----> the window
//! ```
//!
//! The owner sleeps until something happens. Nothing in here can fill the memory: the reader waits
//! for the owner, and changes that the window did not take yet are replaced by newer ones.
//!
//! The daemon answers the queries of the program, so this emulator answers none.

use libghostty_vt::{
    RenderState, Terminal,
    key::{self, Action as KeyAction, Mods},
    mode::Mode,
    mouse,
    render::{CellIterator, RowIterator},
    screen::{CellWide, Screen},
    style::Underline,
    terminal::{CursorStyle, ScrollViewport},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    net::Shutdown,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use sw8_platform::UnixStream;
use sw8_protocol::{
    Exit, Size, TerminalId,
    client::{Action, AttachMode, ErrorCode, Event, Hello, MOST_SUBMITTED, Rejection, Reply, Request},
    frame::{self, Frame, Kind},
};

/// The history is in memory, and a program can print without end.
const SCROLLBACK_BYTES: usize = 10_000_000;
/// The daemon answers and reads at once. If it does not for this long, it hangs.
const DAEMON_WAIT: Duration = Duration::from_secs(10);
/// The shortest time between two pictures.
const PICTURE: Duration = Duration::from_millis(16);
/// A program that draws in one go (mode 2026) can ask to wait, but not forever.
const DRAWING: Duration = Duration::from_millis(200);
/// Calls that wait for the owner. Without it a daemon that hangs fills the memory.
const MOST_WAITING: usize = 1000;

/// Cells of one row that look the same.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Run {
    /// The first column. A wide character has its own run, so a font cannot shift what follows.
    pub x: u16,
    /// In cells.
    pub width: u16,
    pub text: String,
    /// `None`: the default color of the theme.
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub underline: bool,
    pub strike: bool,
    pub inverse: bool,
}

impl Run {
    fn same_look(&self, other: &Run) -> bool {
        let look = |r: &Run| (r.fg, r.bg, [r.bold, r.italic, r.faint, r.underline, r.strike, r.inverse]);
        look(self) == look(other)
    }
    fn is_blank(&self) -> bool {
        self.text == " " && self.bg.is_none() && !self.underline && !self.strike && !self.inverse
    }
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Block,
    Hollow,
    Bar,
    Underline,
}

#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)]
pub enum Control {
    /// Not attached yet. Input is refused.
    #[default]
    Connecting,
    Control,
    /// Another client has control, or only a look was wanted.
    Observer,
    /// Somebody took control from this session.
    Lost,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The daemon gave it to the program. Whether the program or a model took it, nobody knows.
    Accepted,
    /// Nothing of it was sent to the program.
    Refused,
    /// The connection ended before the answer. Never send it again without the user.
    Unknown,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Submitted {
    pub id: u64,
    pub state: Outcome,
    pub reason: Option<String>,
}

/// What is new since the last `take`, and the current state of the rest.
#[derive(Serialize, Clone, Debug)]
pub struct Changes {
    pub size: Size,
    /// All rows are new. Forget the old ones.
    pub full: bool,
    pub lines: Vec<(u16, Vec<Run>)>,
    /// Column, row and shape. `None`: hidden or scrolled away.
    pub cursor: Option<(u16, u16, Shape)>,
    /// The program takes several lines as one paste.
    pub bracketed_paste: bool,
    pub control: Control,
    /// Why input was dropped. Only once.
    pub notice: Option<String>,
    /// The result of the last `submit`. Only once.
    pub submitted: Option<Submitted>,
    /// Why the connection broke or never worked. The terminal can still run: open a new session.
    pub offline: Option<String>,
    /// The terminal itself is gone.
    pub ended: Option<String>,
}

/// A `keydown` event of the browser, with its names.
#[derive(Deserialize, Clone, Debug)]
pub struct Key {
    /// `KeyboardEvent.code`
    pub code: String,
    /// `KeyboardEvent.key`
    pub text: String,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

enum Msg {
    /// One frame waits in the other channel.
    Frame,
    NoMoreFrames,
    Key(Key),
    Text(String),
    Paste(String),
    Submit(u64, String),
    Resize(Size),
    Scroll(isize, [u16; 2]),
    Stop,
}

struct State {
    changes: Changes,
    lines: BTreeMap<u16, Vec<Run>>,
    /// The window was called and did not take yet.
    woken: bool,
    last_submit: u64,
    /// Its result was not taken yet.
    open_submit: bool,
}

struct Shared {
    state: Mutex<State>,
    /// `Err` after a stop, so that a connection that comes later does not start.
    stream: Mutex<Result<Option<UnixStream>, ()>>,
    waiting: AtomicUsize,
    /// `None` after a stop.
    wake: Mutex<Option<Box<dyn Fn() + Send>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn change(&self, change: impl FnOnce(&mut State)) {
        let mut s = lock(&self.state);
        change(&mut s);
        let first = !std::mem::replace(&mut s.woken, true);
        drop(s);
        if let Some(wake) = lock(&self.wake).as_ref().filter(|_| first) {
            wake();
        }
    }
}

pub struct Session {
    shared: Arc<Shared>,
    tx: Sender<Msg>,
}

impl Session {
    /// Returns at once and connects on its own thread. `connect` gives a fresh connection to the daemon
    /// of the terminal. `wake` says that `take` has something new, and it is not called again before
    /// the next `take`. With the control, the terminal gets `size`.
    pub fn open(
        connect: impl FnOnce() -> io::Result<UnixStream> + Send + 'static,
        terminal: TerminalId,
        mode: AttachMode,
        size: Size,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Session, String> {
        let changes = Changes {
            size,
            full: true,
            lines: vec![],
            cursor: None,
            bracketed_paste: false,
            control: Control::Connecting,
            notice: None,
            submitted: None,
            offline: None,
            ended: None,
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                changes,
                lines: BTreeMap::new(),
                woken: false,
                last_submit: 0,
                open_submit: false,
            }),
            stream: Mutex::new(Ok(None)),
            waiting: AtomicUsize::new(0),
            wake: Mutex::new(Some(Box::new(wake))),
        });
        let (tx, rx) = mpsc::channel();
        let target = Target { terminal, mode, size };
        let (all, events) = (shared.clone(), tx.clone());
        thread::Builder::new()
            .name("session".into())
            .spawn(move || own(connect, &target, &all, &events, &rx))
            .map_err(|e| format!("cannot start a thread: {e}"))?;
        Ok(Session { shared, tx })
    }

    pub fn take(&self) -> Changes {
        let mut s = lock(&self.shared.state);
        s.woken = false;
        let mut changes = s.changes.clone();
        changes.lines = std::mem::take(&mut s.lines).into_iter().collect();
        s.changes.full = false;
        s.changes.notice = None;
        if s.changes.submitted.take().is_some() {
            s.open_submit = false;
        }
        changes
    }

    /// One pressed or repeated key. Keys with Cmd belong to the window.
    pub fn key(&self, key: Key) {
        if !key.meta {
            self.input(Msg::Key(key));
        }
    }

    /// Finished text of an input method. Control characters are keys and not text.
    pub fn text(&self, text: &str) {
        if !text.is_empty() && !text.contains(char::is_control) {
            self.input(Msg::Text(text.into()));
        }
    }

    /// Text from the clipboard, without an Enter at the end.
    pub fn paste(&self, text: &str) -> Result<(), String> {
        let text = {
            let s = lock(&self.shared.state);
            may_write(&s)?;
            // The daemon ends a connection that sends a larger frame. Room for the paste marks.
            if text.len() > frame::MAX_PAYLOAD - 12 {
                return Err(format!("The text is over the limit of {} MB.", frame::MAX_PAYLOAD >> 20));
            }
            check(text, s.changes.bracketed_paste)?
        };
        self.send(Msg::Paste(text))
    }

    /// Sends one message of the composer and an Enter, exactly once and never again. `Err`: nothing
    /// was sent. The result for the id comes with `take`.
    pub fn submit(&self, text: &str) -> Result<u64, String> {
        let (id, text) = {
            let mut s = lock(&self.shared.state);
            may_write(&s)?;
            if s.open_submit {
                return Err("The last message has no answer yet.".into());
            }
            // The daemon takes no more. Room for the paste marks and the Enter.
            if text.len() > MOST_SUBMITTED - 64 {
                return Err(format!("The text is over the limit of {} KB.", MOST_SUBMITTED >> 10));
            }
            let text = check(text, s.changes.bracketed_paste)?;
            s.open_submit = true;
            s.last_submit += 1;
            (s.last_submit, text)
        };
        self.send(Msg::Submit(id, text)).inspect_err(|_| lock(&self.shared.state).open_submit = false)?;
        Ok(id)
    }

    pub fn resize(&self, size: Size) {
        let _ = self.send(Msg::Resize(size));
    }

    /// A wheel over the cell `at`. Negative is up. A program that asked for the wheel gets it,
    /// otherwise the window moves through the history, and input goes back to the end.
    pub fn scroll(&self, lines: i32, at: [u16; 2]) {
        let _ = self.send(Msg::Scroll(lines as isize, at));
    }

    fn input(&self, msg: Msg) {
        // A key from before the connection, or after its end, must not arrive later.
        let sent = may_write(&lock(&self.shared.state)).and_then(|()| self.send(msg));
        if let Err(why) = sent {
            self.shared.change(|s| s.changes.notice = Some(why));
        }
    }

    fn send(&self, msg: Msg) -> Result<(), String> {
        if self.shared.waiting.fetch_add(1, Ordering::SeqCst) >= MOST_WAITING {
            self.shared.waiting.fetch_sub(1, Ordering::SeqCst);
            return Err("The daemon does not read. Nothing was sent.".into());
        }
        self.tx.send(msg).map_err(|_| "The session ended.".into())
    }
}

impl Drop for Session {
    /// Detaches. `wake` is not called after this. It does not wait: a connection over a slow network
    /// can need seconds to fail.
    fn drop(&mut self) {
        *lock(&self.shared.wake) = None;
        // This also ends a read or a write that waits for the daemon.
        if let Ok(Some(stream)) = std::mem::replace(&mut *lock(&self.shared.stream), Err(())) {
            let _ = stream.shutdown(Shutdown::Both);
        }
        let _ = self.tx.send(Msg::Stop);
    }
}

fn may_write(s: &State) -> Result<(), String> {
    match (s.changes.ended.as_ref().or(s.changes.offline.as_ref()), s.changes.control) {
        (Some(_), _) => Err("The terminal is not connected. Nothing was sent.".into()),
        (_, Control::Control) => Ok(()),
        (_, Control::Connecting) => Err("Not connected yet. Nothing was sent.".into()),
        (_, Control::Observer | Control::Lost) => {
            Err("Another client controls this terminal. Nothing was sent.".into())
        }
    }
}

/// The text with `\n` as its only line end. A control character could act as a key, or end the
/// paste early.
fn check(text: &str, bracketed: bool) -> Result<String, String> {
    let text = text.replace("\r\n", "\n");
    if text.trim().is_empty() {
        return Err("There is no text.".into());
    }
    if text.contains(|c: char| c.is_control() && c != '\n' && c != '\t') {
        return Err("The text contains a control character. Nothing was sent.".into());
    }
    if !bracketed && text.contains(['\n', '\t']) {
        return Err(
            "This program does not take several lines or tabs as one text now. Nothing was sent.".into()
        );
    }
    Ok(text)
}

struct Target {
    terminal: TerminalId,
    mode: AttachMode,
    size: Size,
}

/// Why a session is over.
enum End {
    Offline(String),
    Ended(String),
}

impl End {
    fn tell(self, s: &mut State) {
        match self {
            End::Offline(why) => s.changes.offline = Some(why),
            End::Ended(why) => s.changes.ended = Some(why),
        }
    }
}

/// The whole life of the session. Errors of the emulator end it: a wrong screen is worse than none.
fn own(
    connect: impl FnOnce() -> io::Result<UnixStream>,
    target: &Target,
    shared: &Shared,
    tx: &Sender<Msg>,
    rx: &Receiver<Msg>,
) {
    let end = match attach(connect, target, shared) {
        Err(end) => end,
        Ok(stream) => {
            let (frames, incoming) = mpsc::sync_channel(2);
            let events = tx.clone();
            let reader = stream.try_clone().and_then(|s| {
                thread::Builder::new().name("session-reader".into()).spawn(move || read(s, &frames, &events))
            });
            match reader.map_err(|e| e.to_string()).and_then(|_| {
                let size = lock(&shared.state).changes.size;
                let term = new_terminal(size).map_err(|e| e.to_string())?;
                Ok(Owner { stream: &stream, shared, term, size, rows: vec![], open: None })
            }) {
                Err(why) => End::Offline(why),
                Ok(mut owner) => {
                    let end = owner.run(rx, &incoming);
                    let _ = stream.shutdown(Shutdown::Both);
                    if let Some(end) = end {
                        owner.last_words(rx, end);
                    }
                    return;
                }
            }
        }
    };
    shared.change(|s| end.tell(s));
}

fn read(mut stream: UnixStream, frames: &SyncSender<Frame>, events: &Sender<Msg>) {
    while let Ok(Some(f)) = frame::read(&mut stream) {
        if frames.send(f).is_err() || events.send(Msg::Frame).is_err() {
            return;
        }
    }
    let _ = events.send(Msg::NoMoreFrames);
}

fn attach(
    connect: impl FnOnce() -> io::Result<UnixStream>,
    target: &Target,
    shared: &Shared,
) -> Result<UnixStream, End> {
    let offline = |why: &str| End::Offline(why.into());
    let lost = |e: io::Error| End::Offline(format!("The sw8shop daemon does not answer: {e}"));
    let mut stream = connect().map_err(lost)?;
    {
        let mut slot = lock(&shared.stream);
        if slot.is_err() {
            return Err(offline("stopped"));
        }
        *slot = Ok(Some(stream.try_clone().map_err(lost)?));
    }
    stream.set_read_timeout(Some(DAEMON_WAIT)).map_err(lost)?;
    stream.set_write_timeout(Some(DAEMON_WAIT)).map_err(lost)?;
    let mut ask = |f: Frame| -> Result<Reply, End> {
        frame::write(&mut stream, &f).map_err(lost)?;
        let reply = frame::read(&mut stream).map_err(lost)?;
        reply.ok_or_else(|| offline("The sw8shop daemon closed the connection."))?.parse().map_err(lost)
    };
    match ask(Frame::json(&Hello::default()))? {
        Reply::Daemon(_) => {}
        Reply::Error(e) => return Err(End::Offline(e.message)),
        _ => return Err(offline("The sw8shop daemon gave a wrong answer.")),
    }
    let &Target { terminal, mode, size } = target;
    let size = match ask(Frame::json(&Request::Attach { terminal, mode, size }))? {
        Reply::Attached(t) => t.size,
        Reply::Error(e) if e.code == ErrorCode::NotFound => return Err(End::Ended(e.message)),
        Reply::Error(e) => return Err(End::Offline(e.message)),
        _ => return Err(offline("The sw8shop daemon gave a wrong answer.")),
    };
    stream.set_read_timeout(None).map_err(lost)?;
    shared.change(|s| {
        s.changes.size = size;
        s.changes.control = if mode == AttachMode::Observe { Control::Observer } else { Control::Control };
    });
    Ok(stream)
}

type Vt<T> = libghostty_vt::error::Result<T>;

fn new_terminal(size: Size) -> Vt<Terminal<'static>> {
    let mut term = Terminal::new(size.cols, size.rows)?;
    term.set_scrollback_max_bytes(Some(SCROLLBACK_BYTES))?;
    // Like the daemon, or the two screens could differ.
    term.set_default_mode(Mode::GRAPHEME_CLUSTER, true)?;
    Ok(term)
}

struct Owner<'a> {
    stream: &'a UnixStream,
    shared: &'a Shared,
    term: Terminal<'static>,
    /// The size that the window wants.
    size: Size,
    /// The last picture. Empty: the next one is complete.
    rows: Vec<Vec<Run>>,
    open: Option<u64>,
}

impl Owner<'_> {
    /// `None` after a stop.
    fn run(&mut self, rx: &Receiver<Msg>, frames: &Receiver<Frame>) -> Option<End> {
        let broken = |e| Some(End::Offline(format!("The terminal cannot be shown: {e}")));
        let mut next_picture = Instant::now();
        let mut changed = false;
        let mut drawing: Option<Instant> = None;
        loop {
            let msg = if changed {
                let since = self.mode(Mode::SYNC_OUTPUT).then(|| *drawing.get_or_insert_with(Instant::now));
                drawing = since;
                let due = since.map_or(next_picture, |s| next_picture.max(s + DRAWING));
                let wait = due.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    if let Err(e) = self.picture() {
                        return broken(e);
                    }
                    changed = false;
                    next_picture = Instant::now() + PICTURE;
                    continue;
                }
                match rx.recv_timeout(wait) {
                    Err(RecvTimeoutError::Timeout) => continue,
                    msg => msg.ok()?,
                }
            } else {
                rx.recv().ok()?
            };
            let done = match msg {
                Msg::Stop => return None,
                Msg::NoMoreFrames => {
                    return Some(End::Offline("The connection to the sw8shop daemon was lost.".into()));
                }
                Msg::Frame => {
                    changed = true;
                    match self.frame(&frames.recv().ok()?) {
                        Ok(None) => Ok(()),
                        Ok(Some(end)) => return Some(End::Ended(end)),
                        Err(e) => return broken(e),
                    }
                }
                msg => {
                    self.shared.waiting.fetch_sub(1, Ordering::SeqCst);
                    changed = true;
                    self.call(msg)
                }
            };
            if let Err(e) = done {
                return Some(End::Offline(format!("The connection to the sw8shop daemon was lost: {e}")));
            }
        }
    }

    /// The last screen stays and can be scrolled.
    fn last_words(&mut self, rx: &Receiver<Msg>, end: End) {
        let _ = self.picture();
        self.shared.change(|s| {
            end.tell(s);
            if let Some(id) = self.open.take() {
                let reason = Some("The connection ended before the answer.".into());
                s.changes.submitted = Some(Submitted { id, state: Outcome::Unknown, reason });
            }
        });
        for msg in rx {
            match msg {
                Msg::Stop => return,
                Msg::Frame | Msg::NoMoreFrames => {}
                msg => {
                    self.shared.waiting.fetch_sub(1, Ordering::SeqCst);
                    match msg {
                        Msg::Scroll(lines, _) => {
                            let _ = self.term.scroll_viewport(ScrollViewport::Delta(lines));
                            let _ = self.picture();
                        }
                        // It was accepted a moment before the end.
                        Msg::Submit(id, _) => self.shared.change(|s| {
                            let reason = Some("The terminal is not connected. Nothing was sent.".into());
                            s.changes.submitted = Some(Submitted { id, state: Outcome::Refused, reason });
                        }),
                        _ => {}
                    }
                }
            }
        }
    }

    fn mode(&self, mode: Mode) -> bool {
        self.term.mode(mode).unwrap_or(false)
    }

    /// Returns the reason if this was the end.
    fn frame(&mut self, f: &Frame) -> Vt<Option<String>> {
        match f.kind {
            Kind::Bytes => self.term.vt_write(&f.payload),
            Kind::Snapshot | Kind::Resync => {
                self.term = new_terminal(lock(&self.shared.state).changes.size)?;
                self.term.vt_write(&f.payload);
                self.rows.clear();
            }
            Kind::Json => match f.parse::<Event>() {
                // A `Resync` for this size follows.
                Ok(Event::Resized { size }) => self.shared.change(|s| s.changes.size = size),
                Ok(Event::ControlLost) => self.shared.change(|s| s.changes.control = Control::Lost),
                Ok(Event::Rejected { reason, .. }) => {
                    self.shared.change(|s| s.changes.notice = Some(refusal(reason)));
                }
                Ok(Event::Submitted { seq, refused }) => {
                    if self.open.take_if(|id| *id == seq).is_some() {
                        let (state, reason) = match refused {
                            None => (Outcome::Accepted, None),
                            Some(r) => (Outcome::Refused, Some(refusal(r))),
                        };
                        self.shared
                            .change(|s| s.changes.submitted = Some(Submitted { id: seq, state, reason }));
                    }
                }
                Ok(Event::Exited { exit }) => return Ok(Some(end_of_program(exit))),
                // The status is in the terminal list. A newer daemon can have more events.
                Ok(Event::Status { .. } | Event::Unknown) | Err(_) => {}
            },
        }
        Ok(None)
    }

    fn call(&mut self, msg: Msg) -> io::Result<()> {
        let bytes = match msg {
            Msg::Key(key) => encode(&self.term, &key).map_err(io::Error::other)?,
            Msg::Text(text) => text.into_bytes(),
            Msg::Paste(text) => match self.pasted(&text) {
                Ok(text) => text.into_bytes(),
                Err(why) => {
                    self.shared.change(|s| s.changes.notice = Some(why));
                    return Ok(());
                }
            },
            Msg::Submit(id, text) => return self.submit(id, &text),
            Msg::Resize(size) => {
                let controls = lock(&self.shared.state).changes.control == Control::Control;
                if controls && size != self.size && size.cols > 0 && size.rows > 0 {
                    self.size = size;
                    return self.write(&Frame::json(&Action::Resize { size }));
                }
                return Ok(());
            }
            Msg::Scroll(lines, at) => match self.wheel(lines, at).map_err(io::Error::other)? {
                Some(bytes) => bytes,
                None => {
                    return self.term.scroll_viewport(ScrollViewport::Delta(lines)).map_err(io::Error::other);
                }
            },
            Msg::Frame | Msg::NoMoreFrames | Msg::Stop => return Ok(()),
        };
        if bytes.is_empty() {
            return Ok(());
        }
        self.leave_history()?;
        self.write(&Frame { kind: Kind::Bytes, payload: bytes })
    }

    fn submit(&mut self, id: u64, text: &str) -> io::Result<()> {
        let enter = Key {
            code: "Enter".into(),
            text: "Enter".into(),
            shift: false,
            ctrl: false,
            alt: false,
            meta: false,
        };
        let enter = encode(&self.term, &enter).map_err(io::Error::other)?;
        match self.pasted(text) {
            Err(why) => self.shared.change(|s| {
                s.changes.submitted = Some(Submitted { id, state: Outcome::Refused, reason: Some(why) });
            }),
            Ok(text) => {
                self.open = Some(id);
                self.leave_history()?;
                let text = text + &String::from_utf8_lossy(&enter);
                self.write(&Frame::json(&Action::Submit { seq: id, text }))?;
            }
        }
        Ok(())
    }

    /// The program can have changed its mode since `check`.
    fn pasted(&self, text: &str) -> Result<String, String> {
        let bracketed = self.mode(Mode::BRACKETED_PASTE);
        let text = check(text, bracketed)?;
        Ok(if bracketed { format!("\x1b[200~{text}\x1b[201~") } else { text })
    }

    /// What the program asked the wheel to be, as a terminal does it: mouse reports, or arrow keys
    /// on its own screen. `None`: the window scrolls its history. An observer only scrolls.
    fn wheel(&self, lines: isize, at: [u16; 2]) -> Vt<Option<Vec<u8>>> {
        if lock(&self.shared.state).changes.control != Control::Control {
            return Ok(None);
        }
        let mut bytes = vec![];
        if self.term.is_mouse_tracking()? {
            let (cols, rows) = (self.term.cols()?, self.term.rows()?);
            let mut encoder = mouse::Encoder::new()?;
            // One pixel for each cell, so a position is a cell.
            encoder.set_options_from_terminal(&self.term).set_size(mouse::EncoderSize {
                screen_width: cols.into(),
                screen_height: rows.into(),
                cell_width: 1,
                cell_height: 1,
                padding_top: 0,
                padding_bottom: 0,
                padding_right: 0,
                padding_left: 0,
            })?;
            let mut event = mouse::Event::new()?;
            let button = if lines < 0 { mouse::Button::Four } else { mouse::Button::Five };
            let (x, y) = (at[0].min(cols - 1), at[1].min(rows - 1));
            event
                .set_action(mouse::Action::Press)
                .set_button(Some(button))
                .set_position(mouse::Position { x: f32::from(x) + 0.5, y: f32::from(y) + 0.5 });
            for _ in 0..lines.unsigned_abs() {
                encoder.encode_to_vec(&event, &mut bytes)?;
            }
        } else if self.term.active_screen()? == Screen::Alternate && self.mode(Mode::ALT_SCROLL) {
            let name = if lines < 0 { "ArrowUp" } else { "ArrowDown" };
            let arrow = Key {
                code: name.into(),
                text: name.into(),
                shift: false,
                ctrl: false,
                alt: false,
                meta: false,
            };
            bytes = encode(&self.term, &arrow)?.repeat(lines.unsigned_abs());
        }
        Ok((!bytes.is_empty()).then_some(bytes))
    }

    fn leave_history(&mut self) -> io::Result<()> {
        self.term.scroll_viewport(ScrollViewport::Bottom).map_err(io::Error::other)
    }

    fn write(&self, f: &Frame) -> io::Result<()> {
        frame::write(&mut &*self.stream, f)
    }

    /// Publishes what is different from the last picture.
    fn picture(&mut self) -> Vt<()> {
        let (rows, cursor) = draw(&self.term)?;
        let bracketed_paste = self.mode(Mode::BRACKETED_PASTE);
        let full = self.rows.len() != rows.len();
        let mut new: BTreeMap<u16, Vec<Run>> = BTreeMap::new();
        for (y, row) in rows.iter().enumerate() {
            if full || self.rows[y] != *row {
                new.insert(y as u16, row.clone());
            }
        }
        self.rows = rows;
        let same = {
            let before = &lock(&self.shared.state).changes;
            new.is_empty() && before.cursor == cursor && before.bracketed_paste == bracketed_paste
        };
        if same && !full {
            return Ok(());
        }
        self.shared.change(|s| {
            if full {
                s.lines.clear();
                s.changes.full = true;
            }
            s.lines.extend(new);
            s.changes.cursor = cursor;
            s.changes.bracketed_paste = bracketed_paste;
        });
        Ok(())
    }
}

type Picture = (Vec<Vec<Run>>, Option<(u16, u16, Shape)>);

fn draw(term: &Terminal<'_>) -> Vt<Picture> {
    let mut state = RenderState::new()?;
    let screen = state.update(term)?;
    let mut rows = vec![];
    let (mut row_iter, mut cell_iter) = (RowIterator::new()?, CellIterator::new()?);
    let mut row_iteration = row_iter.update(&screen)?;
    while let Some(row) = row_iteration.next() {
        let mut cells = cell_iter.update(row)?;
        let mut runs: Vec<Run> = vec![];
        let mut x = 0;
        while let Some(cell) = cells.next() {
            let wide = cell.raw_cell()?.wide()?;
            if wide != CellWide::SpacerTail {
                let style = cell.style()?;
                let mut text: String = cell.graphemes()?.into_iter().collect();
                if text.is_empty() || style.invisible {
                    text = " ".into();
                }
                let rgb = |c: libghostty_vt::color::Rgb| [c.r, c.g, c.b];
                let run = Run {
                    x,
                    width: if wide == CellWide::Wide { 2 } else { 1 },
                    text,
                    fg: cell.fg_color()?.map(rgb),
                    bg: cell.bg_color()?.map(rgb),
                    bold: style.bold,
                    italic: style.italic,
                    faint: style.faint,
                    underline: style.underline != Underline::None,
                    strike: style.strikethrough,
                    inverse: style.inverse,
                };
                add(&mut runs, run);
            }
            x += 1;
        }
        while let Some(last) = runs.last_mut() {
            let blank = Run { text: " ".into(), ..last.clone() }.is_blank();
            if blank {
                let text = last.text.trim_end_matches(' ').len();
                last.width -= (last.text.len() - text) as u16;
                last.text.truncate(text);
            }
            if !last.text.is_empty() {
                break;
            }
            runs.pop();
        }
        rows.push(runs);
    }
    let cursor = screen.cursor()?;
    let shape = match cursor.visual_style {
        CursorStyle::Bar => Shape::Bar,
        CursorStyle::Underline => Shape::Underline,
        CursorStyle::BlockHollow => Shape::Hollow,
        _ => Shape::Block,
    };
    Ok((rows, cursor.viewport.filter(|_| cursor.visible).map(|at| (at.x, at.y, shape))))
}

/// Joins simple characters that look the same. Everything that a font can draw wider or narrower
/// than its cells stays alone.
fn add(runs: &mut Vec<Run>, run: Run) {
    let simple =
        |r: &Run| r.text.chars().all(|c| c < '\u{300}') && r.width as usize == r.text.chars().count();
    match runs.last_mut() {
        Some(last) if simple(last) && simple(&run) && last.same_look(&run) => {
            last.text += &run.text;
            last.width += run.width;
        }
        _ => runs.push(run),
    }
}

fn encode(term: &Terminal<'_>, key: &Key) -> Vt<Vec<u8>> {
    // The names are the same except for letters.
    let name = key.code.strip_prefix("Key").filter(|n| n.len() == 1).unwrap_or(&key.code);
    let code = (0..=255).filter_map(|n: i32| key::Key::try_from(n).ok()).find(|k| format!("{k:?}") == name);
    // `KeyboardEvent.key` is one character, or the name of a key that makes none.
    let mut chars = key.text.chars();
    let first = chars.next().filter(|c| !c.is_control());
    let named = key.text.len() > 1 && key.text.chars().all(|c| c.is_ascii_alphanumeric());
    let text = first.filter(|_| !named).map(|_| key.text.clone());

    let mut mods = Mods::empty();
    mods.set(Mods::SHIFT, key.shift);
    mods.set(Mods::CTRL, key.ctrl);
    mods.set(Mods::ALT, key.alt);
    let mut event = key::Event::new()?;
    event.set_action(KeyAction::Press).set_key(code.unwrap_or(key::Key::Unidentified)).set_mods(mods);
    if let (Some(_), Some(c)) = (&text, first) {
        event.set_unshifted_codepoint(c.to_lowercase().next().unwrap_or(c));
        // Shift already changed the character.
        event.set_consumed_mods(mods & Mods::SHIFT);
    }
    event.set_utf8(text);
    let mut bytes = vec![];
    key::Encoder::new()?.set_options_from_terminal(term).encode_to_vec(&event, &mut bytes)?;
    Ok(bytes)
}

fn refusal(reason: Rejection) -> String {
    match reason {
        Rejection::NotController => "Another client controls this terminal.",
        Rejection::Unconfirmed => "The conversation of this agent is not confirmed yet.",
        Rejection::Stopping => "This agent is going to sleep.",
        Rejection::NotRecorded => "The daemon could not store that the agent got input.",
        Rejection::TooLarge => "The text is too long.",
        Rejection::NotReading => "The program does not read its input now.",
        Rejection::Ended => "This terminal has ended.",
        Rejection::Blocked => "The program asks a question. Answer it in the terminal first.",
        Rejection::Unknown => "The daemon did not take this.",
    }
    .into()
}

fn end_of_program(exit: Exit) -> String {
    match (exit.code, exit.signal) {
        (Some(code), _) => format!("The program ended with code {code}."),
        (_, Some(signal)) => format!("The program was ended by signal {signal}."),
        _ => "The program ended.".into(),
    }
}

#[cfg(test)]
#[path = "session/tests.rs"]
mod tests;
