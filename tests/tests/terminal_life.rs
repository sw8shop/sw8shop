//! A terminal lives inside the daemon, from its start to its end.

use std::time::Instant;
use sw8_protocol::{
    Size,
    client::{Action, AttachMode, ErrorCode, Event, Hello, Rejection, Reply, Request, Terminal},
    frame::Kind,
};
use sw8_tests::{Instance, Wire, alive, kill, wait_for};

/// Nothing of a terminal runs without the daemon, also a program that ignores SIGHUP and SIGTERM.
#[test]
fn a_stopped_daemon_ends_its_terminals() {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    let started = sw8.start_fake_agent(50);
    assert_eq!(parent(started.child_pid), sw8.daemon().pid);
    let mut writer = sw8.attach(&started, &[]);
    writer.expect("TICK ");
    writer.send("stubborn\r");
    writer.expect("STUBBORN");
    writer.send("spawn\r");
    let background: u32 = writer.expect("SPAWNED pid=").parse().unwrap();
    sw8.ok(&["daemon", "stop"]);
    for pid in [started.child_pid, background] {
        assert!(!alive(pid), "{pid} remains after the daemon stopped");
    }
    writer.wait_exit();
    sw8.ok(&["project", "ls"]);
    assert_eq!(sw8.terminals(), []);
}

/// Also when somebody removed its socket file. On Windows only a request over the socket stops a daemon.
#[cfg(unix)]
#[test]
fn a_daemon_without_its_socket_ends_its_terminals() {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    let started = sw8.start_fake_agent(50);
    let mut writer = sw8.attach(&started, &[]);
    writer.expect("TICK ");
    writer.send("stubborn\r");
    writer.expect("STUBBORN");
    let daemon = sw8.daemon().pid;
    std::fs::remove_file(sw8.home().daemon_socket()).unwrap();
    sw8_tests::signal("-TERM", daemon);
    wait_for("the end of the daemon", || (!alive(daemon)).then_some(()));
    assert!(!alive(started.child_pid), "the program remains after the daemon stopped");
}

/// The system hangs up the terminals of a daemon that dies, and a client that is attached ends with an
/// error.
#[test]
fn a_killed_daemon_hangs_up_its_terminals() {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    let terminal = sw8.start_fake_agent(50);
    let mut client = sw8.attach(&terminal, &[]);
    client.expect("TICK ");
    kill(sw8.daemon().pid);
    assert_eq!(client.wait_exit(), 1);
    wait_for("the program ends", || (!alive(terminal.child_pid)).then_some(()));
}

#[test]
fn clients_share_a_terminal_until_it_is_killed() {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    let journal = sw8.journal();

    let started = sw8.start_fake_agent(50);
    wait_for("the counter runs", || (journal.last_tick() > 2).then_some(()));
    assert_eq!(journal.with_prefix("READY pid="), [started.child_pid.to_string()]);

    let mut controller = sw8.attach(&started, &[]);
    controller.expect("TICK ");

    controller.send("echo one\r");
    assert_eq!(controller.expect("ACK "), "1 one");

    // Attach another read-only observer. It sees the same terminal and cannot type.
    let mut observer = sw8.attach(&started, &["--observe"]);
    observer.expect("ACK 1 one");
    clients(&sw8, true, 1);
    observer.send("echo observer\r");
    controller.send("echo two\r");
    assert_eq!(controller.expect("ACK "), "2 two");
    observer.expect("ACK 2 two");

    // Disconnect both clients: one detaches, the other one dies. The program goes on.
    controller.send("\x1d");
    assert_eq!(controller.wait_exit(), 0, "a detach is a success");
    kill(observer.child.process_id().unwrap());
    observer.wait_exit();
    clients(&sw8, false, 0);
    let without_clients = journal.last_tick();
    wait_for("work without clients", || (journal.last_tick() > without_clients + 10).then_some(()));
    let before_attach = journal.last_tick();

    // The output from the time without clients is there.
    let mut old_writer = sw8.attach(&started, &[]);
    old_writer.expect("ACK 2 two");
    old_writer.expect(&format!("TICK {before_attach}"));
    old_writer.send("echo three\r");
    assert_eq!(old_writer.expect("ACK "), "3 three");

    // An obsolete writer cannot send input: one real client, and one that ignores the rules.
    let refused = raw_request(&sw8, &started, AttachMode::Control).1;
    assert!(matches!(&refused, Reply::Error(e) if e.code == ErrorCode::Controlled), "{refused:?}");
    let mut rude = raw_attach(&sw8, &started, AttachMode::Take);
    old_writer.send("echo obsolete-client\r");
    rude.input("echo four\r");
    rude.see("ACK 4 four");
    let mut writer = sw8.attach(&started, &["--take"]);
    assert_eq!(event(&mut rude, "ControlLost", |e| *e == Event::ControlLost), Event::ControlLost);
    rude.input("echo obsolete-raw\r");
    event(&mut rude, "Rejected", |e| {
        *e == Event::Rejected { reason: Rejection::NotController, repaint: false }
    });
    rude.send(&Action::Resize { size: Size { cols: 50, rows: 10 } });
    event(&mut rude, "Rejected", |e| {
        *e == Event::Rejected { reason: Rejection::NotController, repaint: false }
    });
    writer.expect("ACK 4 four");
    writer.send("size\r");
    assert_eq!(writer.expect("SIZE "), "80x24");
    clients(&sw8, true, 2);

    // Terminate the session and confirm no managed processes remain. The worst case: the agent
    // ignores signals, has a background child, and clients are attached.
    writer.send("stubborn\r");
    writer.expect("STUBBORN");
    writer.send("spawn\r");
    let background: u32 = writer.expect("SPAWNED pid=").parse().unwrap();
    let start = Instant::now();
    sw8.ok(&["terminal", "kill", &started.id.to_string()]);
    // No waiting here: `Done` promises that they are gone.
    for pid in [started.child_pid, background] {
        assert!(!alive(pid), "{pid} remains after kill returned ({:?})", start.elapsed());
    }
    assert_eq!(sw8.terminals(), []);
    event(&mut rude, "Exited", |e| matches!(e, Event::Exited { .. }));
    assert_eq!((writer.wait_exit(), old_writer.wait_exit()), (0, 0), "the program ended");
    sw8.ok(&["daemon", "stop"]);
    wait_for("no process of this instance remains", || sw8.processes().is_empty().then_some(()));
    assert!(!sw8.home().daemon_socket().exists(), "the daemon socket remains");

    // Input was not duplicated, and nothing came from the observer and the obsolete writers.
    assert_eq!(
        journal.with_prefix("COMMAND "),
        ["1 echo one", "2 echo two", "3 echo three", "4 echo four", "5 size", "6 stubborn", "7 spawn"]
    );
    let ticks = journal.with_prefix("TICK ");
    assert!(ticks.iter().map(|t| t.parse::<usize>().unwrap()).eq(1..=ticks.len()), "no tick is missing");
}

/// Waits until the daemon reports these clients. A disconnect takes a moment to arrive.
fn clients(sw8: &Instance, controlled: bool, observers: u32) {
    wait_for(&format!("controlled={controlled} observers={observers}"), || {
        let t = sw8.terminal();
        (t.controlled == controlled && t.observers == observers).then_some(())
    });
}

fn raw_request(sw8: &Instance, terminal: &Terminal, mode: AttachMode) -> (Wire, Reply) {
    let mut wire = Wire::connect(&sw8.home().daemon_socket());
    wire.send(&Hello::default());
    let hello: Reply = wire.message();
    assert!(matches!(hello, Reply::Daemon(_)), "{hello:?}");
    let size = Size { cols: 80, rows: 24 };
    wire.send(&Request::Attach { terminal: terminal.id, mode, size });
    let reply = wire.message();
    (wire, reply)
}

fn raw_attach(sw8: &Instance, terminal: &Terminal, mode: AttachMode) -> Wire {
    let (mut wire, attached) = raw_request(sw8, terminal, mode);
    assert!(matches!(attached, Reply::Attached(_)), "{attached:?}");
    let first = wire.frame().expect("the first frame");
    assert_eq!(first.kind, Kind::Snapshot, "the first frame is a snapshot");
    wire
}

/// Reads until this event comes. Other events, for example `Status`, can come before it.
fn event(wire: &mut Wire, what: &str, wanted: impl Fn(&Event) -> bool) -> Event {
    wire.until(what, |_, f| f.parse::<Event>().ok().filter(|e| wanted(e)))
}

fn parent(pid: u32) -> u32 {
    let all = sw8_platform::processes().unwrap();
    all.iter().find(|p| p.pid == pid).expect("the process exists").ppid
}
