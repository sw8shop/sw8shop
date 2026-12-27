//! A link over a stand-in for `ssh`: a script that runs the built `sw8shop peer serve` of a disposable
//! home. No network, no ssh settings and no account.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixStream,
    },
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    time::{Duration, Instant, SystemTime},
};
use sw8_peer::{Link, LinkState, SshTarget};
use sw8_protocol::{
    DraftId, ProjectId, Size, TerminalId,
    client::{Action, AttachMode, ErrorCode, Event, Hello, Lacks, Project, Reply, Request, Terminal},
    frame::{self, Frame, Kind},
    local_id,
};
use sw8_tests::{Instance, alive, sw8shop, wait_for};
use uuid::Uuid;

const SIZE: Size = Size { cols: 80, rows: 24 };
const ROBOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../sw8shop/tests/robot");

/// What the stand-in does depends on the target. Like a real ssh command, it has only the system in its
/// PATH. Only the first connection logs in, and the others need it.
const SSH: &str = r#"#!/bin/sh
export HOME="$HOME_DIR" SW8SHOP_HOME="$HOME_DIR" PATH=/usr/bin:/bin
for last; do
  target=$before; before=$last
  case "$last" in ControlPath=*) control=${last#ControlPath=} ;; esac
done
[ "$1" = -G ] && { echo "hostname $last.local"; echo "port 22"; exit; }
echo "$*" >> "$HOME_DIR/ssh-args"
case "$*" in
*ControlMaster=yes*) echo $$ > "$control" ;;
*ControlPath=none*) ;;
*) kill -0 "$(cat "$control")" || exit 255 ;;
esac
case "$target" in
work) echo $$ >> "$HOME_DIR/pids"; exec /bin/sh -c "$last" ;;
loud) echo "Welcome to the studio"; exec /bin/sh -c "$last" ;;
hostkey) echo "Host key verification failed." >&2; exit 255 ;;
login) echo "me@studio: Permission denied (publickey)." >&2; exit 255 ;;
missing) rm "$HOME/.local/bin/sw8shop"; exec /bin/sh -c "$last" ;;
offline) printf 'ssh: connect to host studio port 22: \033[31mConnection refused\n' >&2; exit 255 ;;
home) case "$*" in
  *"HostName=studio.ts.net -o HostKeyAlias=home.local "*) exec /bin/sh -c "$last" ;;
  *HostName=stranger*) echo "Host key verification failed." >&2; exit 255 ;;
  *) echo "ssh: Could not resolve hostname home.local: nodename nor servname provided" >&2; exit 255 ;;
  esac ;;
hang) sleep 300 & echo $! > "$HOME_DIR/child.pid"; echo $$ > "$HOME_DIR/ssh.pid"; wait ;;
esac
"#;

struct Studio {
    sw8: Instance,
    id: Uuid,
    project: ProjectId,
}

fn studio() -> Studio {
    let mut s = without_projects();
    let folder = s.sw8.home().0.join("project");
    let create = ["project", "create", "project", "--path", folder.to_str().unwrap()];
    s.project = s.sw8.json::<Project>(&create).id;
    s.sw8.ok(&["project", "on", "project"]);
    s
}

fn without_projects() -> Studio {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    let home = sw8.home().0;
    let id = local_id(&sw8.home().instance_id()).unwrap();
    fs::create_dir_all(home.join(".local/bin")).unwrap();
    symlink(sw8shop(), home.join(".local/bin/sw8shop")).unwrap();
    fs::write(home.join("ssh"), SSH.replace("$HOME_DIR", home.to_str().unwrap())).unwrap();
    fs::set_permissions(home.join("ssh"), fs::Permissions::from_mode(0o755)).unwrap();
    Studio { sw8, id, project: ProjectId::nil() }
}

impl Studio {
    fn link(&self, target: &str, expected: Option<Uuid>) -> (Link, Receiver<LinkState>) {
        self.link_at(target, &[], expected)
    }

    fn link_at(&self, target: &str, hosts: &[&str], expected: Option<Uuid>) -> (Link, Receiver<LinkState>) {
        let hosts = hosts.iter().map(|host| host.to_string()).collect();
        let target = SshTarget::new(target).unwrap().with_program(self.sw8.home().0.join("ssh"));
        let (tell, states) = channel();
        let link = Link::open(target, hosts, expected, move |state| drop(tell.send(state)));
        assert_eq!(next(&states), LinkState::Connecting);
        (link, states)
    }

    fn up(&self) -> (Link, Receiver<LinkState>) {
        let (link, states) = self.link("work", Some(self.id));
        assert_eq!(next(&states), LinkState::Up { id: self.id, host: "work".into() });
        (link, states)
    }

    fn cat(&self) -> TerminalId {
        let project = self.project.to_string();
        self.sw8.json::<Terminal>(&["terminal", "start", "--project", &project, "--", "/bin/cat"]).id
    }

    fn logins(&self) -> usize {
        let args = fs::read_to_string(self.sw8.home().0.join("ssh-args")).unwrap_or_default();
        args.lines().filter(|line| line.contains("ControlMaster=yes")).count()
    }

    fn pid(&self, file: &str) -> u32 {
        let file = self.sw8.home().0.join(file);
        wait_for("a pid", || fs::read_to_string(&file).ok()?.trim().parse().ok())
    }
}

fn next(states: &Receiver<LinkState>) -> LinkState {
    states.recv_timeout(Duration::from_secs(20)).expect("no change of the link")
}

/// The client protocol, as over the local socket.
struct Client(UnixStream);

impl Client {
    fn new(stream: UnixStream) -> Client {
        stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut client = Client(stream);
        client.send(&Hello::default());
        assert!(matches!(client.reply(), Reply::Daemon(_)));
        client
    }
    fn send(&mut self, message: &impl serde::Serialize) {
        frame::write(&mut self.0, &Frame::json(message)).unwrap();
    }
    fn reply(&mut self) -> Reply {
        frame::read(&mut self.0).unwrap().expect("closed").parse().unwrap()
    }
    fn ask(&mut self, request: &Request) -> Reply {
        self.send(request);
        self.reply()
    }
    fn attach(&mut self, terminal: TerminalId, mode: AttachMode) -> Reply {
        self.ask(&Request::Attach { terminal, mode, size: SIZE })
    }
    fn types(&mut self, text: &str) {
        frame::write(&mut self.0, &Frame { kind: Kind::Bytes, payload: text.into() }).unwrap();
    }
    /// Reads until the output has the text, and gives all of it.
    fn sees(&mut self, text: &str) -> String {
        let mut seen = String::new();
        while !seen.contains(text) {
            let frame = frame::read(&mut self.0).unwrap().expect("closed");
            if frame.kind != Kind::Json {
                seen += &String::from_utf8_lossy(&frame.payload);
            }
        }
        seen
    }
}

#[test]
fn one_login_carries_everything() {
    let s = studio();
    let (link, _states) = s.up();
    let mut client = Client::new(link.connector().connect().unwrap());
    let Reply::Projects(projects) = client.ask(&Request::ProjectList) else { panic!() };
    assert_eq!(projects[0].id, s.project);
    for own in [
        Request::DaemonStop,
        Request::Peers,
        Request::AddonInstall { path: "/tmp".into(), agreed: None, addon: None },
        Request::TerminalStart { project: s.project, argv: vec!["/bin/cat".into()], size: SIZE },
    ] {
        let Reply::Error(e) = client.ask(&own) else { panic!("{own:?}") };
        assert_eq!(
            (e.code, e.message.contains("from another one")),
            (ErrorCode::InvalidRequest, true),
            "{own:?}"
        );
    }
    assert_eq!(client.ask(&Request::TerminalList), Reply::Terminals(vec![]));

    let terminal = s.cat();
    assert!(matches!(client.attach(terminal, AttachMode::Control), Reply::Attached(_)));
    client.types("hello\r");
    client.sees("hello\r\nhello");
    client.send(&Action::Submit { seq: 7, text: "sent\r".into() });
    loop {
        let frame = frame::read(&mut client.0).unwrap().unwrap();
        if frame.kind == Kind::Json
            && frame.parse::<Event>().unwrap() == (Event::Submitted { seq: 7, refused: None })
        {
            break;
        }
    }
    let mut other = Client::new(link.connector().connect().unwrap());
    let Reply::Error(e) = other.attach(terminal, AttachMode::Control) else { panic!() };
    assert_eq!(e.code, ErrorCode::Controlled);
    assert!(matches!(other.attach(terminal, AttachMode::Take), Reply::Attached(_)));
    other.sees("sent");
    // The heartbeats of an idle client keep its control.
    std::thread::sleep(Duration::from_secs(14));
    other.types("later\r");
    other.sees("later\r\nlater");
    assert_eq!(s.logins(), 1);

    let args = fs::read_to_string(s.sw8.home().0.join("ssh-args")).unwrap();
    for line in args.lines() {
        for option in ["-T -a -x", "BatchMode=yes", "StrictHostKeyChecking=yes", "ClearAllForwardings=yes"] {
            assert!(line.contains(option), "{line}");
        }
        assert!(line.contains(" -- work ") && line.contains("ControlPath=/tmp/sw8-ssh-"), "{line}");
        assert_eq!(line.contains("ControlMaster=no"), line.contains("ProxyCommand=false"), "{line}");
    }

    let connector = link.connector();
    let mut alone = Client::new(connector.connect_alone().unwrap());
    assert!(matches!(alone.ask(&Request::ProjectList), Reply::Projects(_)));
    let args = fs::read_to_string(s.sw8.home().0.join("ssh-args")).unwrap();
    assert!(args.lines().last().unwrap().contains("ControlPath=none"), "{args}");
    drop(alone);
    drop(link);
    assert!(connector.connect().is_err());
    // On the other computer everything goes on.
    assert_eq!(s.sw8.json::<Vec<Terminal>>(&["terminal", "ls"])[0].id, terminal);
}

#[test]
fn addons_and_updates_of_the_computer_need_no_project() {
    let s = without_projects();
    let (link, _states) = s.up();
    let mut client = Client::new(link.connector().connect().unwrap());
    assert_eq!(client.ask(&Request::ProjectList), Reply::Projects(vec![]));
    assert_eq!(client.ask(&Request::AddonPackages), Reply::AddonPackages(vec![]));
    let open = Request::AddonSetupOpen { addon: "unknown".into(), local: false };
    let Reply::Error(e) = client.ask(&open) else { panic!() };
    assert_eq!(e.code, ErrorCode::NotFound, "from the daemon, not from the filter");
    // No check runs, so no updater runs, and the automatic mode stays off.
    let Reply::Update(update) = client.ask(&Request::UpdateStatus) else { panic!() };
    assert!(!update.running && !update.auto, "{update:?}");
    let Reply::Error(e) = client.ask(&Request::UpdateInstall { version: "99.0.0".into(), when: None }) else {
        panic!()
    };
    assert_eq!(e.code, ErrorCode::Conflict, "from the daemon, not from the filter");
    assert!(matches!(client.ask(&Request::UpdateAuto { on: false }), Reply::Update(u) if !u.auto));
}

/// Its setup agent never starts, so nothing is paid.
#[test]
fn a_draft_lives_on_the_other_computer() {
    let s = without_projects();
    s.sw8.ok(&["addon", "install", "--yes", ROBOT]);
    let (link, _states) = s.up();
    let mut client = Client::new(link.connector().connect().unwrap());
    let draft = DraftId::new_v4();
    let save = Request::DraftSave {
        draft,
        provider: "robot".into(),
        model: None,
        effort: None,
        text: "An idea".into(),
    };
    let Reply::Draft(saved) = client.ask(&save) else { panic!() };
    assert!(saved.agent.is_some(), "{saved:?}");
    let Reply::Drafts(all) = client.ask(&Request::Drafts) else { panic!() };
    assert_eq!(all.iter().map(|d| d.draft).collect::<Vec<_>>(), [draft]);
    assert_eq!(client.ask(&Request::ProjectList), Reply::Projects(vec![]), "its project is hidden");
    let Reply::Draft(read) = client.ask(&Request::DraftRead { draft }) else { panic!() };
    assert_eq!(read.unsent, "An idea");
    // Only the setup agent on that computer proposes.
    let propose = Request::DraftPropose { draft: Some(Uuid::nil()), proposal: serde_json::json!({}) };
    let Reply::Error(e) = client.ask(&propose) else { panic!() };
    assert!(e.message.contains("from another one"), "the filter refuses it: {e:?}");
    assert!(matches!(client.ask(&Request::DraftDelete { draft }), Reply::Text(_)));
    assert_eq!(client.ask(&Request::Drafts), Reply::Drafts(vec![]));
    let Reply::Error(e) = client.ask(&Request::DraftRead { draft }) else { panic!() };
    assert_eq!(e.code, ErrorCode::NotFound);
}

#[test]
fn a_cut_connection_comes_back_with_the_screen_and_repeats_nothing() {
    let s = studio();
    let (link, states) = s.up();
    let terminal = s.cat();
    let mut client = Client::new(link.connector().connect().unwrap());
    assert!(matches!(client.attach(terminal, AttachMode::Control), Reply::Attached(_)));
    client.types("once\r");
    client.sees("once\r\nonce");
    for pid in fs::read_to_string(s.sw8.home().0.join("pids")).unwrap().lines() {
        sw8_tests::signal("-KILL", pid.parse().unwrap());
    }
    assert!(matches!(next(&states), LinkState::Down { retrying: true, .. }));
    assert_eq!(next(&states), LinkState::Connecting);
    assert_eq!(next(&states), LinkState::Up { id: s.id, host: "work".into() });
    let mut end = vec![];
    assert!(client.0.read_to_end(&mut end).is_ok(), "the old connection ended");

    let mut client = Client::new(link.connector().connect().unwrap());
    assert!(matches!(client.attach(terminal, AttachMode::Control), Reply::Attached(_)));
    client.types("again\r");
    let screen = client.sees("again\r\nagain");
    assert_eq!(screen.matches("once").count(), 2, "one typed and one answered: {screen:?}");
    assert_eq!(s.logins(), 2);
}

#[test]
fn each_failure_has_its_reason() {
    let s = studio();
    let mut logins = 0;
    for (target, expected) in
        [("hostkey", Lacks::HostKey), ("login", Lacks::Login), ("missing", Lacks::NotInstalled)]
    {
        let (link, states) = s.link(target, None);
        for _ in 0..2 {
            let LinkState::Down { error, missing, retrying, .. } = next(&states) else { panic!("{target}") };
            assert_eq!((missing.map(|m| m.what), retrying), (Some(expected), false), "{target}: {error}");
            assert!(link.connector().connect().is_err());
            assert!(states.recv_timeout(Duration::from_millis(1500)).is_err(), "it waits for the user");
            link.retry();
            assert_eq!(next(&states), LinkState::Connecting);
        }
        next(&states);
        logins += 3;
        assert_eq!(s.logins(), logins);
    }
    symlink(sw8shop(), s.sw8.home().0.join(".local/bin/sw8shop")).unwrap();

    let (_offline, states) = s.link("offline", None);
    for _ in 0..2 {
        let LinkState::Down { error, retrying: true, unreachable: false, missing } = next(&states) else {
            panic!()
        };
        assert_eq!(missing.unwrap().what, Lacks::NoAnswer);
        assert!(error.contains("Connection refused") && !error.contains('\x1b'), "{error:?}");
        assert_eq!(next(&states), LinkState::Connecting);
    }
    for (target, expected, text) in
        [("loud", None, "shell profile"), ("work", Some(Uuid::new_v4()), "Another")]
    {
        let (link, states) = s.link(target, expected);
        let LinkState::Down { error, retrying: false, .. } = next(&states) else { panic!("{target}") };
        assert!(error.contains(text), "{error}");
        assert!(link.connector().connect().is_err());
    }
}

#[test]
fn a_computer_is_found_at_any_of_its_addresses() {
    let s = studio();
    // At home a stranger's computer can have its address, and only the key tells.
    let (link, states) = s.link_at("home", &["stranger.local", "-oProxyCommand=x"], Some(s.id));
    let LinkState::Down { retrying: true, unreachable: true, .. } = next(&states) else { panic!() };
    link.set_hosts(vec!["stranger.local".into(), "studio.ts.net".into()]);
    link.retry();
    let up = loop {
        match next(&states) {
            LinkState::Up { id, host } => break (id, host),
            state => assert!(!matches!(state, LinkState::Down { unreachable: false, .. }), "{state:?}"),
        }
    };
    assert_eq!(up, (s.id, "studio.ts.net".into()));
    Client::new(link.connector().connect().unwrap());
    Client::new(link.connector().connect_alone().unwrap());
}

#[test]
fn a_login_that_goes_ends_every_connection() {
    let s = without_projects();
    let (link, states) = s.up();
    let mut client = Client::new(link.connector().connect().unwrap());
    let own = Request::LoginRemove { key: "AAAA".into() };
    let Reply::Error(e) = client.ask(&own) else { panic!() };
    assert!(e.message.contains("from another one"), "{e:?}");
    // What the daemon does when it took a line away.
    fs::write(s.sw8.home().login_removed(), "x").unwrap();
    assert!(matches!(next(&states), LinkState::Down { retrying: true, .. }));
    let mut end = vec![];
    assert!(client.0.read_to_end(&mut end).is_ok(), "the open channel ended too");
    // One that may still log in comes back.
    assert_eq!(next(&states), LinkState::Connecting);
    assert_eq!(next(&states), LinkState::Up { id: s.id, host: "work".into() });
}

#[test]
fn an_older_connection_serves_no_more_after_a_removal() {
    let s = without_projects();
    let home = s.sw8.home();
    let sshd = home.0.join("sshd");
    fs::write(&sshd, format!("#!/bin/sh\n'{}' peer serve\n:\n", sw8shop().display())).unwrap();
    let removed = fs::File::create(home.login_removed()).unwrap();
    let hello = Frame::json(&serde_json::json!({ "protocol": 2, "to": s.id })).encode();
    for (ago, serves) in [(60, true), (0, false)] {
        removed.set_modified(SystemTime::now() - Duration::from_secs(ago)).unwrap();
        let mut command = Command::new("/bin/sh");
        command.arg(&sshd).env("SW8SHOP_HOME", &home.0).stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut server = Serve(command.stderr(Stdio::null()).spawn().unwrap());
        let _ = server.0.stdin.take().unwrap().write_all(&hello);
        let mut out = vec![];
        server.0.stdout.take().unwrap().read_to_end(&mut out).unwrap();
        assert_eq!(!out.is_empty(), serves, "{}", String::from_utf8_lossy(&out));
        assert_eq!(server.0.wait().unwrap().success(), serves, "the connection itself ends too");
    }
}

#[test]
fn a_drop_ends_a_silent_ssh_with_all_its_processes() {
    let s = studio();
    let (link, _states) = s.link("hang", None);
    let pids = [s.pid("ssh.pid"), s.pid("child.pid")];
    let start = Instant::now();
    drop(link);
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    for pid in pids {
        wait_for("it ends", || (!alive(pid)).then_some(()));
    }
}

#[test]
fn only_a_plain_target_is_accepted() {
    for good in ["studio", "me@studio.local", "ssh://me@studio:2222", "me@fe80::1%en0", " studio "] {
        assert_eq!(SshTarget::new(good).unwrap().as_str(), good.trim());
    }
    for bad in [
        "",
        " ",
        "-oProxyCommand=x",
        "me@-oProxyCommand",
        "-me@studio",
        "ssh://-me@studio",
        "ssh://me@-studio",
        "a b",
        "a\nb",
        "a;b",
        "$(a)",
        "`a`",
        "a'b",
        "ssh://me@[fe80::1]:22",
    ] {
        assert!(SshTarget::new(bad).is_err(), "{bad:?}");
    }
}

struct Serve(Child);

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs the built `sw8shop peer serve` and writes this to it.
fn serve(s: &Studio, input: &[Vec<u8>]) -> Serve {
    let mut serve = Command::new(sw8shop());
    serve.args(["peer", "serve"]).env("SW8SHOP_HOME", s.sw8.home().0);
    let mut child = serve.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    for bytes in input {
        // It can have ended already.
        let _ = child.stdin.as_mut().unwrap().write_all(bytes);
    }
    Serve(child)
}

#[test]
fn a_silent_client_loses_its_control() {
    let s = studio();
    let terminal = s.cat();
    let hello = Frame::json(&serde_json::json!({ "protocol": 2, "to": s.id })).encode();
    let attach = Request::Attach { terminal, mode: AttachMode::Control, size: SIZE };
    let client = Frame::json(&Hello::default()).encode();
    let _gone = serve(&s, &[hello.clone(), client, Frame::json(&attach).encode()]);
    let controlled = || s.sw8.json::<Vec<Terminal>>(&["terminal", "ls"])[0].controlled;
    wait_for("control", || controlled().then_some(()));
    wait_for("no control", || (!controlled()).then_some(()));

    // Without a greeting, and for another computer, there is no way to the daemon.
    let off = Frame::json(&Request::ProjectOff { project: s.project }).encode();
    let wrong = Frame::json(&serde_json::json!({ "protocol": 2, "to": Uuid::new_v4() })).encode();
    for input in [
        vec![b"GET / HTTP/1.1\r\n\r\n".to_vec()],
        vec![off.clone()],
        vec![wrong, off.clone()],
        vec![hello, off],
    ] {
        let mut serve = serve(&s, &input);
        drop(serve.0.stdin.take());
        let mut out = vec![];
        serve.0.stdout.take().unwrap().read_to_end(&mut out).unwrap();
        assert!(!String::from_utf8_lossy(&out).contains("\"project\""));
    }
    assert_eq!(s.sw8.json::<Vec<Terminal>>(&["terminal", "ls"]).len(), 1, "nothing was switched off");
}
