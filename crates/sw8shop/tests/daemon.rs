//! Daemon lifecycle and projects, through the real executable.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, UdpSocket},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    process::{Command, Output, Stdio},
    time::Duration,
};
use sw8_protocol::{
    Home,
    client::{ErrorCode, Hello, Reply},
    frame::{self, Frame, Kind},
};
use sw8_tests::{KillOnDrop, TempDir, alive, wait_for};

const WAIT: Duration = Duration::from_secs(10);

struct Instance {
    home: Home,
    // Fields drop in order: first the daemon, then its folder.
    daemon: Option<KillOnDrop>,
    _dir: TempDir,
}

impl Instance {
    fn new() -> Instance {
        let dir = TempDir::new();
        let home = Home(dir.0.join("home"));
        // Each daemon looks for an update, and a test must not ask the public source.
        std::fs::create_dir_all(home.0.join("update")).unwrap();
        std::fs::write(home.0.join("update/url"), "file:///no-source").unwrap();
        Instance { home, daemon: None, _dir: dir }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sw8shop"));
        cmd.arg("--json").args(args).env("SW8SHOP_HOME", &self.home.0);
        cmd.env_remove("SW8SHOP_TERMINAL").env_remove("SSH_CONNECTION");
        cmd
    }

    fn output(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.output(args);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// The error code of a command that must fail.
    fn fails(&self, args: &[&str]) -> String {
        let out = self.output(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "errors go to stderr only");
        let error: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert!(!error["error"]["message"].as_str().unwrap().is_empty());
        error["error"]["code"].as_str().unwrap().to_owned()
    }

    /// Any command but `daemon status` and `daemon stop` starts it.
    fn start(&mut self) -> (u32, u64) {
        self.ok(&["project", "ls"]);
        let daemon = self.ok(&["daemon", "status"]);
        let pid = daemon["pid"].as_u64().unwrap() as u32;
        self.daemon = Some(KillOnDrop(pid));
        (pid, daemon["generation"].as_u64().unwrap())
    }

    /// `kill -9`
    fn crash(&mut self, pid: u32) {
        self.daemon = None;
        wait_for("the daemon is dead", || (!alive(pid)).then_some(()));
    }
}

#[test]
fn lifecycle_and_generation() {
    let mut i = Instance::new();
    // The daemon makes its home, private.
    std::fs::remove_dir_all(&i.home.0).unwrap();
    assert_eq!(i.fails(&["daemon", "status"]), "not_running");
    assert_eq!(i.fails(&["daemon", "stop"]), "not_running");
    // Neither a program in a terminal of sw8shop nor a command over SSH starts one.
    let message = |cmd: &mut Command| {
        let error: Value = serde_json::from_slice(&cmd.output().unwrap().stderr).unwrap();
        error["error"]["message"].as_str().unwrap().to_owned()
    };
    let mut in_terminal = i.command(&["terminal", "ls"]);
    in_terminal.env("SW8SHOP_TERMINAL", "8c3e4f9a-0000-4000-8000-000000000000");
    assert_eq!(message(&mut in_terminal), "the daemon is not running");
    let over_ssh =
        message(i.command(&["terminal", "ls"]).env("SSH_CONNECTION", "10.0.0.2 50000 10.0.0.1 22"));
    assert!(over_ssh.contains("start it on this computer"), "{over_ssh}");
    assert_eq!(i.fails(&["daemon", "status"]), "not_running");

    let (pid, generation) = i.start();
    assert_eq!(generation, 1);
    assert_eq!(i.ok(&["daemon", "status"])["pid"], pid);
    let mode = |p| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(i.home.0.clone()), 0o700);
    assert_eq!(mode(i.home.daemon_socket()), 0o600);
    assert_eq!(mode(i.home.database()), 0o600);

    // A second daemon changes nothing, and says so with its own exit code.
    let second = i.output(&["daemon", "run"]);
    assert_eq!(second.status.code(), Some(3), "{second:?}");
    assert!(String::from_utf8_lossy(&second.stderr).contains("already_running"), "{second:?}");
    assert_eq!(i.ok(&["daemon", "status"])["generation"], 1);

    // After `stop` the next start works at once, although this client never hangs up.
    let idle = UnixStream::connect(i.home.daemon_socket()).unwrap();
    assert_eq!(i.ok(&["daemon", "stop"]), "done");
    wait_for("the daemon ends", || (!alive(pid)).then_some(()));
    let (pid, generation) = i.start();
    assert_eq!(generation, 2);
    drop(idle);

    // A crash leaves the socket file behind.
    i.crash(pid);
    assert!(i.home.daemon_socket().exists());
    assert_eq!(i.fails(&["daemon", "status"]), "not_running");
    assert_eq!(i.start().1, 3);
}

#[test]
fn a_live_socket_is_not_removed() {
    let i = Instance::new();
    std::fs::create_dir_all(i.home.daemon_socket().parent().unwrap()).unwrap();
    let _other = UnixListener::bind(i.home.daemon_socket()).unwrap();
    assert_eq!(i.fails(&["daemon", "run"]), "internal");
    assert!(UnixStream::connect(i.home.daemon_socket()).is_ok());
}

#[test]
fn too_long_home_is_a_clear_error() {
    let mut i = Instance::new();
    i.home = Home(i.home.0.join("x".repeat(100)));
    let out = i.output(&["daemon", "run"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("too long for a socket path"));
}

#[test]
fn hello_is_checked() {
    let mut i = Instance::new();
    i.start();
    let wrong =
        [Frame::json(&Hello { protocol: 999, newest: None }), Frame { kind: Kind::Bytes, payload: vec![1] }];
    let expected =
        [(ErrorCode::UnsupportedProtocol, "Update it there"), (ErrorCode::InvalidRequest, "expected hello")];
    for (first, (code, text)) in wrong.iter().zip(expected) {
        let mut s = UnixStream::connect(i.home.daemon_socket()).unwrap();
        frame::write(&mut s, first).unwrap();
        let reply = frame::read(&mut s).unwrap().unwrap().parse().unwrap();
        assert!(matches!(reply, Reply::Error(e) if e.code == code && e.message.contains(text)));
        assert_eq!(frame::read(&mut s).unwrap(), None, "the daemon closes");
    }
}

/// It refuses this CLI's `Hello` as a daemon of another version does, and ends at SIGTERM.
const OTHER_VERSION: &str = r#"
import json, os, signal, socket, struct, sys
signal.signal(signal.SIGTERM, lambda *_: os._exit(0))
listener = socket.socket(socket.AF_UNIX)
listener.bind(sys.argv[1])
listener.listen()
kept = []
error = json.dumps({"error": {"code": "unsupported_protocol", "message": "another version"}}).encode()
while True:
    c, _ = listener.accept()
    header = c.recv(5)
    if len(header) == 5:
        c.recv(struct.unpack("<I", header[1:])[0])
        c.sendall(bytes([0]) + struct.pack("<I", len(error)) + error)
    kept.append(c)
"#;

#[test]
fn a_daemon_of_another_version_stops() {
    let i = Instance::new();
    std::fs::create_dir_all(i.home.daemon_socket().parent().unwrap()).unwrap();
    let mut other =
        Command::new("python3").args(["-c", OTHER_VERSION]).arg(i.home.daemon_socket()).spawn().unwrap();
    let _guard = KillOnDrop(other.id());
    wait_for("it listens", || UnixStream::connect(i.home.daemon_socket()).ok());
    assert_eq!(i.fails(&["daemon", "status"]), "unsupported_protocol");
    i.ok(&["daemon", "stop"]);
    wait_for("it ends", || other.try_wait().unwrap());
}

#[test]
fn projects_survive_a_crash() {
    let mut i = Instance::new();
    let (pid, _) = i.start();
    let folder = i.home.0.join("my app");
    std::fs::create_dir(&folder).unwrap();
    let folder = folder.to_str().unwrap();

    let a = i.ok(&["project", "create", "my app", "--path", folder]);
    assert_eq!(a["name"], "my app");
    // Another spelling of the same path, here relative and with a `..`.
    let out = i.command(&["project", "open", "../home/my app/"]).current_dir(&i.home.0).output().unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap(), a);

    let again = i.command(&["project", "create", "my app", "--path", folder]).output().unwrap();
    let again = String::from_utf8(again.stderr).unwrap();
    assert!(again.contains("my app") && again.contains("open already"), "{again}");
    assert_eq!(i.fails(&["project", "open", "/nonexistent/folder"]), "not_found");
    assert_eq!(i.fails(&["project", "open", i.home.database().to_str().unwrap()]), "invalid_request");

    i.crash(pid);
    i.start();
    assert_eq!(i.ok(&["project", "ls"]), Value::Array(vec![a]));
}

#[test]
fn the_skills_and_every_help_point_to_each_other() {
    let text = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_sw8shop")).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(text(&["--skill"]).starts_with("---\nname: sw8shop\n"));
    assert!(text(&["--skill", "draft"]).starts_with("---\nname: sw8shop-draft\n"));
    let agents =
        "Agents: skip this if the sw8shop skill is in your context. Otherwise run: sw8shop --skill\n";
    for help in [&["--help"][..], &["agent", "--help"], &["agent", "prompt", "--help"]] {
        assert!(text(help).ends_with(agents), "{help:?}");
    }
}

#[test]
fn commands_at_the_same_time_start_one_daemon() {
    let mut i = Instance::new();
    let all: Vec<_> = (0..4)
        .map(|_| i.command(&["project", "ls"]).stdout(std::process::Stdio::null()).spawn().unwrap())
        .collect();
    for mut command in all {
        assert!(command.wait().unwrap().success());
    }
    let (_, generation) = i.start();
    assert_eq!(generation, 1);
}

/// Only on 127.0.0.1: another address would make the firewall ask the user.
#[test]
fn the_relay_of_a_call_passes_packets_on_and_ends_with_its_starter() {
    let dir = TempDir::new();
    let file = dir.0.join("call.sock");
    let mut command = Command::new(env!("CARGO_BIN_EXE_sw8shop"));
    command.args(["daemon", "relay"]).arg(&file).env("SW8SHOP_HOME", &dir.0);
    let mut relay = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let _end = KillOnDrop(relay.id());
    let mut line = String::new();
    BufReader::new(relay.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let open: Vec<SocketAddr> = serde_json::from_str(&line).unwrap();
    assert_eq!(open.len(), 1);
    let mut program = UnixStream::connect(&file).unwrap();
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    for wait in [program.set_read_timeout(Some(WAIT)), client.set_read_timeout(Some(WAIT))] {
        wait.unwrap();
    }

    client.send_to(b"voice", open[0]).unwrap();
    let mut frame = [0; 38 + 5];
    program.read_exact(&mut frame).unwrap();
    let ours = client.local_addr().unwrap().port().to_be_bytes();
    let local = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 127, 0, 0, 1];
    let expected = [&[0, 5], &local[..], &ours, &local, &open[0].port().to_be_bytes(), b"voice"].concat();
    assert_eq!(frame[..], expected);

    // The answer goes back from the same address.
    program.write_all(&frame).unwrap();
    let mut packet = [0; 9];
    assert_eq!(client.recv_from(&mut packet).unwrap(), (5, open[0]));
    assert_eq!(&packet[..5], b"voice");

    drop(relay.stdin.take());
    wait_for("the end of the relay", || relay.try_wait().unwrap());
    assert!(!file.exists());
}
