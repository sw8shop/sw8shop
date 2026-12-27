//! Terminals and attached clients, through the real executable and real programs.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use sw8_protocol::{
    Exit, Size, TerminalId,
    client::{
        Action, AttachMode, ErrorCode, Event, Hello, MOST_SUBMITTED, Rejection, Reply, Request, Terminal,
    },
    frame::Kind,
};
use sw8_tests::{Instance, Wire, alive, code, wait_for};

const SIZE: Size = Size { cols: 80, rows: 24 };
/// Answers each line once and does not echo, so each input is visible exactly once.
const ANSWER: &str = "stty -echo; echo ready; while read l; do echo \"got:$l:\"; done";

struct Sw8(Instance);

impl std::ops::Deref for Sw8 {
    type Target = Instance;
    fn deref(&self) -> &Instance {
        &self.0
    }
}

impl Sw8 {
    fn new() -> Sw8 {
        let sw8 = Sw8(Instance::new());
        let started = sw8
            .command(&["project", "ls"])
            .env("HERDR_PANE_ID", "secret")
            .env("CLAUDE_CODE_SESSION", "secret")
            .env("CLAUDECODE", "1")
            .env("KEPT", "yes")
            .output()
            .unwrap();
        assert!(started.status.success(), "{started:?}");
        sw8.ok(&["project", "create", "p", "--path", sw8.home().0.join("p").to_str().unwrap()]);
        sw8.ok(&["project", "on", "p"]);
        sw8
    }

    fn sh(&self, script: &str) -> Terminal {
        self.json(&["terminal", "start", "--project", "p", "--", "/bin/sh", "-c", script])
    }

    fn request(&self, request: &Request) -> (Wire, Reply) {
        let mut wire = Wire::connect(&self.home().daemon_socket());
        wire.send(&Hello::default());
        let _: Reply = wire.message();
        wire.send(request);
        let reply = wire.message();
        (wire, reply)
    }

    fn attach(&self, id: TerminalId, mode: AttachMode, size: Size) -> (Wire, Terminal) {
        let (mut wire, reply) = self.request(&Request::Attach { terminal: id, mode, size });
        let Reply::Attached(terminal) = reply else { panic!("{reply:?}") };
        assert_eq!(wire.frame().unwrap().kind, Kind::Snapshot, "the first frame");
        (wire, terminal)
    }

    /// Waits until the list shows this. A disconnect takes a moment to arrive.
    fn clients(&self, controlled: bool, observers: u32) {
        wait_for("the clients in `ls`", || {
            let t = self.terminal();
            ((t.controlled, t.observers) == (controlled, observers)).then_some(())
        });
    }
}

fn event(wire: &mut Wire, wanted: Event) {
    wire.until(&format!("{wanted:?}"), |_, f| (f.parse().ok().as_ref() == Some(&wanted)).then_some(()));
}

#[test]
fn the_child_has_a_clean_environment_and_the_project_folder() {
    let sw8 = Sw8::new();
    let t = sw8.sh("env > env; pwd -P > pwd; mv env done; exec cat");
    let folder = sw8.home().0.join("p").canonicalize().unwrap();
    let env = wait_for("the environment", || std::fs::read_to_string(folder.join("done")).ok());
    let pwd = std::fs::read_to_string(folder.join("pwd")).unwrap();
    assert_eq!(pwd.trim(), folder.to_str().unwrap());
    for line in env.lines() {
        let hidden = ["HERDR_", "HC_", "CLAUDE", "CODEX_", "TMUX"].iter().any(|p| line.starts_with(p));
        assert!(!hidden, "{line}");
    }
    let id = format!("SW8SHOP_TERMINAL={}", t.id);
    for line in ["KEPT=yes", "TERM=xterm-256color", "COLORTERM=truecolor", "TERM_PROGRAM=sw8shop", &id] {
        assert!(env.lines().any(|l| l == line), "{line} is missing in {env}");
    }
}

#[test]
fn a_failed_start_leaves_nothing() {
    let sw8 = Sw8::new();
    let start = |project: &str, program: &str| {
        code(&sw8.run(&["--json", "terminal", "start", "--project", project, "--", program]))
    };
    assert_eq!(start("p", "/nonexistent/program"), "spawn_failed");
    assert_eq!(start("other", "/bin/cat"), "not_found");
    assert_eq!(start("p", ""), "invalid_request");
    assert_eq!(
        sw8.run(&["terminal", "start", "--project", "p", "--size", "0x5", "--", "cat"]).status.code(),
        Some(2)
    );
    assert_eq!(sw8.terminals(), []);
}

#[test]
fn kill_ends_the_terminal() {
    let sw8 = Sw8::new();
    let (a, b) = (sw8.sh(ANSWER), sw8.sh(ANSWER));
    assert_eq!(code(&sw8.run(&["--json", "terminal", "kill", ""])), "not_found", "an empty id fits nothing");
    assert_eq!(code(&sw8.run(&["--json", "terminal", "kill", "nothing"])), "not_found");
    sw8.ok(&["terminal", "kill", &a.id.to_string()[..13]]);
    assert!(!alive(a.child_pid));
    assert_eq!(sw8.terminals(), [b]);
}

#[test]
fn one_connection_controls() {
    let sw8 = Sw8::new();
    let id = sw8.sh(ANSWER).id;
    let (mut a, attached) = sw8.attach(id, AttachMode::Control, SIZE);
    assert!(attached.controlled && attached.observers == 0);
    a.input("one\n");
    a.see("got:one:");

    // A refused attach does not end the connection.
    let control = Request::Attach { terminal: id, mode: AttachMode::Control, size: SIZE };
    let (mut b, refused) = sw8.request(&control);
    assert!(matches!(refused, Reply::Error(e) if e.code == ErrorCode::Controlled));
    b.send(&Request::Attach { terminal: id, mode: AttachMode::Take, size: SIZE });
    assert!(matches!(b.message(), Reply::Attached(t) if t.controlled && t.observers == 1));

    event(&mut a, Event::ControlLost);
    a.input("lost\n");
    event(&mut a, Event::Rejected { reason: Rejection::NotController, repaint: false });
    a.send(&Action::Resize { size: Size { cols: 33, rows: 11 } });
    event(&mut a, Event::Rejected { reason: Rejection::NotController, repaint: false });
    b.input("two\n");
    a.see("got:two:");
    b.see("got:two:");
    for wire in [&a, &b] {
        assert!(!String::from_utf8_lossy(&wire.screen).contains("got:lost:"));
    }
    assert_eq!(sw8.terminal().size, SIZE);

    // The end of the connection frees control. The old controller does not get it back.
    drop(b);
    sw8.clients(false, 1);
    a.input("still\n");
    event(&mut a, Event::Rejected { reason: Rejection::NotController, repaint: false });
    sw8.attach(id, AttachMode::Control, SIZE);
}

fn submit(wire: &mut Wire, seq: u64, text: &str) {
    wire.send(&Action::Submit { seq, text: text.into() });
}

#[test]
fn a_submission_has_one_answer() {
    let sw8 = Sw8::new();
    let id = sw8.sh(ANSWER).id;
    let (mut a, _) = sw8.attach(id, AttachMode::Control, SIZE);
    // The client chooses the ids. The daemon does not compare them.
    for (seq, text) in [(7, "one"), (7, "two"), (u64::MAX, "üç 🦆")] {
        submit(&mut a, seq, &format!("{text}\n"));
        event(&mut a, Event::Submitted { seq, refused: None });
        a.see(&format!("got:{text}:"));
    }

    let (mut b, _) = sw8.attach(id, AttachMode::Take, SIZE);
    submit(&mut a, 8, "lost\n");
    a.input("lost\n");
    // One answer for the submission and the usual one for the input.
    let mut answers = vec![];
    a.until("both answers", |_, f| {
        answers.extend(f.parse::<Event>().ok().filter(|e| !matches!(e, Event::Status { .. })));
        (answers.len() == 3).then_some(())
    });
    let refused = Rejection::NotController;
    let rejected = Event::Rejected { reason: refused, repaint: false };
    assert_eq!(answers, [Event::ControlLost, Event::Submitted { seq: 8, refused: Some(refused) }, rejected]);
    submit(&mut b, 1, "three\n");
    b.see("got:three:");
    assert!(!String::from_utf8_lossy(&b.screen).contains("lost"));
}

/// Accepted means that the text is in the bounded queue of the terminal.
#[test]
fn the_limits_of_a_submission() {
    let sw8 = Sw8::new();
    let count = "stty raw -echo; echo ready; until [ -e go ]; do sleep 0.05; done; \
                 head -c 4194304 | tr -d x | wc -c; echo counted; head -c 1; exec sleep 60";
    let id = sw8.sh(count).id;
    let (mut wire, _) = sw8.attach(id, AttachMode::Control, SIZE);
    wire.see("ready");

    // The limit counts bytes and not characters.
    for text in ["x".repeat(MOST_SUBMITTED + 1), "ü".repeat(MOST_SUBMITTED / 2 + 1)] {
        submit(&mut wire, 1, &text);
        event(&mut wire, Event::Submitted { seq: 1, refused: Some(Rejection::TooLarge) });
    }
    // The terminal keeps 4 MiB, the largest submission, for a program that does not read, and refuses the rest.
    submit(&mut wire, 2, &"x".repeat(MOST_SUBMITTED));
    event(&mut wire, Event::Submitted { seq: 2, refused: None });
    submit(&mut wire, 3, "Q");
    event(&mut wire, Event::Submitted { seq: 3, refused: Some(Rejection::NotReading) });
    std::fs::write(sw8.home().0.join("p/go"), "").unwrap();
    wire.see("counted");
    submit(&mut wire, 4, "z");
    event(&mut wire, Event::Submitted { seq: 4, refused: None });
    wire.see("z");
    assert!(!String::from_utf8_lossy(&wire.screen).contains('Q'));
}

#[test]
fn only_a_controller_changes_the_size_and_it_stays() {
    let sw8 = Sw8::new();
    let id = sw8.sh("while read l; do stty size; done").id;
    let size = |cols, rows| Size { cols, rows };
    let (mut watcher, attached) = sw8.attach(id, AttachMode::Observe, size(20, 5));
    assert_eq!(attached.size, SIZE);

    let (mut a, attached) = sw8.attach(id, AttachMode::Control, size(100, 30));
    assert_eq!(attached.size, size(100, 30), "`Attached` already has the new size");
    event(&mut watcher, Event::Resized { size: size(100, 30) });
    assert_eq!(watcher.frame().unwrap().kind, Kind::Resync);
    a.input("\n");
    a.see("30 100");

    a.send(&Action::Resize { size: size(90, 20) });
    event(&mut watcher, Event::Resized { size: size(90, 20) });
    a.send(&Action::Resize { size: size(0, 0) });
    drop(a);
    sw8.clients(false, 1);
    assert_eq!(sw8.terminal().size, size(90, 20));
}

#[test]
fn a_new_client_does_not_repaint_the_others() {
    let sw8 = Sw8::new();
    let id = sw8.sh(ANSWER).id;
    let (mut a, _) = sw8.attach(id, AttachMode::Control, SIZE);
    let (mut b, _) = sw8.attach(id, AttachMode::Observe, SIZE);
    a.input("x\n");
    b.see("got:x:");
    a.until("the output", |w, f| {
        assert_eq!(f.kind, Kind::Bytes);
        String::from_utf8_lossy(&w.screen).contains("got:x:").then_some(())
    });
}

#[test]
fn a_slow_client_stops_nobody_and_gets_a_resync() {
    let sw8 = Sw8::new();
    let script = "stty -echo; read l; i=0; while [ $i -lt 12 ]; do head -c 1000000 /dev/zero | tr '\\0' x; \
                  i=$((i+1)); done; echo END; read l; echo \"got:$l:\"; read l";
    let id = sw8.sh(script).id;
    let (mut slow, _) = sw8.attach(id, AttachMode::Observe, SIZE);
    let (mut fast, _) = sw8.attach(id, AttachMode::Control, SIZE);
    fast.input("go\n");
    // `see` would search all 12 MB again at each frame.
    fast.until("END", |w, _| {
        let end = &w.screen[w.screen.len().saturating_sub(5000)..];
        String::from_utf8_lossy(end).contains("END").then_some(())
    });
    fast.input("more\n");
    fast.see("got:more:");

    // 12 MB do not fit in the queue and the socket, so something was dropped.
    slow.until("a resync", |_, f| (f.kind == Kind::Resync).then_some(()));
    let received = slow.screen.len();
    assert!(received < 4_000_000, "{received}");
    fast.input("bye\n");
    event(&mut slow, Event::Exited { exit: Exit { code: Some(0), signal: None } });
    slow.closed();
}

#[test]
fn the_last_output_comes_before_the_exit() {
    let sw8 = Sw8::new();
    let id = sw8.sh("read l; echo last words; exit 5").id;
    let (mut a, _) = sw8.attach(id, AttachMode::Control, SIZE);
    a.input("\n");
    event(&mut a, Event::Exited { exit: Exit { code: Some(5), signal: None } });
    assert!(String::from_utf8_lossy(&a.screen).contains("last words"));
    a.closed();
    let (_, reply) = sw8.request(&Request::Attach { terminal: id, mode: AttachMode::Observe, size: SIZE });
    assert!(matches!(reply, Reply::Error(e) if e.code == ErrorCode::NotFound));
}
