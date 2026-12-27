//! Deterministic stand-in for a coding agent.
//!
//! Like a real agent it uses raw mode: no echo, and Ctrl-C is a byte. A line ends with CR or LF.
//! Journal lines are `<unix ms> <event>`. An event is written to the journal before the terminal,
//! so a blocked terminal is visible as a journal that stops.

use clap::Parser;
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime},
};

#[derive(Parser)]
struct Args {
    #[arg(long, default_value_t = 100)]
    tick_ms: u64,
    #[arg(long)]
    journal: Option<PathBuf>,
    /// Runs this command at the start, before anybody can attach.
    #[arg(long)]
    run: Option<String>,
    /// Internal: the child of `spawn`. It only waits.
    #[arg(long, hide = true)]
    background: bool,
}

/// Ends by itself after this time, so that a failed test cannot leak it forever.
const LIFETIME: Duration = Duration::from_secs(3600);
/// How long `ask` waits for the first reply, and then for more.
const FIRST_REPLY: Duration = Duration::from_secs(5);
const MORE_REPLIES: Duration = Duration::from_millis(300);
/// Between the writes of `ask`, so that they arrive as separate output.
const ASK_GAP: Duration = Duration::from_millis(20);

struct Agent {
    /// Keyboard input as it arrives.
    input: mpsc::Receiver<Vec<u8>>,
    journal: Option<File>,
    commands: u64,
}

impl Agent {
    fn journal(&mut self, event: &str) {
        if let Some(f) = &mut self.journal {
            let ms = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_millis();
            f.write_all(format!("{ms} {event}\n").as_bytes()).expect("write the journal");
        }
    }

    /// One write per call. Errors are ignored: a stubborn agent survives the loss of its terminal.
    fn print(&self, text: &str) {
        let mut out = io::stdout();
        let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    }

    /// An event that goes to the journal and to the terminal.
    fn say(&mut self, event: &str) {
        self.journal(event);
        self.print(&format!("{event}\r\n"));
    }

    fn say_size(&mut self) {
        let (cols, rows) = size();
        self.say(&format!("SIZE {cols}x{rows}"));
    }

    fn command(&mut self, line: &str) {
        self.commands += 1;
        self.journal(&format!("COMMAND {} {line}", self.commands));
        self.execute(line);
    }

    /// Writes each part on its own, then reports every byte that comes back.
    fn ask(&mut self, parts: &str) -> Option<()> {
        for part in parts.split_whitespace() {
            self.print(&String::from_utf8(unhex(part)?).ok()?);
            thread::sleep(ASK_GAP);
        }
        self.say("ASKED");
        let mut got = Vec::new();
        let mut wait = FIRST_REPLY;
        while let Ok(bytes) = self.input.recv_timeout(wait) {
            got.extend(bytes);
            wait = MORE_REPLIES;
        }
        let hex: String = got.iter().map(|b| format!("{b:02x}")).collect();
        self.say(&format!("GOT {hex}"));
        Some(())
    }

    fn execute(&mut self, line: &str) {
        let (name, arg) = line.split_once(' ').unwrap_or((line, ""));
        match name {
            "echo" => self.say(&format!("ACK {} {arg}", self.commands)),
            "size" => self.say_size(),
            "ask" => {
                if self.ask(arg).is_none() {
                    self.say(&format!("UNKNOWN {line}"));
                }
            }
            "when" => {
                let (file, command) = arg.split_once(' ').unwrap_or((arg, ""));
                self.say("WHEN");
                while !Path::new(file).exists() {
                    thread::sleep(Duration::from_millis(10));
                }
                self.execute(command);
            }
            // It keeps the terminal open, like a job that a shell started with `&`. It is this program
            // and not `sleep`, because macOS hides the environment of system programs from `ps`.
            "spawn" => {
                let mut child = Command::new(std::env::current_exe().unwrap());
                #[cfg(unix)]
                std::os::unix::process::CommandExt::process_group(&mut child, 0);
                match child.arg("--background").spawn() {
                    Ok(child) => self.say(&format!("SPAWNED pid={}", child.id())),
                    Err(e) => self.say(&format!("SPAWN FAILED {e}")),
                }
            }
            "stubborn" => {
                ignore_the_end();
                self.say("STUBBORN");
            }
            _ => self.say(&format!("UNKNOWN {line}")),
        }
    }
}

fn size() -> (u16, u16) {
    crossterm::terminal::size().unwrap_or((0, 0))
}

#[cfg(unix)]
fn ignore_the_end() {
    use nix::sys::signal::{SigHandler, Signal, signal};
    for s in [Signal::SIGHUP, Signal::SIGTERM] {
        // SAFETY: ignoring a signal installs no handler.
        unsafe { signal(s, SigHandler::SigIgn) }.expect("ignore the signal");
    }
}

/// For the 5 seconds that Windows gives.
#[cfg(windows)]
fn ignore_the_end() {
    drop(sw8_platform::Ending::watch().unwrap());
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// Splits keyboard input into lines. Escape sequences are dropped: a terminal can send focus or
/// mouse events.
#[derive(Default)]
struct Splitter {
    line: Vec<u8>,
    escape: Vec<u8>,
}

impl Splitter {
    fn push(&mut self, b: u8) -> Option<String> {
        match (self.escape.len(), b) {
            (_, 0x1b) => self.escape = vec![b],
            (1, b'[') => self.escape.push(b),
            (1, _) => self.escape.clear(),
            (2.., 0x40..=0x7e) => self.escape.clear(),
            (2.., _) => self.escape.push(b),
            (0, b'\r' | b'\n') => {
                let line = String::from_utf8_lossy(&std::mem::take(&mut self.line)).into_owned();
                return (!line.is_empty()).then_some(line);
            }
            (0, _) => self.line.push(b),
        }
        None
    }
}

fn main() {
    let args = Args::parse();
    if args.background {
        return thread::sleep(LIFETIME);
    }
    let journal =
        args.journal.map(|p| File::options().create(true).append(true).open(p).expect("open the journal"));
    let start = Instant::now();
    let (tx, input) = mpsc::channel();
    let mut agent = Agent { input, journal, commands: 0 };

    crossterm::terminal::enable_raw_mode().expect("the fake agent needs a terminal");

    let reader = tx.clone(); // `tx` stays here, so the channel stays open after the input ends.
    thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = io::stdin().lock().read(&mut buf) {
            let _ = reader.send(buf[..n].to_vec());
        }
    });

    agent.say(&format!("READY pid={}", std::process::id()));
    if let Some(line) = &args.run {
        agent.command(line);
    }
    let mut splitter = Splitter::default();
    let tick = Duration::from_millis(args.tick_ms);
    let (mut next_tick, mut ticks) = (start + tick, 0u64);
    let mut known = size();
    while start.elapsed() < LIFETIME {
        // Short waits, because a new size does not wake the channel.
        let wait = next_tick.saturating_duration_since(Instant::now()).min(Duration::from_millis(50));
        let bytes = agent.input.recv_timeout(wait).unwrap_or_default();
        for line in bytes.iter().filter_map(|b| splitter.push(*b)) {
            agent.command(&line);
        }
        if known != size() {
            known = size();
            agent.say_size();
        }
        if Instant::now() >= next_tick {
            ticks += 1;
            agent.say(&format!("TICK {ticks}"));
            next_tick = Instant::now() + tick;
        }
    }
    agent.say("TIMEOUT");
    let _ = crossterm::terminal::disable_raw_mode();
    std::process::exit(99);
}
