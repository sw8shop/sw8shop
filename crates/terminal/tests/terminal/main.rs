//! Terminals with real programs. This test is the daemon.

#[path = "../common/mod.rs"]
mod common;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use common::{SIZE, until};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc::{self, Receiver},
    },
    time::Duration,
};
use sw8_protocol::{Exit, ProgramStatus, client::Rejection};
use sw8_terminal::{Order, Output, Spawn, Terminal};
#[cfg(unix)]
use unix::{alive, environment};
#[cfg(windows)]
use windows::{alive, environment};

fn folder() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("sw8-t{}-{n}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    dir
}

fn spec(dir: &Path, argv: &[&str]) -> Spawn {
    Spawn {
        argv: argv.iter().map(|s| s.to_string()).collect(),
        env: environment(),
        cwd: dir.into(),
        size: SIZE,
    }
}

/// A program in a terminal, in its own folder.
struct Test {
    terminal: Option<Terminal>,
    outputs: Receiver<Output>,
    /// All `Bytes` so far.
    bytes: Vec<u8>,
    status: Option<ProgramStatus>,
    dir: PathBuf,
    pid: i32,
    ids: u64,
}

impl Test {
    fn run(argv: &[&str]) -> Test {
        Test::start(spec(&folder(), argv))
    }
    fn start(spec: Spawn) -> Test {
        let dir = spec.cwd.clone();
        let (tx, outputs) = mpsc::channel();
        let terminal = sw8_terminal::spawn(spec, move |o| {
            let _ = tx.send(o);
        })
        .unwrap();
        let pid = terminal.child_pid as i32;
        Test { terminal: Some(terminal), outputs, bytes: vec![], status: None, dir, pid, ids: 0 }
    }
    fn order(&self, order: Order) {
        self.terminal.as_ref().unwrap().order(order);
    }
    fn input(&self, data: &[u8]) {
        self.order(Order::Input(data.to_vec()));
    }
    fn next(&mut self) -> Output {
        let output = self.outputs.recv_timeout(Duration::from_secs(30));
        let output = output.unwrap_or_else(|e| panic!("{e}, output: {}", self.text()));
        match &output {
            Output::Bytes(data) => self.bytes.extend(data),
            Output::Status(status) => self.status = status.clone(),
            _ => {}
        }
        output
    }
    /// The next output that is not `Bytes`.
    fn message(&mut self) -> Output {
        loop {
            match self.next() {
                Output::Bytes(_) => {}
                output => return output,
            }
        }
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
    fn expect(&mut self, text: &str) {
        while !self.text().contains(text) {
            self.next();
        }
    }
    fn exit(&mut self) -> Exit {
        loop {
            if let Output::Exited(exit) = self.next() {
                return exit;
            }
        }
    }
    fn snapshot(&mut self) -> Vec<u8> {
        self.order(Order::Snapshot);
        loop {
            if let Output::Snapshot(paint) = self.next() {
                return paint;
            }
        }
    }
    fn submit(&mut self, text: &str) -> Option<Rejection> {
        self.ids += 1;
        self.order(Order::Submit { id: self.ids, text: text.into(), unless: vec![] });
        match self.message() {
            Output::Submitted { id, refused } if id == self.ids => refused,
            output => panic!("not the answer: {output:?}"),
        }
    }
    fn title(&mut self) -> Option<String> {
        self.ids += 1;
        self.order(Order::Ping(self.ids));
        // The first message since the last question: nothing tells a title by itself.
        match self.message() {
            Output::Pong { id, title } if id == self.ids => title,
            output => panic!("not the answer: {output:?}"),
        }
    }
    /// The child is reaped after the drop.
    fn drop_terminal(&mut self) {
        self.terminal = None;
        until("the child to be reaped", || !alive(self.pid));
    }
}

impl Drop for Test {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The command line of a test that is the program of another one.
fn own_program(name: &str) -> String {
    format!("{} {name} --exact --ignored --nocapture", std::env::current_exe().unwrap().display())
}

#[test]
#[ignore = "the program of the test below"]
fn wait_for_the_parent() {
    let parent = sw8_platform::Parent::now().unwrap();
    println!("ready");
    parent.wait();
    std::fs::write("alone", "").unwrap();
}

#[test]
fn a_program_sees_the_end_of_its_parent() {
    let own = own_program("wait_for_the_parent");
    let mut t = match cfg!(windows) {
        true => Test::run(&["cmd", "/c", &format!("start /b {own} & ping -n 4 127.0.0.1 >nul")]),
        false => Test::run(&["/bin/sh", "-c", &format!("trap '' HUP; {own} & sleep 3")]),
    };
    t.expect("ready");
    assert!(!t.dir.join("alone").exists());
    t.exit();
    until("it sees the end", || t.dir.join("alone").exists());
}
