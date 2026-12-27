//! A program in a PTY and the emulator that follows it. One owner thread decides everything; the
//! other threads only move bytes and tell it events. The order of its calls to `output` is the
//! order on the wire.
//!
//! ```text
//! Terminal::order --+
//! PTY reader -------+--> events --> owner --+--> output
//! child waiter -----+                       +--> PTY writer
//! ```
//!
//! The owner never blocks on the PTY, so the PTY is always read.

use crate::{pty::Pty, screen::Screen};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use sw8_protocol::{Exit, ProgramStatus, Size, client::Rejection};

/// After the child ended, the reader can still have its last output. Waiting for it delays the exit
/// by at most this.
const DRAIN: Duration = Duration::from_millis(500);
/// How often a termination looks for what is left.
const SCAN: Duration = Duration::from_millis(20);
/// A process that survives `Pty::kill` for this long hangs in the kernel or belongs to root.
const GIVE_UP: Duration = Duration::from_secs(5);
/// Input that may wait for a program that does not read. Without it the daemon's memory grows
/// without end. On Windows the console takes all input and keeps it in its own process.
const INPUT_LIMIT: usize = 4 << 20;
const READ_SIZE: usize = 64 << 10;
/// Reads that may wait for the owner. Then the PTY reader waits too, so memory stays bounded when
/// the emulator is slower than the program.
const UNHANDLED: usize = 32;

pub struct Spawn {
    pub argv: Vec<String>,
    /// The complete environment. Nothing of the daemon's own is added.
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub size: Size,
}

pub enum Order {
    Input(Vec<u8>),
    Resize(Size),
    /// Answered with `Output::Snapshot`.
    Snapshot,
    /// Answered with `Output::Pong`.
    Ping(u64),
    /// Input that is answered with `Output::Submitted`.
    Submit {
        id: u64,
        text: String,
        /// Refuse it with `Blocked` if the program reports one of these states now.
        unless: Vec<String>,
    },
    /// Answered with `Output::Text`.
    Read {
        id: u64,
        lines: u32,
    },
    /// Asks the program and all its processes to end, and ends what is left after the grace time.
    Terminate {
        grace: Duration,
    },
}

#[derive(Debug, PartialEq)]
pub enum Output {
    Bytes(Vec<u8>),
    /// The whole screen and its history, as bytes that paint it.
    Snapshot(Vec<u8>),
    /// `Bytes` after this are laid out for the new size.
    Resized(Size),
    Status(Option<ProgramStatus>),
    /// `title`: the last valid one that a program set. `None` if there is none, and from 1024 bytes on.
    Pong {
        id: u64,
        title: Option<String>,
    },
    /// `None`: the whole text is in the queue of the PTY. Otherwise nothing of it is.
    Submitted {
        id: u64,
        refused: Option<Rejection>,
    },
    /// The last lines of the screen and its history, without styles.
    Text {
        id: u64,
        text: String,
    },
    /// After the last output of the program, and after a termination that was ordered before.
    Exited(Exit),
}

/// Until this value is dropped, `Snapshot`, `Read` and `Ping` are answered, also after `Exited`.
/// Once the program ended, `Submit` is refused as `Ended` and `Input` and `Resize` are ignored.
/// `Terminate` still ends what the program left behind. If the value is dropped before `Exited`,
/// the program runs to its end.
pub struct Terminal {
    pub child_pid: u32,
    events: Sender<Event>,
}

impl Terminal {
    /// Never blocks.
    pub fn order(&self, order: Order) {
        let _ = self.events.send(Event::Order(order));
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Dropped);
    }
}

/// Starts `spec.argv` in a new PTY. `output` runs on the owner thread and must not block.
pub fn spawn(spec: Spawn, output: impl FnMut(Output) + Send + 'static) -> io::Result<Terminal> {
    let program = spec.argv.first().cloned().unwrap_or_default();
    let (events, inbox) = mpsc::channel();
    let (tx, started) = mpsc::channel();
    let own = events.clone();
    // The emulator cannot move to another thread, so the owner thread makes it.
    start_thread("terminal", move || match Owner::start(&spec, Box::new(output), &own) {
        Ok(owner) => {
            let _ = tx.send(Ok(owner.pty.pid as u32));
            owner.run(&inbox);
        }
        Err(e) => {
            let _ = tx.send(Err(e));
        }
    })
    .and_then(|()| started.recv().unwrap_or_else(|_| Err(io::Error::other("the owner thread failed"))))
    .map(|child_pid| Terminal { child_pid, events })
    .map_err(|e| io::Error::new(e.kind(), format!("cannot start {program:?}: {e}")))
}

enum Event {
    Order(Order),
    Output(Vec<u8>),
    OutputEnd,
    ChildExit(Exit),
    Dropped,
}

fn log(pid: i32, what: &str, err: impl std::fmt::Display) {
    let _ = writeln!(io::stderr(), "terminal of pid {pid}: {what}: {err}");
}

pub(crate) fn start_thread(name: &str, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    thread::Builder::new().name(name.into()).spawn(f).map(drop)
}

/// The emulator allocates `cols * rows` cells, so the daemon's numbers have limits.
fn usable(size: Size) -> Size {
    Size { cols: size.cols.clamp(1, 1000), rows: size.rows.clamp(1, 1000) }
}

/// Starts the PTY writer, the child waiter and the PTY reader. Returns the receiver that frees
/// the reader for one more read, and the sender whose drop lets the waiter reap the child.
fn helpers(pty: &Pty, events: &Sender<Event>) -> io::Result<(Input, Receiver<()>, Sender<()>)> {
    let input = Input::start(pty.writer()?, pty.pid)?;
    let ended = Arc::new(AtomicBool::new(false));
    let (done, owner_ended) = mpsc::channel::<()>();
    let (tx, pid, child, flag) = (events.clone(), pty.pid, pty.waiter()?, ended.clone());
    start_thread("terminal-child", move || {
        let exit = child.wait().unwrap_or_else(|e| {
            log(pid, "wait", e);
            Exit { code: None, signal: None }
        });
        flag.store(true, Ordering::SeqCst);
        let _ = tx.send(Event::ChildExit(exit));
        let _ = owner_ended.recv();
        child.reap();
    })?;
    let (permit, read) = mpsc::sync_channel(UNHANDLED);
    let (tx, reader) = (events.clone(), pty.reader()?);
    start_thread("terminal-out", move || read_pty(reader, &ended, &permit, &tx))?;
    Ok((input, read, done))
}

// macOS revokes the terminal when the program, its session leader, ends, so this thread ends with it.
// On Windows it ends with the last program that uses the console.
fn read_pty(mut reader: File, ended: &AtomicBool, permit: &SyncSender<()>, events: &Sender<Event>) {
    let mut buf = vec![0; READ_SIZE];
    loop {
        // Read the flag first: output that came before the end is then never missed.
        let last = ended.load(Ordering::SeqCst);
        match reader.read(&mut buf) {
            Ok(n) if n > 0 => {
                if permit.send(()).is_err() || events.send(Event::Output(buf[..n].to_vec())).is_err() {
                    return;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            // End of file: nobody has the terminal open. A living child can open it again through /dev/tty.
            _ if last => break,
            _ => thread::sleep(Duration::from_millis(10)),
        }
    }
    let _ = events.send(Event::OutputEnd);
}

struct Owner {
    pty: Pty,
    size: Size,
    screen: Screen,
    input: Input,
    /// One message for each `Event::Output` that the reader sent.
    read: Receiver<()>,
    output: Box<dyn FnMut(Output) + Send>,
    /// The child ended, but its last output can still arrive until the time.
    ending: Option<(Exit, Instant)>,
    output_ended: bool,
    exit: Option<Exit>,
    /// Set from `Terminate` until nothing is left. `Exited` waits for it.
    terminating: Option<Terminating>,
    dropped: bool,
    _done: Sender<()>,
}

struct Terminating {
    kill_at: Instant,
    next_scan: Instant,
}

impl Owner {
    fn start(
        spec: &Spawn,
        output: Box<dyn FnMut(Output) + Send>,
        events: &Sender<Event>,
    ) -> io::Result<Owner> {
        let size = usable(spec.size);
        let screen = Screen::new(size)?;
        if spec.argv.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "argv is empty"));
        }
        // Without this check a missing folder looks like a missing program.
        if !spec.cwd.is_dir() {
            let text = format!("{} is not a directory", spec.cwd.display());
            return Err(io::Error::new(io::ErrorKind::NotFound, text));
        }
        let mut pty = Pty::spawn(spec, size)?;
        // After an error nobody would ever read this terminal.
        let (input, read, done) = helpers(&pty, events).inspect_err(|_| pty.kill())?;
        Ok(Owner {
            pty,
            size,
            screen,
            input,
            read,
            output,
            ending: None,
            output_ended: false,
            exit: None,
            terminating: None,
            dropped: false,
            _done: done,
        })
    }

    /// The thread keeps a sender of `inbox`, so the wait only ends with an event or the time.
    fn run(mut self, inbox: &Receiver<Event>) {
        while !(self.dropped && self.exit.is_some() && self.terminating.is_none()) {
            // Without a deadline any long time is right.
            let wait = self
                .deadline()
                .map_or(Duration::from_secs(3600), |d| d.saturating_duration_since(Instant::now()));
            if let Ok(event) = inbox.recv_timeout(wait) {
                self.handle(event);
            }
            self.tick();
        }
    }

    fn deadline(&self) -> Option<Instant> {
        let scan = self.terminating.as_ref().map(|t| t.next_scan);
        scan.or(self.ending.filter(|_| self.exit.is_none()).map(|(_, at)| at))
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Order(order) => self.order(order),
            Event::Output(data) => {
                let _ = self.read.try_recv();
                self.output(data);
            }
            Event::OutputEnd => self.output_ended = true,
            Event::ChildExit(exit) => self.ending = Some((exit, Instant::now() + DRAIN)),
            Event::Dropped => self.dropped = true,
        }
    }

    fn order(&mut self, order: Order) {
        let ended = self.ending.is_some();
        match order {
            Order::Input(data) if !ended => {
                let _ = self.input.send(data);
            }
            Order::Resize(size) if !ended => self.resize(size),
            Order::Input(_) | Order::Resize(_) => {}
            Order::Snapshot => {
                let paint = self.screen.paint().unwrap_or_else(|e| {
                    // Whoever asked still needs the answer.
                    log(self.pty.pid, "paint", e);
                    vec![]
                });
                (self.output)(Output::Snapshot(paint));
            }
            Order::Ping(id) => (self.output)(Output::Pong { id, title: self.screen.title() }),
            Order::Submit { id, text, unless } => {
                let refused = if ended {
                    Some(Rejection::Ended)
                } else if self.screen.status().is_some_and(|s| unless.contains(&s.state)) {
                    Some(Rejection::Blocked)
                } else {
                    self.input.send(text.into()).err()
                };
                (self.output)(Output::Submitted { id, refused });
            }
            Order::Read { id, lines } => {
                let text = self.screen.text(lines as usize).unwrap_or_else(|e| {
                    log(self.pty.pid, "read", e);
                    String::new()
                });
                (self.output)(Output::Text { id, text });
            }
            Order::Terminate { grace } => self.terminate(grace),
        }
    }

    fn resize(&mut self, size: Size) {
        let size = usable(size);
        if size == self.size {
            return;
        }
        let replies = match self.screen.resize(size) {
            Ok(replies) => replies,
            Err(e) => return log(self.pty.pid, "resize", e),
        };
        if let Err(e) = self.pty.resize(size) {
            log(self.pty.pid, "resize", e);
        }
        let _ = self.input.send(replies);
        self.size = size;
        (self.output)(Output::Resized(size));
    }

    fn output(&mut self, data: Vec<u8>) {
        // A background job can write after `Exited`. Nothing of the program may follow it.
        if self.exit.is_some() {
            return;
        }
        let before = self.screen.status().cloned();
        let replies = self.screen.write(&data);
        let _ = self.input.send(replies);
        (self.output)(Output::Bytes(data));
        let status = self.screen.status().cloned();
        if status != before {
            (self.output)(Output::Status(status));
        }
    }

    fn terminate(&mut self, grace: Duration) {
        let now = Instant::now();
        let kill_at = now + grace;
        match &mut self.terminating {
            // A second order can only make it faster.
            Some(t) => t.kill_at = t.kill_at.min(kill_at),
            None => {
                self.pty.soften();
                self.terminating = Some(Terminating { kill_at, next_scan: now });
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if let Some(t) = self.terminating.as_mut().filter(|t| now >= t.next_scan) {
            t.next_scan = now + SCAN;
            let left = self.pty.alive();
            if left.is_empty() && self.ending.is_some() {
                self.terminating = None;
            } else if now >= t.kill_at + GIVE_UP {
                log(self.pty.pid, "terminate", format!("these processes cannot be ended: {left:?}"));
                self.ending.get_or_insert((Exit { code: None, signal: None }, now));
                self.terminating = None;
            } else if now >= t.kill_at {
                // Every time again: a process can start another one in between.
                self.pty.kill();
            }
        }
        if self.terminating.is_some() {
            return;
        }
        if let Some((exit, at)) = self.ending
            && self.exit.is_none()
            && (self.output_ended || now >= at)
        {
            self.exit = Some(exit);
            (self.output)(Output::Exited(exit));
        }
    }
}

/// Keyboard input has its own thread, because a program that does not read blocks the write.
struct Input {
    tx: Sender<Vec<u8>>,
    waiting: Arc<AtomicUsize>,
    pid: i32,
    /// Dropping is logged once, or a stuck program would fill the log.
    dropped: bool,
}

impl Input {
    fn start(mut writer: File, pid: i32) -> io::Result<Input> {
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let count = waiting.clone();
        start_thread("terminal-in", move || {
            for data in rx {
                // Fails only when the program is gone, and the owner learns that elsewhere.
                let _ = writer.write_all(&data);
                count.fetch_sub(data.len(), Ordering::SeqCst);
            }
        })?;
        Ok(Input { tx, waiting, pid, dropped: false })
    }

    /// Takes all of it or nothing.
    fn send(&mut self, data: Vec<u8>) -> Result<(), Rejection> {
        if data.is_empty() {
            return Ok(());
        }
        if self.waiting.load(Ordering::SeqCst) + data.len() > INPUT_LIMIT {
            if !std::mem::replace(&mut self.dropped, true) {
                log(self.pid, "input", "dropped, the program does not read");
            }
            return Err(Rejection::NotReading);
        }
        self.waiting.fetch_add(data.len(), Ordering::SeqCst);
        self.tx.send(data).map_err(|unsent| {
            self.waiting.fetch_sub(unsent.0.len(), Ordering::SeqCst);
            Rejection::Ended
        })
    }
}
