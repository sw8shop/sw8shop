//! The fake agent itself, directly in a PTY without sw8shop.

use std::path::Path;
use sw8_protocol::Size;
use sw8_tests::{Journal, Pty, TempDir};

fn start(dir: &TempDir) -> (Pty, Journal) {
    let journal = Journal(dir.0.join("journal"));
    let args = ["--tick-ms", "20", "--journal", journal.0.to_str().unwrap()];
    let bin = Path::new(env!("CARGO_BIN_EXE_fake-agent"));
    (Pty::spawn(bin, &args, &[], Size { cols: 80, rows: 24 }), journal)
}

#[test]
fn every_command() {
    let dir = TempDir::new();
    let (mut pty, journal) = start(&dir);
    let pid: u32 = pty.expect("READY pid=").parse().unwrap();
    assert_eq!(Some(pid), pty.child.process_id());
    let first: u64 = pty.expect("TICK ").parse().unwrap();
    assert_eq!(pty.expect("TICK "), (first + 1).to_string());

    // Enter is CR; LF also ends a line, but the console of Windows does not pass it on. The same command twice
    // gets two numbers.
    pty.send("echo şık token\r");
    assert_eq!(pty.expect("ACK "), "1 şık token");
    pty.send(if cfg!(windows) { "echo şık token\r" } else { "echo şık token\n" });
    assert_eq!(pty.expect("ACK "), "2 şık token");

    pty.send("size\r");
    assert_eq!(pty.expect("SIZE "), "80x24");
    pty.resize(Size { cols: 100, rows: 30 });
    // The console of Windows draws the screen again first, with the old size on it.
    pty.expect("SIZE 100x30");

    pty.send("nonsense\r");
    assert_eq!(pty.expect("UNKNOWN "), "nonsense");

    // An event is in the journal before it is on the terminal.
    assert_eq!(journal.with_prefix("ACK "), ["1 şık token", "2 şık token"]);
    assert_eq!(journal.with_prefix("COMMAND ").len(), 4);
    assert_eq!(journal.events()[0], format!("READY pid={pid}"));
}

#[cfg(unix)]
#[test]
fn stubborn_agent_and_its_background_child_survive_signals() {
    use sw8_tests::{KillOnDrop, alive, signal, wait_for};
    let dir = TempDir::new();
    let (mut pty, journal) = start(&dir);
    let pid: u32 = pty.expect("READY pid=").parse().unwrap();
    pty.send("stubborn\r");
    pty.expect("STUBBORN");
    pty.send("spawn\r");
    let background: u32 = pty.expect("SPAWNED pid=").parse().unwrap();
    let background_guard = KillOnDrop(background);
    for pid in [pid, background] {
        signal("-HUP", pid);
        signal("-TERM", pid);
    }
    let tick = journal.last_tick();
    wait_for("ticks after SIGHUP and SIGTERM", || (journal.last_tick() > tick + 2).then_some(()));
    assert!(alive(background), "the child inherits the ignored signals");
    drop(background_guard);
    wait_for("the background child ends", || (!alive(background)).then_some(()));
}
