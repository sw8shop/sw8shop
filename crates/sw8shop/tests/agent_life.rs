//! The life of an agent with a fake addon: no login, no network and no real CLI. `robot` is a package
//! like any other, so this is also the test of the contract.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use std::{
    path::PathBuf,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
use sw8_protocol::{
    Size,
    client::{
        Action, AddonPackage, Agent, AgentState, Answer, AttachMode, ErrorCode, Event, Hello, HelloFrom,
        Project, ProjectState, Rejection, Reply, Request, Terminal, Tone,
    },
    frame::Kind,
};
use sw8_tests::{Instance, Wire, alive, signal, wait_for};

const ROBOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/robot");

struct Sw8(Instance);

impl std::ops::Deref for Sw8 {
    type Target = Instance;
    fn deref(&self) -> &Instance {
        &self.0
    }
}

impl Sw8 {
    /// The project `p` with one agent `x`. It is off, so each test chooses how `x` starts first.
    fn new() -> Sw8 {
        let sw8 = Sw8(Instance::new());
        sw8.ok(&["project", "ls"]);
        sw8.ok(&["addon", "install", "--yes", ROBOT]);
        sw8.add_project("p");
        sw8.ok(&["project", "off", "p"]);
        sw8.ok(&["agent", "add", "x", "--project", "p", "--provider", "robot"]);
        sw8
    }

    /// It starts `x` by itself.
    fn on(&self) {
        self.ok(&["project", "on", "p"]);
    }

    fn add_project(&self, name: &str) {
        let folder = self.home().0.join(name);
        std::fs::create_dir(&folder).unwrap();
        self.ok(&["project", "create", name, "--path", folder.to_str().unwrap()]);
        self.ok(&["project", "on", name]);
        self.ok(&["addon", "enable", "robot", "--project", name]);
    }

    fn project(&self) -> PathBuf {
        self.home().0.join("p")
    }

    /// Changes how the next robot starts.
    fn mode(&self, mode: &str) {
        std::fs::write(self.project().join("mode"), mode).unwrap();
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.project().join(name)).unwrap_or_default()
    }

    fn starts(&self) -> Vec<String> {
        self.file("starts").lines().map(str::to_owned).collect()
    }

    /// What the adapter got last.
    fn asked(&self) -> serde_json::Value {
        serde_json::from_str(self.file("asks").lines().last().unwrap()).unwrap()
    }

    fn agent(&self) -> Agent {
        self.json::<Vec<Agent>>(&["agent", "ls"]).remove(0)
    }

    /// The start of the project, or the running one.
    fn start_x(&self) -> Terminal {
        self.on();
        let started: Agent = self.json(&["agent", "start", "x"]);
        self.terminals().into_iter().find(|t| Some(t.id) == started.terminal).expect("its terminal")
    }

    /// An agent runs while its project is on.
    fn stop_x(&self) {
        self.ok(&["project", "off", "p"]);
        assert_eq!((self.agent().state, self.agent().terminal), (AgentState::Stopped, None));
    }

    /// The error code and the message.
    fn fails(&self, args: &[&str]) -> (String, String) {
        error(&self.run(&[&["--json"], args].concat()))
    }

    fn attach(&self, t: &Terminal) -> Wire {
        let mut wire = Wire::connect(&self.home().daemon_socket());
        wire.send(&Hello::default());
        let _: Reply = wire.message();
        let size = Size { cols: 80, rows: 24 };
        wire.send(&Request::Attach { terminal: t.id, mode: AttachMode::Take, size });
        let reply: Reply = wire.message();
        assert!(matches!(reply, Reply::Attached(_)), "{reply:?}");
        wire
    }

    /// One complete turn.
    fn turn(&self, t: &Terminal, line: &str, answer: &str) {
        let mut wire = self.attach(t);
        wire.input(&format!("{line}\r"));
        wire.see(answer);
        self.status("done");
    }

    fn status(&self, state: &str) {
        wait_for(state, || self.terminal().status.filter(|s| s.state == state).map(drop));
    }
}

fn error(out: &Output) -> (String, String) {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let error: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    let text = |key: &str| error["error"][key].as_str().unwrap().to_owned();
    (text("code"), text("message"))
}

fn rejected(wire: &mut Wire) {
    rejected_as(wire, Rejection::Unconfirmed);
}

fn rejected_as(wire: &mut Wire, reason: Rejection) {
    let is = |e| matches!(e, Event::Rejected { reason: r, .. } if r == reason);
    wire.until("Rejected", |_, f| f.parse().is_ok_and(is).then_some(()));
}

#[test]
fn it_remembers_after_a_stop() {
    let sw8 = Sw8::new();
    let first = sw8.start_x();
    let id = sw8.agent().native_session.unwrap();
    assert_eq!(sw8.asked()["session"], serde_json::Value::Null);
    assert_eq!((sw8.agent().state, sw8.agent().terminal), (AgentState::Running, Some(first.id)));
    sw8.turn(&first, "remember pelican", "OK");
    sw8.stop_x();
    assert!(!alive(first.child_pid));
    assert_eq!(sw8.terminals(), []);
    sw8.stop_x();

    // A daemon that was not there before wakes the same conversation.
    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    let second = sw8.start_x();
    assert_ne!(second.id, first.id);
    sw8.turn(&second, "recall", "WORD=pelican");
    assert_eq!(sw8.agent().native_session.as_deref(), Some(&id[..]));
    assert_eq!(sw8.starts(), [format!("new {id}"), format!("resume {id}")]);
    sw8.stop_x();
}

#[test]
fn starts_at_the_same_time_share_one_process() {
    let sw8 = Sw8::new();
    sw8.on();
    let starts: Vec<_> = (0..10)
        .map(|_| sw8.command(&["agent", "start", "x", "--json"]).stdout(Stdio::piped()).spawn().unwrap())
        .collect();
    let got: Vec<Agent> = starts
        .into_iter()
        .map(|w| serde_json::from_slice(&w.wait_with_output().unwrap().stdout).unwrap())
        .collect();
    assert!(got.iter().all(|a| a.terminal.is_some() && a.terminal == got[0].terminal));
    assert_eq!(sw8.starts().len(), 1);
    assert_eq!(sw8.terminals().len(), 1);
}

#[test]
fn an_unconfirmed_conversation_is_read_only_until_a_late_event() {
    let sw8 = Sw8::new();
    sw8.mode("late-event");
    sw8.on();
    let start = sw8.command(&["--json", "agent", "start", "x"]).stderr(Stdio::piped()).spawn().unwrap();
    let t = wait_for("the terminal", || sw8.terminals().pop());
    let mut wire = sw8.attach(&t);
    wire.input("remember crow\r");
    rejected(&mut wire);
    assert_eq!(sw8.agent().state, AgentState::Starting);
    let (code, message) = error(&start.wait_with_output().unwrap());
    assert_eq!(code, "unconfirmed");
    assert!(message.starts_with("x is still starting") && message.contains("not reported"), "{message}");
    assert_eq!(sw8.fails(&["agent", "prompt", "x", "lost"]).0, "not_ready");
    // Its idle prompt does not end a wait: the agent cannot take a message yet.
    assert_eq!(sw8.fails(&["agent", "wait", "x", "--timeout", "1"]).0, "timeout");

    std::fs::write(sw8.project().join("event-now"), "").unwrap();
    let waited: Agent = sw8.json(&["agent", "wait", "x"]);
    assert_eq!(waited.state, AgentState::Running);
    assert_eq!(sw8.start_x().id, t.id);
    wire.input("remember crow\r");
    wire.see("OK");
}

#[test]
fn another_conversation_is_never_accepted() {
    let sw8 = Sw8::new();
    sw8.turn(&sw8.start_x(), "remember owl", "OK");
    sw8.stop_x();
    let id = sw8.agent().native_session;
    sw8.mode("wrong-id");
    sw8.on();
    let (code, message) = sw8.fails(&["agent", "start", "x"]);
    assert_eq!(code, "unconfirmed");
    assert!(message.contains("it opened the conversation"), "{message}");
    assert_eq!((sw8.agent().state, sw8.agent().native_session), (AgentState::Starting, id));
}

/// An event of the last launch has the same id, but after the new launch began.
#[test]
fn a_stale_event_unlocks_nothing() {
    let sw8 = Sw8::new();
    let first = sw8.start_x();
    let stale = std::fs::read(sw8.home().agent_events(first.id)).unwrap();
    sw8.turn(&first, "remember stork", "OK");
    sw8.stop_x();

    sw8.mode("no-event");
    sw8.on();
    let start = sw8.command(&["--json", "agent", "start", "x"]).stderr(Stdio::piped()).spawn().unwrap();
    let second = wait_for("the terminal", || sw8.terminals().pop());
    // Right after the start of the new one.
    wait_for("a late hook finds no file", || (!sw8.home().launch(first.id).exists()).then_some(()));
    assert_eq!(error(&start.wait_with_output().unwrap()).0, "unconfirmed");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!((sw8.agent().state, sw8.agent().terminal), (AgentState::Starting, Some(second.id)));
    let mut wire = sw8.attach(&second);
    wire.input("x");
    rejected(&mut wire);

    // The same bytes in the file of this launch do count, so the test tests the right thing.
    std::fs::write(sw8.home().agent_events(second.id), &stale).unwrap();
    wait_for("the right file", || (sw8.agent().state == AgentState::Running).then_some(()));
}

#[test]
fn a_lost_conversation_is_an_error_and_never_a_new_one() {
    let sw8 = Sw8::new();
    sw8.turn(&sw8.start_x(), "remember ibis", "OK");
    sw8.stop_x();
    std::fs::remove_dir_all(sw8.project().join(".sw8shop/data/robot")).unwrap();
    sw8.on();
    for _ in 0..2 {
        assert_eq!(sw8.fails(&["agent", "start", "x"]).0, "conversation_failed");
        wait_for("stopped", || (sw8.agent().state == AgentState::Stopped).then_some(()));
    }
    assert_eq!(sw8.starts().len(), 1);
}

#[test]
fn a_conversation_changed_inside_the_cli_is_followed() {
    let sw8 = Sw8::new();
    let t = sw8.start_x();
    let old = sw8.agent().native_session.unwrap();
    sw8.turn(&t, "remember gull", "OK");
    sw8.turn(&t, "clear", "CLEARED");
    sw8.turn(&t, "remember tern", "OK");
    // The screen already had an OK, so only this answer says that the word is written.
    sw8.turn(&t, "recall", "WORD=tern");
    // A crash of the daemon hangs up its CLI. The next daemon opens the conversation that the CLI had.
    sw8.crash();
    wait_for("the CLI ends with the daemon", || (!alive(t.child_pid)).then_some(()));
    sw8.ok(&["project", "ls"]);
    let t = sw8.start_x();
    assert_ne!(sw8.agent().native_session.unwrap(), old);
    sw8.turn(&t, "recall", "WORD=tern");
}

#[test]
fn a_daemon_crash_at_any_time_of_a_start_leaves_one_process() {
    let sw8 = Sw8::new();
    for delay in [0, 10, 20, 40, 60, 80, 100, 150, 250] {
        sw8.on();
        let mut start = sw8
            .command(&["agent", "start", "x"])
            .stderr(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(delay));
        sw8.crash();
        start.wait().unwrap();
        sw8.ok(&["project", "ls"]);
        sw8.start_x();
        let data = sw8.project().canonicalize().unwrap().join(".sw8shop/data/robot");
        let (cli, data) = ("bin/robot ", data.to_str().unwrap().to_owned());
        // The CLI of the crashed daemon ends with its terminal.
        wait_for(&format!("one CLI after {delay} ms"), || {
            let ps = Command::new("/bin/ps").args(["-axww", "-o", "command="]).output().unwrap();
            let lines = String::from_utf8_lossy(&ps.stdout).into_owned();
            let fakes = lines.lines().filter(|line| line.contains(cli) && line.contains(&data)).count();
            (fakes == 1).then_some(())
        });
        assert_eq!(sw8.terminals().len(), 1, "after {delay} ms");
        sw8.stop_x();
    }
}

/// A submission passes the same checks as a key, and its refusal is its only answer.
#[test]
fn a_submission_to_an_agent_is_checked() {
    fn submit(wire: &mut Wire, seq: u64, text: &str) {
        wire.send(&Action::Submit { seq, text: text.into() });
    }
    /// The next answer to any input.
    fn answer(wire: &mut Wire) -> Event {
        wire.until("an answer", |_, f| {
            f.parse().ok().filter(|e| matches!(e, Event::Submitted { .. } | Event::Rejected { .. }))
        })
    }
    let sw8 = Sw8::new();
    // It ends only by SIGKILL, so it stops for a while.
    sw8.mode("stubborn");
    let t = sw8.start_x();
    let mut wire = sw8.attach(&t);
    submit(&mut wire, 1, "remember ibis\r");
    assert_eq!(answer(&mut wire), Event::Submitted { seq: 1, refused: None });
    wire.see("OK");
    sw8.status("done");

    let db = rusqlite::Connection::open(sw8.home().database()).unwrap();
    let full =
        "CREATE TRIGGER full BEFORE UPDATE OF unsent_input ON agent BEGIN SELECT RAISE(ABORT, 'full'); END";
    db.execute_batch(full).unwrap();
    submit(&mut wire, 2, "lost\r");
    let refused = Some(Rejection::NotRecorded);
    assert_eq!(answer(&mut wire), Event::Submitted { seq: 2, refused });
    db.execute_batch("DROP TRIGGER full").unwrap();

    let resyncs = wire.resyncs;
    submit(&mut wire, 3, "recall\r");
    assert_eq!(answer(&mut wire), Event::Submitted { seq: 3, refused: None });
    wire.see("WORD=ibis");
    assert_eq!(wire.resyncs, resyncs, "a refused submission promises no repaint");
    sw8.status("done");

    // It must not answer a dialog, but keys do.
    wire.input("block\r");
    sw8.status("blocked");
    submit(&mut wire, 4, "lost\r");
    assert_eq!(answer(&mut wire), Event::Submitted { seq: 4, refused: Some(Rejection::Blocked) });
    wire.input("yes\r");
    wire.see("ANSWER=yes");
    sw8.status("done");

    let stop = sw8.command(&["project", "off", "p"]).stderr(Stdio::null()).spawn().unwrap();
    wait_for("stopping", || (sw8.agent().state == AgentState::Stopping).then_some(()));
    submit(&mut wire, 5, "lost\r");
    assert_eq!(answer(&mut wire), Event::Submitted { seq: 5, refused: Some(Rejection::Stopping) });
    wire.input("lost\r");
    rejected_as(&mut wire, Rejection::Stopping);
    assert!(stop.wait_with_output().unwrap().status.success());
    assert!(!String::from_utf8_lossy(&wire.screen).contains("lost"));
    let logs = std::fs::read_dir(sw8.home().logs()).unwrap();
    let log: String = logs.map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()).collect();
    assert!(log.contains("cannot record it"), "the refusal is in the log: {log}");
    assert!(!log.contains("lost") && !log.contains("ibis"), "{log}");
}

/// However many keys come in a burst, the terminal gets one order for one client.
#[test]
fn a_burst_of_refused_input_repaints_once() {
    let sw8 = Sw8::new();
    let t = sw8.start_x();
    let mut wire = sw8.attach(&t);
    let mut other = Wire::connect(&sw8.home().daemon_socket());
    other.send(&Hello::default());
    let _: Reply = other.message();
    let size = Size { cols: 80, rows: 24 };
    other.send(&Request::Attach { terminal: t.id, mode: AttachMode::Observe, size });
    other.until("the screen", |_, f| (f.kind == Kind::Snapshot).then_some(()));
    let (before, before_other) = (wire.resyncs, other.resyncs);

    let full =
        "CREATE TRIGGER full BEFORE UPDATE OF unsent_input ON agent BEGIN SELECT RAISE(ABORT, 'full'); END";
    let db = rusqlite::Connection::open(sw8.home().database()).unwrap();
    db.execute_batch(full).unwrap();
    let mut promises = vec![];
    for pause in [0, 0, 0, 1700, 0] {
        std::thread::sleep(Duration::from_millis(pause));
        wire.input("lost\r");
        promises.push(wire.until("Rejected", |_, f| match f.parse() {
            Ok(Event::Rejected { repaint, .. }) => Some(repaint),
            _ => None,
        }));
    }
    assert_eq!(promises, [true, false, false, true, false]);
    db.execute_batch("DROP TRIGGER full").unwrap();
    wire.input("remember dove\r");
    wire.see("OK");
    other.see("OK");
    assert_eq!((wire.resyncs, other.resyncs), (before + 2, before_other));
}

/// The whole way: a user types in a real terminal before the conversation is confirmed.
#[test]
fn the_user_sees_why_the_keys_were_dropped() {
    let sw8 = Sw8::new();
    sw8.mode("late-event");
    sw8.on();
    let start = sw8.command(&["agent", "start", "x"]).stdout(Stdio::null()).spawn().unwrap();
    let t = wait_for("the terminal", || sw8.terminals().pop());
    let mut user = sw8.0.attach(&t, &[]);
    user.expect("\x1b[?25h");
    user.send("secret\r");
    user.expect("Input not sent: the conversation is not verified");
    std::fs::write(sw8.project().join("event-now"), "").unwrap();
    assert!(start.wait_with_output().unwrap().status.success());
    user.send("remember lark\r");
    user.expect("OK");
    assert!(!String::from_utf8_lossy(&user.seen).contains("secret"));
    user.send("\x1d");
    assert_eq!(user.wait_exit(), 0);
}

/// The question comes before the CLI tells which conversation it has.
#[test]
fn a_setup_takes_keys_only() {
    let sw8 = Sw8::new();
    sw8.mode("setup");
    let t = sw8.start_x();
    let agent = wait_for("the question", || Some(sw8.agent()).filter(|a| a.setup.is_some()));
    assert_eq!(agent.state, AgentState::Starting);
    assert!(agent.setup.unwrap().contains("trust"));
    assert_eq!(sw8.fails(&["agent", "prompt", "x", "lost"]).0, "not_ready");
    let mut wire = sw8.attach(&t);
    wire.input("lost\r");
    rejected(&mut wire);
    wire.send(&Action::Submit { seq: 1, text: "lost\r".into() });
    let refused = Some(Rejection::Unconfirmed);
    wire.until("refused", |_, f| {
        (f.parse::<Event>().ok()? == Event::Submitted { seq: 1, refused }).then_some(())
    });
    wire.input("\r");
    wire.see("TRUSTED");
    wait_for("running", || (sw8.agent().state == AgentState::Running).then_some(()));
    assert_eq!(sw8.agent().setup, None);
    sw8.turn(&t, "remember wren", "OK");
    assert!(!String::from_utf8_lossy(&wire.screen).contains("lost"));
}

#[test]
fn an_agent_takes_a_message_unless_it_would_go_wrong() {
    let sw8 = Sw8::new();
    let prompt = |text: &str| sw8.fails(&["agent", "prompt", "x", text]);
    assert_eq!(prompt("hi").0, "not_enabled", "its project is off");
    let t = sw8.start_x();
    let done: Agent = sw8.json(&["agent", "prompt", "x", "remember swift", "--wait"]);
    assert_eq!((&done.status.unwrap().state[..], done.turns), ("done", 1));
    // Also when the status was already `done` before.
    let done: Agent = sw8.json(&["agent", "prompt", "x", "recall", "--wait"]);
    assert_eq!(done.turns, 2);
    let screen = sw8.ok(&["agent", "read", "x"]);
    assert!(screen.contains("WORD=swift") && !screen.contains('\x1b'), "{screen:?}");
    assert_eq!(sw8.ok(&["agent", "read", "x", "--lines", "1"]).lines().count(), 1);

    sw8.ok(&["agent", "prompt", "x", "silent"]);
    sw8.ok(&["agent", "wait", "x", "--until", "working"]);
    // In its turn, and the next one right behind it.
    let during: Agent = sw8.json(&["agent", "prompt", "x", "during"]);
    assert_eq!(during.turns, 2, "the turn that runs takes it");
    sw8.ok(&["agent", "prompt", "x", "and again"]);
    assert_eq!(sw8.fails(&["agent", "wait", "x", "--timeout", "0"]).0, "timeout");
    assert_eq!(sw8.fails(&["agent", "wait", "x", "--until", "asleep"]).0, "invalid_request");
    std::fs::write(sw8.project().join("go"), "").unwrap();
    wait_for("both messages", || {
        let screen = sw8.ok(&["agent", "read", "x"]);
        (screen.contains("?during") && screen.contains("?and again")).then_some(())
    });
    sw8.ok(&["agent", "wait", "x", "--until", "done"]);

    sw8.ok(&["agent", "prompt", "x", "block", "--wait"]);
    assert!(prompt("lost").1.contains("blocked (permission)"));
    // Keys answer a dialog, also while somebody is attached.
    let mut wire = sw8.attach(&t);
    sw8.ok(&["agent", "send-keys", "x", "no", "enter"]);
    wire.see("ANSWER=no");
    sw8.ok(&["agent", "wait", "x", "--until", "done"]);

    // Somebody types.
    wire.input("half");
    wire.see("half");
    assert!(prompt("lost").1.contains("unsent input"));
    wire.input(" a line\r");
    wire.see("?half a line");
    sw8.ok(&["agent", "wait", "x", "--until", "done"]);
    assert_eq!(prompt("a\x1b[201~\rb").0, "invalid_request");
    assert!(!sw8.ok(&["agent", "read", "x", "--lines", "500"]).contains("lost"));
    sw8.ok(&["project", "off", "p"]);
    assert_eq!(prompt("lost").0, "not_enabled");
}

#[test]
fn an_agent_works_in_the_project_of_its_folder() {
    let sw8 = Sw8::new();
    sw8.add_project("other");
    sw8.ok(&["agent", "add", "y", "--project", "p", "--provider", "robot"]);
    sw8.ok(&["agent", "add", "y", "--project", "other", "--provider", "robot"]);
    let t = sw8.start_x();
    // The code and the output of a command that the agent runs in its project's folder.
    let run = |command: &str| {
        sw8.ok(&["agent", "prompt", "x", &format!("run sw8shop --json {command}"), "--wait"]);
        sw8.file("output")
    };
    let names = |out: String| {
        let all: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
        all.iter().map(|v| v["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(names(run("agent ls")), ["x", "y"], "the project of the folder");
    let outside = run("agent prompt y --file /etc/hosts hi");
    assert!(outside.contains("outside the project"), "{outside}");
    assert_eq!(names(run("project ls")), ["p", "other"], "every project, also in a project's folder");
    let terminals: Vec<Terminal> = serde_json::from_str(&run("terminal ls")).unwrap();
    assert!(terminals.iter().any(|one| one.id == t.id), "{terminals:?}");
    assert!(terminals.iter().all(|one| one.project == t.project), "{terminals:?}");
    // Another project only in front, which no list of free commands has.
    for command in ["addon ls --project other", "agent ls --project other", "agent chat y --project other"] {
        assert!(run(command).contains("another project than yours"), "{command}: {}", sw8.file("output"));
    }
    assert!(run("--project other addon ls").contains("robot"), "{}", sw8.file("output"));
    assert!(run("agent add w --provider robot").contains(r#""name":"w""#), "{}", sw8.file("output"));

    // The same name in two projects: the folder decides, also a folder inside it, and --project wins.
    run("agent prompt y hello --wait");
    run("--project other agent prompt y there --wait");
    let sub = sw8.project().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let in_sub = |args: &[&str]| sw8.command(args).current_dir(&sub).output().unwrap();
    let text = |out: Output| String::from_utf8(out.stdout).unwrap();
    let here = text(in_sub(&["agent", "read", "y"]));
    assert!(here.contains("?[x] hello") && !here.contains("there"), "{here}");
    let there = text(in_sub(&["agent", "read", "y", "--project", "other"]));
    assert!(there.contains("?[p/x] there") && !there.contains("hello"), "{there}");
    // Also the start of an id counts only there.
    let others = sw8.json::<Vec<Agent>>(&["agent", "ls", "--project", "other"]);
    let theirs = others.iter().find(|a| a.name == "y").unwrap().id.to_string();
    assert_eq!(error(&in_sub(&["--json", "agent", "read", &theirs[..8]])).0, "not_found");
    assert!(text(in_sub(&["agent", "read", &theirs[..8], "--project", "other"])).contains("there"));
    // Outside every project the name needs its project.
    let (code, message) = sw8.fails(&["agent", "read", "y"]);
    assert_eq!(code, "invalid_request", "{message}");
    assert!(message.contains("--project"), "{message}");
    assert!(sw8.ok(&["agent", "read", "y", "--project", "p"]).contains("hello"));

    // The actions and the guide of the addons of its own project, without one that only a panel runs.
    let addons: serde_json::Value = serde_json::from_str(&run("addon ls")).unwrap();
    let actions = serde_json::json!([{ "id": "beep", "title": "Beep" }, { "id": "echo", "title": "Echo" }]);
    assert_eq!((&addons[0]["actions"], &addons[0]["guide"]), (&actions, &"Robot agents only beep.".into()));
    let text = sw8.ok(&["addon", "ls", "--project", "p"]);
    assert!(
        text.contains("\n  sw8shop addon run robot beep: Beep\n")
            && text.ends_with("\n  Robot agents only beep.\n"),
        "{text}"
    );
    assert!(run("addon run robot beep").contains("beep\\n"), "{}", sw8.file("output"));
    let words = r#"\"input\":[\"prod\",\"--host\",\"10.0.0.5\"]}"#;
    let caller = format!(r#"{{\"caller\":{{\"agent\":\"{}\",\"name\":\"x\","#, sw8.agent().id);
    let echoed = run("addon run robot echo prod --host 10.0.0.5");
    assert!(echoed.contains(words) && echoed.contains(&caller), "{echoed}");
    assert!(echoed.contains(&format!(r#"\"session\":\"{}\"}}"#, t.id)), "{echoed}");
    // In another project it is still an agent, but without a session there.
    let echoed = run("--project other addon run robot echo");
    assert!(echoed.contains(&caller) && echoed.contains(r#"\"session\":null}"#), "{echoed}");

    // Every agent of a project that is on runs: y from the start of p, w from its add, the other y from
    // its own.
    let states = |all: Vec<Agent>| all.into_iter().map(|a| (a.name, a.state)).collect::<Vec<_>>();
    let all_run = || {
        let all = states(sw8.json::<Vec<Agent>>(&["agent", "ls"]));
        all.iter().all(|(_, state)| *state == AgentState::Running).then_some(all)
    };
    let mut all: Vec<_> = wait_for("every agent runs", all_run).into_iter().map(|(name, _)| name).collect();
    all.sort();
    assert_eq!(all, ["w", "x", "y", "y"]);

    // A folder of its own inside the project: its CLI starts there from its next start. `starts` is a file
    // that the robot writes where it starts.
    assert_eq!(sw8.fails(&["agent", "set", "y", "--folder", "..", "--project", "p"]).0, "invalid_request");
    let moved: Agent = sw8.json(&["agent", "set", "y", "--folder", "sub", "--project", "p"]);
    assert_eq!((moved.folder.as_deref(), moved.runs_in.as_deref()), (Some("sub"), Some(".")));
    let there: Agent = sw8.json(&["agent", "restart", "y", "--project", "p"]);
    assert_eq!(there.runs_in, None);
    wait_for("y in its folder", || sub.join("starts").exists().then_some(()));
    let back: Agent = sw8.json(&["agent", "set", "y", "--folder", ".", "--project", "p"]);
    assert_eq!(back.folder, None);
}

#[test]
fn the_addon_offers_controls_and_signals() {
    let sw8 = Sw8::new();
    let ids = || sw8.agent().controls.into_iter().map(|c| c.id).collect::<Vec<_>>();
    assert_eq!(ids(), ["loud", "greet", "sign-in"]);
    // A window can open the page of the addon for the last one. The terminal stays for the CLI.
    assert_eq!(sw8.agent().controls.iter().map(|c| c.setup).collect::<Vec<_>>(), [false, false, true]);

    // A start that fails can say what to do.
    sw8.mode("signed-out");
    sw8.on();
    let (code, message) = sw8.fails(&["agent", "start", "x"]);
    assert!(code == "conversation_failed" && message.contains("sign in first"), "{message}");
    assert_eq!((sw8.agent().state, sw8.agent().signals[0].tone), (AgentState::Stopped, Tone::Attention));
    assert_eq!(ids(), ["sign-in"]);
    let t: Terminal = sw8.json(&["agent", "control", "x", "sign-in"]);
    let mut wire = sw8.attach(&t);
    wire.see("PASSWORD?");
    wire.input("any text\r");
    wire.closed();

    sw8.mode("");
    let t = sw8.start_x();
    wait_for("the signal", || sw8.agent().signals.first().filter(|s| s.text == "Connected").map(drop));
    sw8.turn(&t, "remember tit", "OK");
    sw8.ok(&["agent", "control", "x", "greet"]);
    sw8.attach(&t).see("?hello");
    sw8.status("done");
    let other = sw8.fails(&["agent", "control", "x", "other"]);
    assert_eq!(other.0, "not_found");
    assert!(other.1.ends_with("it has: loud, greet, sign-in"), "{}", other.1);

    // A control never ends what runs, also not after the turn, and never loses what somebody typed.
    let refused = |why: &str| {
        let (code, message) = sw8.fails(&["agent", "control", "x", "loud"]);
        assert!(
            code == "not_ready"
                && message.contains(why)
                && message.contains("nothing changed")
                && message.ends_with("Finish that first, then use this again."),
            "{message}"
        );
        assert_eq!(sw8.terminal().child_pid, t.child_pid);
    };
    sw8.turn(&t, "job", "JOB=");
    refused("/bin/sleep (pid ");
    sw8.turn(&t, "end job", "ENDED");
    sw8.ok(&["agent", "prompt", "x", "silent"]);
    sw8.ok(&["agent", "wait", "x", "--until", "working"]);
    refused("working");
    std::fs::write(sw8.project().join("go"), "").unwrap();
    sw8.status("done");
    let mut wire = sw8.attach(&t);
    wire.input("a draft");
    wire.see("a draft");
    refused("unsent input");
    wire.input("\r");
    wire.see("?a draft");
    sw8.status("done");
    assert_eq!(sw8.asked()["options"], serde_json::json!({}), "a refused control stores nothing");

    // The option counts from the next start, and that is now.
    sw8.ok(&["agent", "control", "x", "loud"]);
    assert_eq!(sw8.asked()["options"]["loud"], "yes");
    wait_for("running", || (sw8.agent().state == AgentState::Running).then_some(()));
    assert_ne!(sw8.terminal().id, t.id);
    sw8.status("idle");
    sw8.turn(&sw8.terminal(), "recall", "WORD=TIT");

    // A start that fails after the restart leaves its reason, so the window offers to try again.
    std::fs::write(sw8.home().0.join("fail-launch"), "").unwrap();
    sw8.fails(&["agent", "control", "x", "loud"]);
    let problem = sw8.agent().problem.unwrap_or_default();
    assert!(problem.contains("robot cannot start now"), "{problem:?}");
}

/// An update of its addon reaches a running agent once it waits, in its conversation.
/// An addon update restarts no agent: it takes the new release at its next start.
#[test]
fn an_agent_takes_a_new_release_of_its_addon_at_its_next_start() {
    let sw8 = Sw8::new();
    let t = sw8.start_x();
    sw8.turn(&t, "remember owl", "OK");
    let newer = sw8.home().0.join("newer");
    assert!(Command::new("/bin/cp").arg("-R").arg(ROBOT).arg(&newer).status().unwrap().success());
    let manifest = newer.join("sw8shop-addon.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replacen("version = \"1.0.0\"", "version = \"1.1.0\"", 1)).unwrap();
    let installed: AddonPackage = sw8.json(&["addon", "install", "--yes", newer.to_str().unwrap()]);

    assert_eq!(sw8.terminal().id, t.id);
    assert_eq!(sw8.agent().next_version.as_deref(), Some("1.1.0"));
    assert!(sw8.ok(&["agent", "ls"]).contains("x: its next start takes robot 1.1.0"));
    let _: Agent = sw8.json(&["agent", "restart", "x"]);
    let next = sw8.terminal();
    assert!(next.argv[0].contains(&installed.release), "{:?}", next.argv);
    wait_for("running", || (sw8.agent().state == AgentState::Running).then_some(()));
    assert_eq!(sw8.agent().next_version, None);
    sw8.turn(&next, "recall", "WORD=owl");

    // A restart is no stop by hand: the agent starts with the next daemon.
    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    wait_for("running again", || (sw8.agent().state == AgentState::Running).then_some(()));
}

/// A stop by hand that comes while a restart ends the CLI wins, also with the next daemon.
#[test]
fn a_stop_during_a_restart_stays() {
    let sw8 = Sw8::new();
    // It ends only by SIGKILL, so the restart's stop takes a while.
    sw8.mode("stubborn");
    sw8.start_x();
    std::thread::scope(|s| {
        s.spawn(|| sw8.run(&["agent", "restart", "x"]));
        std::thread::sleep(Duration::from_millis(500));
        sw8.ok(&["agent", "stop", "x"]);
    });
    assert_eq!(sw8.agent().state, AgentState::Stopped);
    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(sw8.agent().state, AgentState::Stopped, "it stays stopped");
}

/// The changes of an agent's run take turns in the order they came: a start by hand after a stop that
/// waits for a restart wins.
#[test]
fn a_start_after_a_waiting_stop_wins() {
    let sw8 = Sw8::new();
    sw8.mode("stubborn");
    sw8.start_x();
    std::thread::scope(|s| {
        s.spawn(|| sw8.run(&["agent", "restart", "x"]));
        std::thread::sleep(Duration::from_millis(500));
        let stop = s.spawn(|| sw8.ok(&["agent", "stop", "x"]));
        std::thread::sleep(Duration::from_millis(500));
        sw8.ok(&["agent", "start", "x"]);
        stop.join().unwrap();
    });
    assert_eq!(sw8.agent().state, AgentState::Running);
}

/// An action holds its project's permit and stops x, while `project off` waits for that permit and a start
/// of x waits for it too. The start waits without x's lock, so the action's stop is not stuck behind it.
#[test]
fn an_action_stops_an_agent_while_its_project_goes_off() {
    let sw8 = Sw8::new();
    let stopper = sw8.home().0.join("stopper");
    std::fs::create_dir(&stopper).unwrap();
    let manifest = "id = \"stopper\"\nname = \"Stopper\"\nversion = \"1.0.0\"\n\n[[actions]]\nid = \"stop\"\n\
                    title = \"Stop x\"\ncommand = [\"./stop\"]\n";
    std::fs::write(stopper.join("sw8shop-addon.toml"), manifest).unwrap();
    // An addon's program finds the sw8shop that started it, with its home.
    let script = "#!/bin/sh\nsleep 1\nexec sw8shop agent stop x --project p\n";
    std::fs::write(stopper.join("stop"), script).unwrap();
    std::fs::set_permissions(stopper.join("stop"), std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .unwrap();
    sw8.ok(&["addon", "install", "--yes", stopper.to_str().unwrap()]);
    sw8.ok(&["addon", "enable", "stopper", "--project", "p"]);
    sw8.start_x();
    let began = Instant::now();
    std::thread::scope(|s| {
        let action = s.spawn(|| sw8.run(&["addon", "run", "--project", "p", "stopper", "stop"]));
        std::thread::sleep(Duration::from_millis(300));
        s.spawn(|| sw8.run(&["project", "off", "p"]));
        std::thread::sleep(Duration::from_millis(300));
        s.spawn(|| sw8.run(&["agent", "start", "x"]));
        let action = action.join().unwrap();
        assert!(action.status.success(), "{action:?}");
    });
    assert!(began.elapsed() < Duration::from_secs(8), "the action waited {:?}", began.elapsed());
    assert_eq!(sw8.agent().state, AgentState::Stopped);
}

/// Only the user starts it in a new one, and the provider keeps the old one.
#[test]
fn a_conversation_that_is_not_here_waits_for_a_new_one() {
    let sw8 = Sw8::new();
    let t = sw8.start_x();
    sw8.turn(&t, "remember rook", "OK");
    let old = sw8.agent().native_session;
    assert_eq!(sw8.fails(&["agent", "start", "x", "--new"]).0, "conflict", "it runs");

    std::fs::write(sw8.home().0.join("missing-conversation"), "").unwrap();
    sw8.ok(&["project", "off", "p"]);
    sw8.ok(&["project", "on", "p"]);
    let agent = wait_for("the problem", || Some(sw8.agent()).filter(|a| a.problem.is_some()));
    assert!(
        agent.missing && agent.problem.as_ref().unwrap().contains("robot cannot find its conversation"),
        "{agent:?}"
    );
    sw8.fails(&["agent", "start", "x"]);
    assert!(sw8.agent().missing);

    sw8.ok(&["agent", "start", "x", "--new"]);
    let agent = sw8.agent();
    assert!(!agent.missing && agent.problem.is_none());
    assert_ne!(agent.native_session, old);
    assert_eq!(
        (&sw8.asked()["session"], &sw8.asked()["used"]),
        (&serde_json::json!(null), &serde_json::json!(false))
    );
    assert!(sw8.starts().last().unwrap().starts_with("new "));
}

#[test]
fn off_ends_everything_and_keeps_the_conversations() {
    let sw8 = Sw8::new();
    let t = sw8.start_x();
    sw8.turn(&t, "remember rook", "OK");
    sw8.ok(&["terminal", "start", "--project", "p", "--", "/bin/cat"]);
    let project: Project = sw8.json(&["project", "off", "p"]);
    assert_eq!((project.state, sw8.terminals().len()), (ProjectState::Off, 0));
    assert!(!alive(t.child_pid));
    assert_eq!(
        (sw8.agent().state, sw8.fails(&["agent", "start", "x"]).0),
        (AgentState::Stopped, "not_enabled".into())
    );
    // On starts it again in its conversation.
    sw8.turn(&sw8.start_x(), "recall", "WORD=rook");
}

/// Its terminal must never look like one without an agent.
#[test]
fn a_running_agent_stays_when_its_folder_moves() {
    let sw8 = Sw8::new();
    let t = sw8.start_x();
    let moved = sw8.home().0.join("moved");
    std::fs::rename(sw8.project(), &moved).unwrap();
    assert_eq!((sw8.agent().state, sw8.agent().terminal), (AgentState::Running, Some(t.id)));
    std::fs::rename(&moved, sw8.project()).unwrap();
}

#[test]
fn an_addon_keeps_memory_for_agents_and_tells_them() {
    let sw8 = Sw8::new();
    sw8.add_project("q");
    // `put` keeps a value for the release in the project. `ask`, by an agent, keeps a request in the
    // agent's session and fails. `answer`, by the user, puts a value in that session and tells the
    // agent. `read` gives the agent what its session has.
    let vault = sw8.home().0.join("vault");
    std::fs::create_dir(&vault).unwrap();
    let manifest = |version: &str| {
        let action = |id: &str| {
            format!("[[actions]]\nid = \"{id}\"\ntitle = \"{id}\"\ncommand = [\"./vault\", \"{id}\"]\n")
        };
        format!("id = \"vault\"\nname = \"Vault\"\nversion = \"{version}\"\nmemory = true\n\n")
            + &["put", "ask", "answer", "read"].map(action).concat()
    };
    std::fs::write(vault.join("sw8shop-addon.toml"), manifest("1.0.0")).unwrap();
    let script = r#"#!/usr/bin/python3
import json, sys
s = json.load(sys.stdin); open('stdin', 'w').write(json.dumps(s))
me = s['caller'].get('session') if isinstance(s['caller'], dict) else None
reply = {
    'put': lambda: {'output': 'put', 'memory': 'm'},
    'ask': lambda: {'output': '', 'sessions': {me: {'agent': s['caller']['agent']}}, 'error': 'the user decides'},
    'answer': lambda: {'output': 'ok', 'sessions': {i: dict(v, value='dummy-1') for i, v in s['sessions'].items()},
                       'message': [{'agent': v['agent'], 'text': 'ready'} for v in s['sessions'].values()][0]},
    'read': lambda: {'output': s['sessions'].get(me, {}).get('value', 'none')},
}[sys.argv[1]]()
print(json.dumps(reply))
"#;
    std::fs::write(vault.join("vault"), script).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(vault.join("vault"), mode).unwrap();
    sw8.ok(&["addon", "install", "--yes", vault.to_str().unwrap()]);
    for project in ["p", "q"] {
        sw8.ok(&["addon", "enable", "vault", "--project", project]);
    }
    let t = sw8.start_x();
    let run = |command: &str| {
        sw8.ok(&["agent", "prompt", "x", &format!("run sw8shop --json {command}"), "--wait"]);
        serde_json::from_str::<serde_json::Value>(&sw8.file("output")).unwrap()
    };
    let stdin = |project: &str| std::fs::read_to_string(sw8.home().0.join(project).join("stdin")).unwrap();

    // Memory belongs to one release of the addon in one project.
    for project in ["p", "p", "q"] {
        assert_eq!(sw8.ok(&["addon", "run", "--project", project, "vault", "put"]), "put");
    }
    assert!(stdin("q").contains(r#""memory": null"#), "{}", stdin("q"));
    let asked = run("addon run vault ask");
    assert_eq!(asked["error"]["message"], "the user decides", "{asked}");
    assert!(stdin("p").contains(r#""memory": "m""#), "{}", stdin("p"));

    // The user's run sees the agent's session, and the agent gets the message once it waits.
    assert_eq!(sw8.ok(&["addon", "run", "--project", "p", "vault", "answer"]), "ok");
    assert!(stdin("p").contains(&t.id.to_string()), "{}", stdin("p"));
    let told = || sw8.ok(&["agent", "read", "x"]).contains("?[vault] ready").then_some(());
    wait_for("the message", told);
    assert_eq!(run("addon run vault read")["stdout"], "dummy-1");

    // A new session of the CLI has nothing.
    sw8.stop_x();
    sw8.start_x();
    assert_eq!(run("addon run vault read")["stdout"], "none");
    for log in std::fs::read_dir(sw8.home().logs()).unwrap() {
        assert!(!std::fs::read_to_string(log.unwrap().path()).unwrap().contains("dummy-"));
    }
}

/// While the daemon and its project are on, the agent runs. Its CLI starts again in its conversation
/// when the daemon starts. An end so soon after its start that it could loop leaves it stopped.
#[test]
fn an_agent_of_a_project_that_is_on_keeps_running() {
    let sw8 = Sw8::new();
    // It ignores SIGHUP and SIGTERM, and still nothing of it runs without the daemon.
    sw8.mode("stubborn");
    let t = sw8.start_x();
    let id = sw8.agent().native_session.unwrap();
    sw8.turn(&t, "remember heron", "OK");
    sw8.ok(&["daemon", "stop"]);
    assert!(!alive(t.child_pid));
    sw8.mode("");
    sw8.ok(&["project", "ls"]);
    wait_for("the start", || (sw8.agent().state == AgentState::Running).then_some(()));
    let t = sw8.start_x();
    assert_eq!(sw8.starts(), [format!("new {id}"), format!("resume {id}")]);

    // Too soon after its start: it stays stopped and says why.
    signal("-KILL", t.child_pid);
    let problem = wait_for("the problem", || sw8.agent().problem);
    assert!(problem.contains("ended by itself by signal 9"), "{problem}");
    assert_eq!(sw8.agent().state, AgentState::Stopped);
    // The start of a daemon brings it up again.
    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    wait_for("the start", || (sw8.agent().state == AgentState::Running).then_some(()));
    let t = sw8.start_x();
    assert_eq!(sw8.agent().problem, None);
    sw8.turn(&t, "recall", "WORD=heron");
    assert!(sw8.starts()[1..].iter().all(|start| *start == format!("resume {id}")), "{:?}", sw8.starts());
}

#[test]
fn the_user_answers_a_question_of_the_cli() {
    use serde_json::json;
    use std::io::Write;
    let sw8 = Sw8::new();
    let t = sw8.start_x();
    let ask = |line: serde_json::Value| {
        let events = sw8.home().agent_events(t.id);
        let mut file = std::fs::OpenOptions::new().append(true).create(true).open(events).unwrap();
        writeln!(file, "{line}").unwrap();
    };
    let choice =
        json!([{"id": "decision", "options": [{"id": "0", "label": "Yes"}, {"id": "1", "label": "No"}]}]);
    ask(json!({"type": "question", "id": 5}));
    ask(json!({"type": "question", "id": "q1", "header": "Run a command?", "text": "`cargo test`",
        "parts": [choice[0], {"id": "why", "other": true, "secret": true}]}));
    ask(json!({"type": "question", "id": "q2", "header": "Too many", "parts": vec![choice[0].clone(); 5]}));
    ask(json!({"type": "question", "id": "q3", "header": "Plain", "link": "http://x", "parts": choice}));
    ask(json!({"type": "question", "id": "q4", "header": "Nothing to answer", "parts": []}));
    let questions = wait_for("the question shows", || Some(sw8.agent().questions).filter(|q| !q.is_empty()));
    assert_eq!(
        questions.iter().map(|q| &q.id[..]).collect::<Vec<_>>(),
        ["q1"],
        "the others stay in the terminal"
    );
    assert!(questions[0].parts[1].secret);

    // An agent sees the question too.
    let mut agent = Wire::connect(&sw8.home().daemon_socket());
    agent.send(&HelloFrom { hello: Hello::default(), terminal: Some(t.id) });
    let _: Reply = agent.message();
    agent.send(&Request::AgentList);
    assert!(matches!(agent.message(), Reply::Agents(all) if all[0].questions.len() == 1));
    let x = sw8.agent().id;
    let request = |answers: &[(&str, Answer)]| Request::AgentAnswer {
        agent: x,
        question: "q1".into(),
        answers: answers.iter().map(|(part, answer)| (part.to_string(), answer.clone())).collect(),
    };
    let good = [("decision", Answer::Option("1".into())), ("why", Answer::Text("dummy".into()))];

    let mut user = Wire::connect(&sw8.home().daemon_socket());
    user.send(&Hello::default());
    let _: Reply = user.message();
    let mut answer = |answers: &[(&str, Answer)]| {
        user.send(&request(answers));
        user.message::<Reply>()
    };
    let wrong = [
        vec![good[0].clone()],
        vec![("decision", Answer::Option("2".into())), good[1].clone()],
        vec![("decision", Answer::Text("yes".into())), good[1].clone()],
        vec![good[0].clone(), good[1].clone(), ("other", Answer::Text("dummy".into()))],
    ];
    for answers in wrong {
        let reply = answer(&answers);
        assert!(
            matches!(&reply, Reply::Error(e) if e.code == ErrorCode::InvalidRequest),
            "{answers:?}: {reply:?}"
        );
    }
    std::fs::write(sw8.project().join("answered-in-terminal"), "").unwrap();
    let reply = answer(&good);
    let refused = |e: &sw8_protocol::client::Error| {
        e.code == ErrorCode::Conflict && e.message.contains("in the terminal")
    };
    assert!(matches!(&reply, Reply::Error(e) if refused(e)), "{reply:?}");
    assert_eq!(sw8.agent().questions.len(), 1, "only the CLI ends it");

    std::fs::remove_file(sw8.project().join("answered-in-terminal")).unwrap();
    assert!(matches!(answer(&good), Reply::Done));
    let asked = sw8.asked();
    assert_eq!((&asked["verb"], &asked["question"]), (&json!(["answer"]), &json!("q1")));
    assert_eq!(asked["answers"], json!({"decision": {"option": "1"}, "why": {"text": "dummy"}}));
    wait_for("the CLI ended it", || sw8.agent().questions.is_empty().then_some(()));
    assert!(matches!(answer(&good), Reply::Error(e) if e.code == ErrorCode::Conflict), "never twice");
    sw8.stop_x();
}

/// The limit of one CLI is used up: another agent takes its name and its work until it comes back.
#[test]
fn an_archived_agent_gives_its_name_free_and_comes_back() {
    let sw8 = Sw8::new();
    sw8.on();
    let t = sw8.start_x();
    let old = sw8.agent();
    let id = old.id.to_string();
    sw8.turn(&t, "remember heron", "OK");
    let of = |id: &str| {
        let all: Vec<Agent> = sw8.json(&["agent", "ls", "--project", "p"]);
        all.into_iter().find(|a| a.id.to_string() == id).unwrap()
    };
    let refused = |args: &[&str], why: &str| {
        let (_, message) = sw8.fails(args);
        assert!(message.contains(why), "{args:?}: {message}");
    };

    sw8.ok(&["agent", "archive", "x", "--project", "p"]);
    assert!(!alive(t.child_pid));
    assert!(of(&id).archived && of(&id).state == AgentState::Stopped);
    assert!(sw8.ok(&["agent", "ls", "--project", "p"]).contains("archived"));
    for args in [&["agent", "start", &id][..], &["agent", "restart", &id], &["agent", "prompt", &id, "hi"]] {
        refused(args, "is archived");
    }
    sw8.ok(&["project", "off", "p"]);
    sw8.on();

    // The name means the new one now, and the id still reads the old one.
    sw8.ok(&["agent", "add", "x", "--project", "p", "--provider", "robot"]);
    let new = wait_for("the new one", || {
        let all: Vec<Agent> = sw8.json(&["agent", "ls", "--project", "p"]);
        all.into_iter().find(|a| !a.archived && a.state == AgentState::Running)
    });
    assert_eq!(of(&id).state, AgentState::Stopped);
    assert!(sw8.ok(&["agent", "chat", &id]).contains("The word was heron"));
    refused(&["agent", "unarchive", "x", "--project", "p"], "--name x-2");
    assert!(of(&id).archived);

    // Back again, in the other order: the new one goes away and the old one starts in its conversation.
    sw8.ok(&["agent", "archive", "x", "--project", "p"]);
    assert!(of(&new.id.to_string()).archived);
    sw8.ok(&["agent", "unarchive", &id]);
    wait_for("the old one", || (of(&id).state == AgentState::Running).then_some(()));
    assert_eq!(of(&id).native_session, old.native_session);
    sw8.ok(&["agent", "unarchive", "x", "--project", "p", "--name", "x-2"]);
    assert_eq!(of(&new.id.to_string()).name, "x-2");

    // One that was stopped by hand comes back stopped.
    sw8.ok(&["agent", "stop", "x-2", "--project", "p"]);
    sw8.ok(&["agent", "archive", "x-2", "--project", "p"]);
    sw8.ok(&["agent", "unarchive", "x-2", "--project", "p"]);
    assert_eq!(of(&new.id.to_string()).state, AgentState::Stopped);
    let kept = std::fs::read_to_string(sw8.project().join(".sw8shop/project.json")).unwrap();
    assert!(!kept.contains("archived"), "{kept}");
}
