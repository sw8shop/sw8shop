//! Updates of a computer from a signed test source. The daemon gets a private HOME, so no update reaches
//! the real one.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use std::{path::Path, process::Command};
use sw8_protocol::client::{self, CliWhen, ErrorCode, Hello, HelloFrom, Reply, Request, Update};
use sw8_tests::{Instance, Wire, alive, sw8shop, wait_for};

const FEED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../packaging/feed.sh");
const ROBOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/robot");
/// The CLI of the test source is this build.
const INSTALLED: &str = concat!("installed sw8shop ", env!("CARGO_PKG_VERSION"));

/// The test source of version 99.0.0, whose official addons are these folders.
fn feed(sw8: &Instance, addons: &[&Path]) {
    let made = Command::new("/bin/sh")
        .arg(FEED)
        .args([&sw8.home().0.join("feed"), Path::new("99.0.0"), &sw8shop(), &sw8.home().0])
        .args(addons)
        .status()
        .unwrap();
    assert!(made.success());
}

/// Starts the daemon with a HOME of its own, where the updater installs.
fn start(sw8: &Instance) {
    let home = sw8.home().0.join("h");
    std::fs::create_dir(&home).unwrap();
    let start = sw8
        .command(&["project", "ls"])
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SW8SHOP_DISCOVERY", "off")
        // A test build counts as an own build, which does not update itself.
        .env("SW8SHOP_TEST_OFFICIAL", "1")
        .output()
        .unwrap();
    assert!(start.status.success(), "{start:?}");
}

fn ask(sw8: &Instance, request: Request) -> Result<Update, ErrorCode> {
    let mut wire = Wire::connect(&sw8.home().daemon_socket());
    wire.send(&HelloFrom { hello: Hello::default(), terminal: None });
    assert!(matches!(wire.message(), Reply::Daemon(_)));
    wire.send(&request);
    match wire.message() {
        Reply::Update(update) => Ok(update),
        Reply::Error(e) => Err(e.code),
        other => panic!("{other:?}"),
    }
}

/// The agent x of the project p, once it runs.
fn x_runs(sw8: &Instance) -> Option<client::Agent> {
    let x = sw8.json::<Vec<client::Agent>>(&["agent", "ls"]).remove(0);
    (x.state == client::AgentState::Running).then_some(x)
}

/// The project p with the robot's agent x, on.
fn project_with_x(sw8: &Instance) -> std::path::PathBuf {
    let project = sw8.home().0.join("p");
    std::fs::create_dir(&project).unwrap();
    sw8.ok(&["project", "create", "p", "--path", project.to_str().unwrap()]);
    sw8.ok(&["addon", "enable", "robot", "--project", "p"]);
    sw8.ok(&["agent", "add", "x", "--project", "p", "--provider", "robot"]);
    sw8.ok(&["project", "on", "p"]);
    wait_for("x runs", || x_runs(sw8));
    project
}

/// The next daemon, once the run that stopped this one has ended.
fn after_install(sw8: &Instance, generation: u64) -> (u64, Update) {
    let next = wait_for("the next daemon", || {
        let out = sw8.run(&["--json", "daemon", "status"]);
        let status: client::Daemon = serde_json::from_slice(&out.stdout).ok()?;
        (status.generation > generation).then_some(status.generation)
    });
    let update = wait_for("the end of the run", || {
        Some(ask(sw8, Request::UpdateStatus).unwrap()).filter(|u| !u.running)
    });
    (next, update)
}

#[test]
fn a_computer_updates_itself_from_its_signed_source() {
    let sw8 = Instance::new();
    feed(&sw8, &[]);
    start(&sw8);
    let home = sw8.home().0.join("h");
    let first = sw8.daemon().generation;

    let update = ask(&sw8, Request::UpdateStatus).unwrap();
    assert_eq!((&update.version[..], update.running), (env!("CARGO_PKG_VERSION"), false));
    assert_eq!((update.result, update.auto), (None, false));
    let install = |version: &str| ask(&sw8, Request::UpdateInstall { version: version.into(), when: None });
    let checked = wait_for("the check by itself, without the automatic mode", || {
        Some(ask(&sw8, Request::UpdateStatus).unwrap()).filter(|u| u.checked.is_some())
    });
    assert_eq!((checked.available.as_deref(), checked.protocol), (Some("99.0.0"), Some(99)));
    assert!(!checked.running && !checked.when_idle, "it installs nothing");
    assert_eq!(install("98.0.0"), Err(ErrorCode::Conflict), "only what the check found");

    // The automatic mode waits for open terminals, a click does not. An update ends every terminal.
    sw8.start_fake_agent(50);
    assert!(ask(&sw8, Request::UpdateAuto { on: true }).unwrap().waiting);
    // Off, so that the next daemon does not install again before this test starts a terminal there.
    assert!(!ask(&sw8, Request::UpdateAuto { on: false }).unwrap().auto);
    assert!(install("99.0.0").unwrap().running);
    let (second, update) = after_install(&sw8, first);
    assert_eq!((update.result.as_deref(), update.failed), (Some(INSTALLED), false));
    assert!(home.join(".local/bin/sw8shop").is_file());
    assert_eq!(sw8.terminals(), [], "an update ends every terminal");

    let terminal = sw8.start_fake_agent(50);
    assert!(ask(&sw8, Request::UpdateAuto { on: true }).unwrap().auto);
    let waiting = wait_for("the automatic check", || {
        Some(ask(&sw8, Request::UpdateStatus).unwrap()).filter(|u| u.available.is_some())
    });
    assert!(waiting.waiting && waiting.auto, "{waiting:?}");
    sw8.ok(&["terminal", "kill", &terminal.id.to_string()]);
    let (_, update) = after_install(&sw8, second);
    assert_eq!((update.result.as_deref(), update.failed, update.auto), (Some(INSTALLED), false, true));
    // The source still offers 99.0.0, so the next daemon would install it again a few seconds after this run.
    // Holding the lock of a run keeps it from that.
    let lock = std::fs::File::options().write(true).open(sw8.home().0.join("update/lock")).unwrap();
    lock.lock().unwrap();
    assert_eq!(sw8.ok(&["settings", "auto-update", "off"]), "off\n");
    let status = sw8.ok(&["update", "--check"]);
    assert!(status.contains("automatic updates off") && status.contains(INSTALLED), "{status}");
}

/// The official addons of an update come before its agents, so each agent starts once, on them.
#[test]
fn after_an_update_each_agent_starts_once_on_the_new_addons() {
    let sw8 = Instance::new();
    feed(&sw8, &[Path::new(ROBOT)]);
    start(&sw8);
    sw8.ok(&["addon", "install", "robot"]);
    let project = project_with_x(&sw8);

    let newer = sw8.home().0.join("newer");
    assert!(Command::new("/bin/cp").arg("-R").arg(ROBOT).arg(&newer).status().unwrap().success());
    let manifest = newer.join("sw8shop-addon.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replacen("version = \"1.0.0\"", "version = \"1.1.0\"", 1)).unwrap();
    feed(&sw8, &[&newer]);
    let first = sw8.daemon().generation;
    assert_eq!(ask(&sw8, Request::UpdateCheck).unwrap().available.as_deref(), Some("99.0.0"));
    // An agent that works holds it, until its turn ends.
    sw8.ok(&["agent", "prompt", "x", "silent", "--project", "p"]);
    sw8.ok(&["agent", "wait", "x", "--until", "working", "--project", "p"]);
    let install = |when| {
        let update = ask(&sw8, Request::UpdateInstall { version: "99.0.0".into(), when }).unwrap();
        let busy: Vec<_> = update.busy.into_iter().map(|b| b.name).collect();
        (update.running, update.when_idle, busy)
    };
    let busy = vec!["p/x".to_string()];
    assert_eq!(install(None), (false, false, busy.clone()));
    assert_eq!(install(Some(CliWhen::Idle)), (false, true, busy.clone()));
    assert!(!ask(&sw8, Request::UpdateCancel).unwrap().when_idle);
    assert_eq!(install(Some(CliWhen::Idle)), (false, true, busy));
    std::fs::write(project.join("go"), "").unwrap();
    let (_, update) = after_install(&sw8, first);
    assert_eq!((update.result.as_deref(), update.failed), (Some(INSTALLED), false));

    let x = wait_for("x runs again", || x_runs(&sw8));
    let robot: Vec<client::AddonPackage> = sw8.json(&["addon", "ls"]);
    let newest = robot.iter().flat_map(|a| &a.releases).find(|r| r.version == "1.1.0").expect("1.1.0");
    let terminal = sw8.terminals().into_iter().find(|t| Some(t.id) == x.terminal).unwrap();
    assert!(terminal.argv[0].contains(&newest.release), "{:?}", terminal.argv);
    assert_eq!(x.next_version, None);
    let starts = std::fs::read_to_string(project.join("starts")).unwrap();
    assert_eq!(starts.lines().count(), 2, "once before the update and once after it: {starts}");
}

/// While an update runs, any daemon that starts waits with its agents, also one that the window starts
/// in the middle of the update. After a crash or a restart of the Mac during an update nothing waits,
/// although the log of the update has no end.
#[test]
fn a_daemon_waits_with_its_agents_only_while_an_update_runs() {
    let sw8 = Instance::new();
    sw8.ok(&["addon", "install", "--yes", ROBOT]);
    project_with_x(&sw8);
    sw8.ok(&["daemon", "stop"]);
    let update = sw8.home().0.join("update");
    std::fs::create_dir_all(&update).unwrap();
    std::fs::write(update.join("log"), "Downloading sw8shop 99.0.0\n").unwrap();
    let lock = std::fs::File::create(update.join("lock")).unwrap();
    lock.lock().unwrap();

    sw8.ok(&["project", "ls"]);
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(x_runs(&sw8), None, "the update runs");
    // It ends when it is stopped, and the next one waits again.
    let pid = sw8.json::<serde_json::Value>(&["daemon", "status"])["pid"].as_u64().unwrap() as u32;
    sw8.ok(&["daemon", "stop"]);
    wait_for("the waiting daemon ends", || (!alive(pid)).then_some(()));
    sw8.ok(&["project", "ls"]);
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(x_runs(&sw8), None, "the update still runs");
    drop(lock);
    wait_for("x runs once the update ended", || x_runs(&sw8));

    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    wait_for("x runs at once", || x_runs(&sw8));
    assert!(ask(&sw8, Request::UpdateStatus).unwrap().running, "the log still looks like a running update");
}
