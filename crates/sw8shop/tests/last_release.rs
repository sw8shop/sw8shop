//! The last release and this build work together. `scripts/ci.sh` runs this with `SW8SHOP_LAST`, the program of
//! `scripts/last-release.sh`. The other direction, this client with the daemon of the last release, are the
//! tests of `crates/peer/tests/ssh.rs` and `computer.rs` of the client with it as `SW8SHOP_BIN`.
//! The robot is a shell script, so it runs on macOS only.
#![cfg(unix)]

use std::{
    io::Write,
    process::{Command, Stdio},
};
use sw8_protocol::{
    client::{Agent, Reply},
    frame::{self, Frame, Kind},
};
use sw8_tests::{Instance, sw8shop};

const ROBOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/robot");

#[test]
#[ignore = "needs SW8SHOP_LAST"]
fn the_last_release_uses_this_daemon() {
    let last = std::env::var_os("SW8SHOP_LAST").expect("SW8SHOP_LAST");
    let sw8 = Instance::new();
    sw8.ok(&["addon", "install", "--yes", ROBOT]);
    let home = sw8.home().0;
    let old = |args: &[&str]| {
        let mut command = Command::new(&last);
        command.args(args).env("SW8SHOP_HOME", &home);
        let out = command.env_remove("SW8SHOP_TERMINAL").env_remove("SSH_CONNECTION").output().unwrap();
        assert!(out.status.success(), "the last release {args:?}: {out:?}");
        out.stdout
    };
    let folder = home.join("p");
    old(&["project", "create", "p", "--path", folder.to_str().unwrap()]);
    old(&["addon", "enable", "robot", "--project", "p"]);
    old(&["agent", "add", "x", "--project", "p", "--provider", "robot"]);
    old(&["project", "on", "p"]);
    old(&["agent", "wait", "x", "--project", "p", "--until", "idle"]);
    let done = old(&["--json", "agent", "prompt", "x", "remember swift", "--wait", "--project", "p"]);
    assert_eq!(serde_json::from_slice::<Agent>(&done).unwrap().turns, 1);
    for list in [
        &["project", "ls"][..],
        &["agent", "ls"],
        &["agent", "update-cli"],
        &["addon", "ls"],
        &["terminal", "ls"],
        &["machine", "ls"],
        &["settings", "auto-update", "off"],
        &["update", "--cancel"],
    ] {
        old(&[&["--json"], list].concat());
    }

    // The same from another computer. The bytes are those of sw8shop 0.1.22: what sees an old computer and
    // updates it keeps this form.
    let mut serve = Command::new(sw8shop());
    serve.args(["peer", "serve"]).env("SW8SHOP_HOME", &home).env_remove("SW8SHOP_TERMINAL");
    let mut serve = serve.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let (mut to, mut from) = (serve.stdin.take().unwrap(), serve.stdout.take().unwrap());
    let mut send = |json: &str| {
        frame::write(&mut to, &Frame { kind: Kind::Json, payload: json.into() }).unwrap();
        to.flush().unwrap();
    };
    let mut answer = || frame::read(&mut from).unwrap().expect("an answer");
    send(r#"{"protocol":2,"to":null}"#);
    assert!(String::from_utf8(answer().payload).unwrap().contains("welcome"));
    send(r#"{"protocol":15}"#);
    assert!(matches!(answer().parse().unwrap(), Reply::Daemon(daemon) if !daemon.version.is_empty()));
    // A request of a later version is refused alone.
    send(r#"{"method":"of_a_later_version","agent":1}"#);
    assert!(
        matches!(answer().parse().unwrap(), Reply::Error(e) if e.message.contains("Update sw8shop there"))
    );
    for request in [r#"{"method":"update_status"}"#, r#"{"method":"update_cancel"}"#] {
        send(request);
        assert!(matches!(answer().parse().unwrap(), Reply::Update(_)), "{request}");
    }
    send(r#"{"method":"update_install","version":"99.0.0","when":"idle"}"#);
    assert!(matches!(answer().parse().unwrap(), Reply::Error(e) if e.message.contains("check again")));
    drop(to);
    serve.wait().unwrap();
}
