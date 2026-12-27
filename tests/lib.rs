//! Shared helpers for the end-to-end tests.

mod instance;
mod outer;
mod wire;

pub use instance::{Instance, sw8shop};
pub use wire::Wire;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc::{Receiver, RecvTimeoutError, channel},
    },
    thread,
    time::{Duration, Instant},
};
use sw8_platform::Private;
use sw8_protocol::Size;

/// Long, because a build beside the tests can make a PTY several times slower.
const DEADLINE: Duration = Duration::from_secs(30);

/// Waits until `check` gives a value. Panics with `what` at the deadline.
pub fn wait_for<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + DEADLINE;
    loop {
        if let Some(v) = check() {
            return v;
        }
        assert!(Instant::now() < end, "timeout: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// A program in a PTY that the test owns: the fake agent, or a `sw8shop attach` client.
/// Drop kills the program.
pub struct Pty {
    pub child: Box<dyn Child + Send + Sync>,
    master: Box<dyn MasterPty + Send>,
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    output: Receiver<Vec<u8>>,
    /// Everything that the program printed until now.
    pub seen: Vec<u8>,
    /// `expect` continues here.
    position: usize,
}

impl Pty {
    /// A PTY that only records. It answers no queries, but the console of Windows asks for the cursor itself
    /// before it starts the program.
    pub fn spawn(program: &Path, args: &[&str], env: &[(&str, &str)], size: Size) -> Pty {
        if cfg!(windows) {
            return Pty::window(program, args, env, size);
        }
        Pty::start(program, args, env, size, |_| Vec::new())
    }

    /// A PTY that answers queries, like the window of a user.
    pub fn window(program: &Path, args: &[&str], env: &[(&str, &str)], size: Size) -> Pty {
        let mut outer = outer::Outer::default();
        Pty::start(program, args, env, size, move |output| outer.answers(output))
    }

    fn start(
        program: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        size: Size,
        mut answers: impl FnMut(&[u8]) -> Vec<u8> + Send + 'static,
    ) -> Pty {
        let pty = native_pty_system().openpty(pty_size(size)).expect("open a PTY");
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let child = pty.slave.spawn_command(cmd).expect("spawn in the PTY");
        let mut reader = pty.master.try_clone_reader().unwrap();
        let input = Arc::new(Mutex::new(pty.master.take_writer().unwrap()));
        let (tx, output) = channel();
        let answer_to = input.clone();
        thread::spawn(move || {
            let mut buf = [0; 65536];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                let answer = answers(&buf[..n]);
                if !answer.is_empty() {
                    // Fails only when the program has ended.
                    let _ = answer_to.lock().unwrap().write_all(&answer);
                }
                if tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Pty { child, master: pty.master, input, output, seen: Vec::new(), position: 0 }
    }

    pub fn send(&mut self, bytes: &str) {
        self.input.lock().unwrap().write_all(bytes.as_bytes()).expect("type");
    }

    pub fn resize(&self, size: Size) {
        self.master.resize(pty_size(size)).expect("resize the PTY");
    }

    /// Waits for `needle` after the previous match. Returns the text after it, up to the next
    /// control character, which must also have arrived.
    pub fn expect(&mut self, needle: &str) -> String {
        let end = Instant::now() + DEADLINE;
        loop {
            let new = &self.seen[self.position..];
            if let Some(at) = new.windows(needle.len()).position(|w| w == needle.as_bytes()) {
                let rest = &new[at + needle.len()..];
                if let Some(len) = rest.iter().position(|b| *b < 0x20) {
                    let text = String::from_utf8_lossy(&rest[..len]).into_owned();
                    self.position += at + needle.len() + len;
                    return text;
                }
            }
            match self.output.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(bytes) => self.seen.extend(bytes),
                Err(e) => {
                    let why = if e == RecvTimeoutError::Timeout { "timeout" } else { "the program ended" };
                    let tail = &self.seen[self.seen.len().saturating_sub(2000)..];
                    panic!("{why}: no {needle:?}. Last output: {:?}", String::from_utf8_lossy(tail));
                }
            }
        }
    }

    pub fn wait_exit(&mut self) -> u32 {
        wait_for("the program in the PTY ends", || self.child.try_wait().unwrap()).exit_code()
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pty_size(s: Size) -> PtySize {
    PtySize { rows: s.rows, cols: s.cols, pixel_width: 0, pixel_height: 0 }
}

/// A fresh short folder, removed at the end. On macOS it is in `/tmp` because of the socket path limit.
pub struct TempDir(pub PathBuf);

impl TempDir {
    #[allow(clippy::new_without_default)]
    pub fn new() -> TempDir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        // A fixed width: `processes` searches for this name, and `-1` would also find `-10`.
        let base = if cfg!(windows) { std::env::temp_dir() } else { "/tmp".into() };
        let dir = base.join(format!("sw8-{}-{n:03}", std::process::id()));
        std::fs::DirBuilder::new().private().create(&dir).expect("create a fresh folder");
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The fake agent's journal: evidence that did not pass through sw8shop.
pub struct Journal(pub PathBuf);

impl Journal {
    /// Events without their time. A last line without a line end is still being written.
    pub fn events(&self) -> Vec<String> {
        let text = std::fs::read_to_string(&self.0).unwrap_or_default();
        let complete = text.rfind('\n').map_or("", |end| &text[..end]);
        complete.lines().map(|l| l.split_once(' ').expect("journal line").1.to_owned()).collect()
    }

    pub fn with_prefix(&self, prefix: &str) -> Vec<String> {
        self.events().iter().filter_map(|e| e.strip_prefix(prefix).map(str::to_owned)).collect()
    }

    pub fn last_tick(&self) -> u64 {
        self.with_prefix("TICK ").last().map_or(0, |n| n.parse().unwrap())
    }
}

/// True while the process exists and is not a zombie.
pub fn alive(pid: u32) -> bool {
    sw8_platform::processes().unwrap().iter().any(|p| p.pid == pid)
}

/// Ends a process at once. It can be gone already.
pub fn kill(pid: u32) {
    let pid = pid.to_string();
    let _ = match cfg!(windows) {
        true => std::process::Command::new("taskkill").args(["/F", "/PID", &pid]).output(),
        false => std::process::Command::new("/bin/kill").args(["-KILL", &pid]).output(),
    };
}

/// `name` as `kill` takes it, for example `-STOP`.
#[cfg(unix)]
pub fn signal(name: &str, pid: u32) {
    let sent = std::process::Command::new("/bin/kill").args([name, &pid.to_string()]).status();
    assert!(sent.unwrap().success());
}

/// The error code of a command that failed with `--json`.
pub fn code(out: &std::process::Output) -> String {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let error: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    error["error"]["code"].as_str().unwrap().to_owned()
}

/// Kills a process that the test learned about, also when the test fails.
pub struct KillOnDrop(pub u32);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        kill(self.0);
    }
}
