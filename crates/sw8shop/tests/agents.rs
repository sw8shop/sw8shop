//! Addons and agent definitions, through the real executable.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Output,
    time::{Duration, Instant},
};
use sw8_protocol::{
    AgentId,
    client::{
        AddonPackage, AddonUse, Agent, AgentState, CallState, Chat, ChatMark, DictationState, FileState,
        Hello, MOST_COPIED, MessageBox, NoticeKind, Project, ProjectState, RecordingState, Reply, Request,
    },
};
use sw8_tests::{Instance, KillOnDrop, Wire, alive, code, wait_for};
use uuid::Uuid;

/// An addon with agents.
const ROBOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/robot");

fn setup() -> Instance {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    for name in ["a", "b"] {
        let folder = sw8.home().0.join(name);
        std::fs::create_dir(&folder).unwrap();
        sw8.ok(&["project", "create", name, "--path", folder.to_str().unwrap()]);
        sw8.ok(&["project", "on", name]);
    }
    sw8
}

/// The error code and the message.
fn fails(sw8: &Instance, args: &[&str]) -> (String, String) {
    let out = sw8.run(&[&["--json"], args].concat());
    let error: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    (code(&out), error["error"]["message"].as_str().unwrap().to_owned())
}

#[test]
fn an_addon_belongs_to_one_project() {
    let sw8 = setup();
    sw8.ok(&["addon", "install", "--yes", ROBOT]);
    let add = |project, name| {
        sw8.run(&["--json", "agent", "add", name, "--project", project, "--provider", "robot"])
    };
    assert_eq!(code(&add("a", "x")), "not_enabled");
    for _ in 0..2 {
        assert_eq!(sw8.json::<Vec<String>>(&["addon", "enable", "robot", "--project", "a"]), ["robot"]);
    }
    assert!(sw8.addons("b").is_empty());
    assert!(add("a", "x").status.success());
    assert_eq!(code(&add("a", "x")), "invalid_request", "the name exists");
    assert_eq!(code(&add("a", " ")), "invalid_request");
    assert_eq!(code(&add("b", "x")), "not_enabled");
    assert_eq!(code(&add("nowhere", "x")), "not_found");
    assert_eq!(code(&sw8.run(&["--json", "addon", "enable", "other", "--project", "a"])), "invalid_request");

    // Plain terminals need no addon.
    sw8.ok(&["terminal", "start", "--project", "b", "--", "/bin/cat"]);
}

#[test]
fn a_hundred_agents_are_only_records() {
    let sw8 = setup();
    sw8.ok(&["addon", "install", "--yes", ROBOT]);
    sw8.ok(&["addon", "enable", "robot", "--project", "a"]);
    // In a project that is on, they would start.
    sw8.ok(&["project", "off", "a"]);
    let added: Vec<Agent> = (0..100)
        .map(|n| sw8.json(&["agent", "add", &format!("agent-{n}"), "--project", "a", "--provider", "robot"]))
        .collect();
    assert!(added.iter().all(|a| a.state == AgentState::Stopped && a.terminal.is_none()));

    for _ in 0..2 {
        assert_eq!(sw8.json::<Vec<Agent>>(&["agent", "ls"]), added);
        assert_eq!(sw8.terminals(), []);
        // The operating system's view: the daemon and nothing else.
        let processes = sw8.processes();
        assert!(matches!(&processes[..], [(pid, _)] if *pid == sw8.daemon().pid), "{processes:?}");
        // The same after a restart.
        sw8.ok(&["daemon", "stop"]);
        sw8.ok(&["project", "ls"]);
    }
}

#[test]
fn an_off_project_starts_nothing_until_it_is_on() {
    use ProjectState::{Off, On};
    let sw8 = setup();
    let states = || {
        let all = sw8.json::<Vec<Project>>(&["project", "ls"]);
        all.iter().map(|p| p.state).collect::<Vec<_>>()
    };
    sw8.ok(&["addon", "install", "--yes", ROBOT]);
    sw8.ok(&["addon", "enable", "robot", "--project", "a"]);
    assert_eq!(states(), [On, On]);
    let a: Project = sw8.json(&["project", "off", "a"]);
    assert_eq!(a.state, Off);
    sw8.ok(&["agent", "add", "x", "--project", "a", "--provider", "robot"]);
    let x = || sw8.json::<Vec<Agent>>(&["agent", "ls"]).remove(0);
    assert_eq!((x().state, x().problem), (AgentState::Stopped, None), "only a record");

    // Neither a restart nor an `open` switches it on, and the other project does not care.
    for _ in 0..2 {
        assert_eq!(sw8.json::<Project>(&["project", "open", a.root.to_str().unwrap()]), a);
        assert_eq!(sw8.json::<Project>(&["project", "off", "a"]), a, "again is fine");
        assert_eq!(states(), [Off, On]);
        assert_eq!(
            code(&sw8.run(&["--json", "terminal", "start", "--project", "a", "--", "/bin/cat"])),
            "not_enabled"
        );
        assert_eq!(code(&sw8.run(&["--json", "agent", "start", "x"])), "not_enabled");
        assert_eq!(sw8.terminals(), []);
        sw8.ok(&["daemon", "stop"]);
        sw8.ok(&["project", "ls"]);
    }
    sw8.ok(&["terminal", "start", "--project", "b", "--", "/bin/cat"]);
    assert_eq!(states(), [Off, On]);

    sw8.ok(&["project", "on", "a"]);
    assert_eq!(states(), [On, On]);
    wait_for("on starts its agents", || (x().state == AgentState::Running).then_some(()));
    assert_eq!(sw8.addons("a"), ["robot"]);

    sw8.ok(&["project", "off", "b"]);
    assert_eq!((states(), sw8.terminals().len()), (vec![On, Off], 1), "it ended the terminal of b");
    assert_eq!(code(&sw8.run(&["--json", "project", "off", "nowhere"])), "not_found");
}

#[test]
fn a_removed_agent_ends_and_is_forgotten() {
    let sw8 = setup();
    sw8.ok(&["addon", "install", "--yes", ROBOT]);
    sw8.ok(&["addon", "enable", "robot", "--project", "a"]);
    let settings = sw8.home().0.join("a/.sw8shop/project.json");
    let agents = || sw8.json::<Vec<Agent>>(&["agent", "ls"]);
    for off in [false, true] {
        sw8.ok(&["agent", "add", "x", "--project", "a", "--provider", "robot"]);
        if off {
            sw8.ok(&["project", "off", "a"]);
        } else {
            wait_for("it runs", || (agents()[0].state == AgentState::Running).then_some(()));
        }
        // Only by its whole id: a start of an id could fit another agent.
        let id = agents()[0].id.to_string();
        assert_eq!(fails(&sw8, &["agent", "remove", &id[..8], "--project", "a"]).0, "not_found");
        assert!(std::fs::read_to_string(&settings).unwrap().contains("\"x\""));
        sw8.ok(&["agent", "remove", "x", "--project", "a"]);
        assert_eq!((agents(), sw8.terminals()), (vec![], vec![]), "off: {off}");
        assert!(!std::fs::read_to_string(&settings).unwrap().contains("\"x\""));
        sw8.ok(&["daemon", "stop"]);
        sw8.ok(&["project", "ls"]);
        assert_eq!(agents(), [], "a restart does not bring it back");
        sw8.ok(&["project", "on", "a"]);
    }
    let (code, message) = fails(&sw8, &["agent", "remove", "x", "--project", "a"]);
    assert_eq!((&code[..], &message[..]), ("not_found", "no agent \"x\" in this project"));
}

/// An agent that builds a team from the CLI waits for a new agent right after adding it.
#[test]
fn an_agent_starts_from_the_moment_its_start_is_queued() {
    let sw8 = setup();
    sw8.ok(&["addon", "install", "--yes", ROBOT]);
    sw8.ok(&["addon", "enable", "robot", "--project", "a"]);
    std::fs::write(sw8.home().0.join("slow-launch"), "").unwrap();
    let x = || sw8.json::<Vec<Agent>>(&["agent", "ls"]).remove(0).state;
    sw8.ok(&["agent", "add", "x", "--project", "a", "--provider", "robot"]);
    for again in [["project", "off"], ["daemon", "stop"]] {
        assert_eq!(x(), AgentState::Starting);
        let (code, message) = fails(&sw8, &["agent", "prompt", "x", "hi", "--project", "a"]);
        assert_eq!(code, "not_ready");
        assert!(message.contains("is still starting"), "{message}");
        let waited: Agent = sw8.json(&["agent", "wait", "x", "--project", "a"]);
        assert_eq!(waited.state, AgentState::Running);
        if again[0] == "project" {
            sw8.ok(&["project", "off", "a"]);
            sw8.ok(&["project", "on", "a"]);
        } else {
            sw8.ok(&again);
            sw8.ok(&["project", "ls"]);
        }
    }
    assert_eq!(x(), AgentState::Starting);
}

#[test]
fn a_stopped_agent_stays_stopped_until_it_is_started() {
    let sw8 = setup();
    sw8.ok(&["addon", "install", "--yes", ROBOT]);
    sw8.ok(&["addon", "enable", "robot", "--project", "a"]);
    for name in ["x", "y"] {
        sw8.ok(&["agent", "add", name, "--project", "a", "--provider", "robot"]);
    }
    let state = |name: &str| {
        let all = sw8.json::<Vec<Agent>>(&["agent", "ls"]);
        let agent = all.into_iter().find(|a| a.name == name).unwrap();
        (agent.state, agent.problem)
    };
    // y runs again after each step, so whatever would start x had its chance.
    let y_runs = || wait_for("y runs", || (state("y").0 == AgentState::Running).then_some(()));
    y_runs();
    sw8.ok(&["agent", "wait", "x", "--project", "a"]);
    let stopped: Agent = sw8.json(&["agent", "stop", "x", "--project", "a"]);
    assert_eq!((stopped.state, stopped.problem), (AgentState::Stopped, None));
    sw8.ok(&["project", "off", "a"]);
    sw8.ok(&["project", "on", "a"]);
    y_runs();
    assert_eq!(state("x"), (AgentState::Stopped, None), "after project off and on");
    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    y_runs();
    assert_eq!(state("x"), (AgentState::Stopped, None), "after a restart");
    assert_eq!(code(&sw8.run(&["--json", "agent", "attach", "x", "--project", "a"])), "not_ready");
    let _: Agent = sw8.json(&["agent", "start", "x", "--project", "a"]);
    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    wait_for("x runs again", || (state("x").0 == AgentState::Running).then_some(()));
    // Its terminal ends only through the agent.
    let x = sw8.json::<Vec<Agent>>(&["agent", "ls"]).into_iter().find(|a| a.name == "x").unwrap();
    let kill = sw8.run(&["--json", "terminal", "kill", &x.terminal.unwrap().to_string()]);
    assert_eq!(code(&kill), "invalid_request");
    assert!(String::from_utf8_lossy(&kill.stderr).contains("sw8shop agent stop x"), "{kill:?}");
    assert_eq!(state("x").0, AgentState::Running);

    // One that never ran here is forgotten with its project too.
    sw8.ok(&["project", "off", "a"]);
    sw8.ok(&["agent", "add", "z", "--project", "a", "--provider", "robot"]);
    sw8.ok(&["agent", "stop", "z", "--project", "a"]);
    sw8.ok(&["project", "delete", "a"]);
    sw8.ok(&["project", "open", sw8.home().0.join("a").to_str().unwrap()]);
    sw8.ok(&["project", "on", "a"]);
    wait_for("z runs", || (state("z").0 == AgentState::Running).then_some(()));
}

/// Whoever is first wins, and the other one sees it.
#[test]
fn a_start_and_off_at_the_same_time_agree() {
    let sw8 = setup();
    for _ in 0..20 {
        let start = sw8.command(&["terminal", "start", "--project", "a", "--", "/bin/cat"]).spawn().unwrap();
        let off = sw8.command(&["project", "off", "a"]).spawn().unwrap();
        let [started, off] = [start, off].map(|c| c.wait_with_output().unwrap().status.success());
        // It started first and was ended, or it did not start.
        assert!(off, "{started}");
        assert_eq!(sw8.terminals(), []);
        sw8.ok(&["project", "on", "a"]);
    }
}

/// Writes a package like its author would, outside of sw8shop.
fn package(sw8: &Instance, folder: &str, manifest: &str) -> String {
    let folder = sw8.home().0.join(folder);
    std::fs::create_dir_all(folder.join("bin")).unwrap();
    std::fs::write(folder.join("sw8shop-addon.toml"), manifest).unwrap();
    std::fs::write(folder.join("bin/count"), "#!/bin/sh\ntouch \"$SW8SHOP_HOME/it-ran\"\n").unwrap();
    std::fs::set_permissions(folder.join("bin/count"), std::fs::Permissions::from_mode(0o755)).unwrap();
    folder.to_str().unwrap().to_owned()
}

/// The copy of the only installed release of an addon.
fn copy_of(sw8: &Instance, id: &str) -> PathBuf {
    let all = sw8.json::<Vec<AddonPackage>>(&["addon", "ls"]);
    sw8.home().packages().join(&all.iter().find(|p| p.id == id).unwrap().release)
}

const NOTES: &str = r#"
id = "notes"
name = "Project notes"
version = "1.0.0"

[[actions]]
id = "count"
title = "Count the notes"
command = ["bin/count", "--all"]
"#;

#[test]
fn an_external_package_is_installed_while_the_daemon_runs() {
    let sw8 = setup();
    let pid = sw8.daemon().pid;
    let enabled = |project| sw8.addons(project);
    let enable = |project| sw8.run(&["--json", "addon", "enable", "notes", "--project", project]);
    assert_eq!(code(&enable("a")), "invalid_request", "it is not installed yet");

    let folder = package(&sw8, "source", NOTES);
    let installed: AddonPackage = sw8.json(&["addon", "install", "--yes", &folder]);
    assert_eq!((&installed.id[..], &installed.version[..]), ("notes", "1.0.0"));
    assert_eq!(installed.actions[0].title, "Count the notes");
    assert!(enabled("a").is_empty() && enabled("b").is_empty(), "installed is not enabled");
    assert!(enable("a").status.success());
    assert_eq!((enabled("a"), enabled("b")), (vec!["notes".to_owned()], vec![]));
    let agent = ["--json", "agent", "add", "x", "--project", "a", "--provider", "notes"];
    assert_eq!(code(&sw8.run(&agent)), "invalid_request", "it has no agents");

    // Only the copy counts from now on, also for the next daemon.
    assert_eq!(sw8.daemon().pid, pid);
    std::fs::remove_dir_all(&folder).unwrap();
    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    assert_eq!((enabled("a"), enabled("b")), (vec!["notes".to_owned()], vec![]));
    assert!(enable("b").status.success());
    let copy = std::fs::metadata(copy_of(&sw8, "notes").join("bin/count")).unwrap();
    assert_eq!(copy.permissions().mode() & 0o777, 0o755);
    assert!(!sw8.home().0.join("it-ran").exists());
    assert_eq!(sw8.processes().len(), 1, "only the daemon");
}

#[test]
fn a_bad_package_changes_nothing() {
    let sw8 = setup();
    sw8.ok(&["addon", "install", "--yes", &package(&sw8, "source", NOTES)]);
    let notes = copy_of(&sw8, "notes");
    let before = std::fs::read(notes.join("sw8shop-addon.toml")).unwrap();
    let refused = |folder: &str, expected: &str| {
        let out = sw8.run(&["--json", "addon", "install", "--yes", folder]);
        assert_eq!(code(&out), expected, "{folder}: {out:?}");
        let installed: Vec<_> =
            std::fs::read_dir(sw8.home().packages()).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(installed, std::slice::from_ref(&notes), "{folder}");
        assert_eq!(std::fs::read(notes.join("sw8shop-addon.toml")).unwrap(), before);
        String::from_utf8(out.stderr).unwrap()
    };
    refused("/nonexistent/folder", "not_found");
    refused(sw8.home().0.join("a").to_str().unwrap(), "not_found");

    let change = |from: &str, to: &str| NOTES.replacen(from, to, 1);
    let twice = format!("{NOTES}{}", &NOTES[NOTES.find("[[actions]]").unwrap()..]);
    for (i, manifest) in [
        // Another content for the same version.
        change("Project notes", "Other notes"),
        change("1.0.0", "2"),
        change("version", "publisher = \"official\"\nversion"),
        change("\"notes\"", "\"../notes\""),
        change("\"notes\"", "\".new-x\""),
        change("\"notes\"", "\"Notes\""),
        change("\"notes\"", "\"\""),
        change("Project notes", " "),
        change("Project notes", "\\u001b[2J"),
        change("version = \"1.0.0\"", ""),
        change("[\"bin/count\", \"--all\"]", "[]"),
        change("[\"bin/count\", \"--all\"]", "\"bin/count --all\""),
        change("[[actions]]", "[[action]]"),
        change("bin/count", "/bin/echo"),
        change("bin/count", "../a/count"),
        change("bin/count", "bin/../../a/count"),
        change("bin/count", "bin/missing"),
        change("bin/count", "bin/"),
        format!("manifest_version = 5\nlater = true\n{NOTES}"),
        format!("manifest_version = 0\n{NOTES}"),
        format!("manifest_version = \"1\"\n{NOTES}"),
        twice,
        "id = ".into(),
    ]
    .iter()
    .enumerate()
    {
        refused(&package(&sw8, &format!("bad{i}"), manifest), "invalid_request");
    }

    // Valid manifests in folders that cannot be copied.
    let other = change("\"notes\"", "\"other\"");
    let folder = package(&sw8, "link", &other);
    std::os::unix::fs::symlink("/etc/hosts", format!("{folder}/bin/hosts")).unwrap();
    assert!(refused(&folder, "invalid_request").contains("bin/hosts"));
    let folder = package(&sw8, "pipe", &other);
    assert!(
        std::process::Command::new("/usr/bin/mkfifo").arg(format!("{folder}/p")).status().unwrap().success()
    );
    refused(&folder, "invalid_request");
    refused(&package(&sw8, ".", &other), "invalid_request");

    // One that somebody broke later is left out. The others and the daemon work.
    let good = package(&sw8, "good", &other);
    sw8.ok(&["addon", "install", "--yes", &good]);
    let copy = copy_of(&sw8, "other");
    std::fs::write(copy.join("sw8shop-addon.toml"), "broken").unwrap();
    std::fs::create_dir(sw8.home().packages().join(".new-rest")).unwrap();
    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    sw8.ok(&["addon", "enable", "notes", "--project", "a"]);
    assert_eq!(code(&sw8.run(&["--json", "addon", "enable", "other", "--project", "a"])), "invalid_request");
    assert_eq!(std::fs::read_to_string(copy.join("sw8shop-addon.toml")).unwrap(), "broken");
    assert!(!sw8.home().packages().join(".new-rest").exists());

    // Only the same content repairs it, the version keeps its meaning.
    std::fs::write(format!("{good}/more"), "").unwrap();
    assert_eq!(code(&sw8.run(&["--json", "addon", "install", "--yes", &good])), "invalid_request");
    std::fs::remove_file(format!("{good}/more")).unwrap();
    sw8.ok(&["addon", "install", "--yes", &good]);
    sw8.ok(&["addon", "enable", "other", "--project", "a"]);
    assert_eq!(copy_of(&sw8, "other"), copy);
}

#[test]
fn an_addon_works_for_the_computer_and_goes_everywhere() {
    let sw8 = setup();
    let manifest = |version: u8| {
        let action = |id: &str, more: &str| {
            format!(
                "[[actions]]\nid = \"{id}\"\ntitle = \"x\"\ncommand = [\"/bin/sh\", \"-c\", \"cat; pwd\"]\n{more}\n"
            )
        };
        let head =
            format!("manifest_version = {version}\nid = \"notes\"\nname = \"Notes\"\nversion = \"1.0.0\"\n");
        (head + &action("all", "computer = true") + &action("mine", "")).replace("/bin/sh", "sh")
    };
    let folder = package(&sw8, "source", &manifest(10));
    std::fs::create_dir(PathBuf::from(&folder).join("ui")).unwrap();
    std::fs::write(PathBuf::from(&folder).join("ui/mod.json"), "{\"title\": \"All notes\"}").unwrap();
    std::fs::write(PathBuf::from(&folder).join("ui/main.js"), "// notes").unwrap();
    assert_eq!(fails(&sw8, &["addon", "install", "--yes", &folder]).0, "invalid_request");
    package(&sw8, "source", &manifest(11));
    let installed: AddonPackage = sw8.json(&["addon", "install", "--yes", &folder]);
    assert_eq!(installed.computer.as_deref(), Some("All notes"));

    let data = sw8.home().addon_data("notes");
    let out = sw8.ok(&["addon", "run", "--computer", "notes", "all", "word"]);
    assert!(out.contains("\"computer\":true") && out.contains("word"), "{out}");
    assert!(out.trim_end().ends_with(data.to_str().unwrap()), "{out}");
    assert_eq!(fails(&sw8, &["addon", "run", "--computer", "notes", "mine"]).0, "invalid_request");
    let panel = |addon: &str| sw8.window(&Request::AddonUi { project: None, addon: addon.into() });
    assert!(matches!(panel("notes"), Ok(Reply::AddonUi(ui)) if ui.source == "// notes"));

    let robot: AddonPackage = sw8.json(&["addon", "install", "--yes", ROBOT]);
    assert_eq!(robot.computer, None);
    assert_eq!(panel("robot").unwrap_err(), "invalid_request");
    for project in ["a", "b"] {
        sw8.ok(&["addon", "enable", "robot", "--project", project]);
    }
    sw8.ok(&["agent", "add", "x", "--project", "a", "--provider", "robot"]);
    let agents = || sw8.json::<Vec<Agent>>(&["agent", "ls"]);
    wait_for("it runs", || (agents()[0].state == AgentState::Running).then_some(()));
    let uses = |addon: &str| match sw8.window(&Request::AddonUse { addon: addon.into() }) {
        Ok(Reply::AddonUse(uses)) => uses,
        other => panic!("{other:?}"),
    };
    let seen = uses("robot");
    assert_eq!(
        (&seen.agents[..], &seen.projects[..]),
        (&["a/x".to_owned()][..], &["a".into(), "b".into()][..])
    );
    assert!(seen.has_agents && seen.releases > 0, "{seen:?}");

    assert_eq!(fails(&sw8, &["addon", "uninstall", "robot"]).0, "invalid_request");
    let old = Some(AddonUse { projects: vec!["a".into()], ..seen });
    let stale = sw8.window(&Request::AddonUninstall { addon: "robot".into(), everywhere: old });
    assert_eq!((stale.unwrap_err(), agents()[0].state), ("conflict".into(), AgentState::Running));
    sw8.ok(&["addon", "uninstall", "robot", "--everywhere"]);
    assert_eq!((sw8.addons("a"), sw8.addons("b"), sw8.terminals()), (vec![], vec![], vec![]));
    assert_eq!((agents().len(), agents()[0].state == AgentState::Running), (1, false));
    assert!(!sw8.home().packages().join(&robot.release).exists());

    assert!(data.exists());
    sw8.ok(&["addon", "uninstall", "notes", "--everywhere"]);
    assert!(!data.exists() && sw8.json::<Vec<AddonPackage>>(&["addon", "ls"]).is_empty());
}

#[test]
fn an_addon_is_removed_from_one_project_only() {
    let sw8 = setup();
    let enabled = |project| sw8.addons(project);
    let remove = |addon, project| sw8.run(&["--json", "addon", "disable", addon, "--project", project]);
    sw8.ok(&["addon", "install", "--yes", &package(&sw8, "source", NOTES)]);
    for project in ["a", "b"] {
        sw8.ok(&["addon", "enable", "notes", "--project", project]);
    }
    assert!(remove("notes", "a").status.success());
    assert_eq!(code(&remove("notes", "a")), "not_enabled");
    assert_eq!(code(&remove("other", "b")), "not_enabled");
    for _ in 0..2 {
        assert_eq!((enabled("a"), enabled("b")), (vec![], vec!["notes".to_owned()]));
        assert!(copy_of(&sw8, "notes").join("bin/count").exists());
        sw8.ok(&["daemon", "stop"]);
        sw8.ok(&["project", "ls"]);
    }
    sw8.ok(&["addon", "enable", "notes", "--project", "a"]);

    // Its agents stay too, but they cannot wake until the project has it again.
    sw8.ok(&["addon", "install", "--yes", ROBOT]);
    sw8.ok(&["addon", "enable", "robot", "--project", "a"]);
    sw8.ok(&["project", "off", "a"]);
    sw8.ok(&["agent", "add", "x", "--project", "a", "--provider", "robot"]);
    let agents = sw8.json::<Vec<Agent>>(&["agent", "ls"]);
    assert!(remove("robot", "a").status.success());
    sw8.ok(&["project", "on", "a"]);
    assert_eq!(code(&sw8.run(&["--json", "agent", "start", "x"])), "not_enabled");
    let left = sw8.json::<Vec<Agent>>(&["agent", "ls"]);
    assert_eq!((left[0].id, &left[0].controls[..]), (agents[0].id, &[][..]));
    assert_eq!(enabled("a"), ["notes"]);

    // A package that is gone from the disk can still be removed from a project.
    let copy = copy_of(&sw8, "notes");
    sw8.ok(&["daemon", "stop"]);
    std::fs::remove_dir_all(copy).unwrap();
    sw8.ok(&["project", "ls"]);
    assert_eq!(enabled("b"), ["notes"]);
    assert!(remove("notes", "b").status.success());
    assert!(enabled("b").is_empty());
}

/// The addon of these tests, for the project `a` only.
fn system_info() -> Instance {
    let sw8 = setup();
    sw8.ok(&["addon", "install", "--yes", SYSTEM_INFO]);
    sw8.ok(&["addon", "enable", "system-info", "--project", "a"]);
    sw8
}

const SYSTEM_INFO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/system-info");

#[test]
fn a_project_gets_the_panel_of_its_addon() {
    let sw8 = system_info();
    let ui = |project| sw8.panel(project, "system-info");
    let packages = || sw8.json::<Vec<AddonPackage>>(&["addon", "ls"]);
    assert_eq!(packages().iter().map(|p| &p.id[..]).collect::<Vec<_>>(), ["system-info"]);
    assert_eq!(packages()[0].actions[0].id, "platform");
    let source = std::fs::read_to_string(format!("{SYSTEM_INFO}/ui/main.js")).unwrap();
    for _ in 0..2 {
        let got = ui("a").unwrap();
        assert_eq!((&got.title[..], &got.source), ("System info", &source));
        assert_eq!(ui("b").unwrap_err(), "not_enabled");
        sw8.ok(&["daemon", "stop"]);
        sw8.ok(&["project", "ls"]);
    }

    // Other text than at the install, or a way out of the package, is refused at each request.
    let script = copy_of(&sw8, "system-info").join("ui/main.js");
    for bad in [vec![0xff], vec![b' '; (1 << 20) + 1]] {
        std::fs::write(&script, bad).unwrap();
        assert_eq!(ui("a").unwrap_err(), "not_found");
    }
    std::fs::remove_file(&script).unwrap();
    assert_eq!(ui("a").unwrap_err(), "not_found");
    std::os::unix::fs::symlink(format!("{SYSTEM_INFO}/ui/main.js"), &script).unwrap();
    assert_eq!(ui("a").unwrap_err(), "not_found");

    sw8.ok(&["addon", "disable", "system-info", "--project", "a"]);
    assert_eq!(ui("a").unwrap_err(), "not_enabled");
    assert_eq!(packages().len(), 1, "it is still installed");

    // A panel that cannot work is refused before the install. One is not needed.
    let other = NOTES.replacen("\"notes\"", "\"other\"", 1);
    let folder = package(&sw8, "source", &format!("manifest_version = 3\n{other}"));
    std::fs::create_dir(format!("{folder}/ui")).unwrap();
    std::fs::write(format!("{folder}/ui/mod.json"), "{\"title\": \"\"}").unwrap();
    assert_eq!(code(&sw8.run(&["--json", "addon", "install", "--yes", &folder])), "invalid_request");
    std::fs::remove_dir_all(format!("{folder}/ui")).unwrap();
    sw8.ok(&["addon", "install", "--yes", &folder]);
    sw8.ok(&["addon", "enable", "other", "--project", "a"]);
    assert_eq!(sw8.panel("a", "other").unwrap_err(), "not_found");
}

fn run(sw8: &Instance, project: &str, addon: &str, action: &str) -> Output {
    // Like the desktop app: an id can never become an option.
    sw8.run(&["--json", "addon", "run", "--project", project, "--", addon, action])
}

fn stdout(out: &Output) -> String {
    assert!(out.status.success(), "{out:?}");
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    value["stdout"].as_str().unwrap().to_owned()
}

#[test]
fn an_action_needs_its_addon_and_a_project_that_is_on() {
    let sw8 = system_info();
    let uname = std::process::Command::new("uname").arg("-srm").output().unwrap();
    let uname = String::from_utf8(uname.stdout).unwrap();
    assert_eq!(stdout(&run(&sw8, "a", "system-info", "platform")), uname);
    assert_eq!(sw8.ok(&["addon", "run", "system-info", "platform", "--project", "a"]), uname);
    assert_eq!(code(&run(&sw8, "b", "system-info", "platform")), "not_enabled");
    assert_eq!(code(&run(&sw8, "a", "system-info", "uname")), "not_found");
    assert_eq!(code(&run(&sw8, "a", "system-info", "--version")), "not_found");

    let always = "id = \"always\"\nname = \"Always\"\nversion = \"1.0.0\"\n[[actions]]\nid = \"list\"\n\
        title = \"List\"\ncommand = [\"echo\", \"here\"]\noff = true\n";
    sw8.ok(&["addon", "install", "--yes", &package(&sw8, "always", always)]);
    sw8.ok(&["addon", "enable", "always", "--project", "a"]);
    sw8.ok(&["project", "off", "a"]);
    assert_eq!(code(&run(&sw8, "a", "system-info", "platform")), "not_enabled");
    assert_eq!(stdout(&run(&sw8, "a", "always", "list")), "here\n", "unless it also runs then");
    sw8.panel("a", "system-info").unwrap();
    sw8.ok(&["project", "on", "a"]);
    assert_eq!(stdout(&run(&sw8, "a", "system-info", "platform")), uname);

    // A panel that is still open after the removal.
    sw8.ok(&["addon", "disable", "system-info", "--project", "a"]);
    assert_eq!(code(&run(&sw8, "a", "system-info", "platform")), "not_enabled");
    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    assert_eq!(code(&run(&sw8, "a", "system-info", "platform")), "not_enabled");
}

/// Each case writes its name to `runs` in its folder, so a second run is visible.
const ACT: &str = r#"#!/bin/sh
echo "$1" >> runs
case "$1" in
show) pwd; echo "$#"; echo "$2"; cat; echo; echo "${CLAUDECODE-clean}"; printf '\377\n' ;;
fail) echo "no luck" >&2; exit 3 ;;
signal) kill -9 $$ ;;
flood) yes ;;
flood-err) yes >&2 ;;
background) sleep 300 & echo $! > background.pid; echo done ;;
hang) sleep 300 & echo $! > hang.pid; echo $$ > main.pid; wait ;;
escape) python3 -c 'import os, time
if os.fork() == 0:
    os.setsid()
    open("escape.pid", "w").write(str(os.getpid()))
    time.sleep(60)' ;;
esac
"#;

fn act() -> Instance {
    let sw8 = setup();
    let cases = ["show", "fail", "signal", "flood", "flood-err", "background", "hang", "escape"];
    let mut manifest = "id = \"act\"\nname = \"Act\"\nversion = \"1.0.0\"\n".to_owned();
    for case in cases {
        manifest += &format!(
            "[[actions]]\nid = \"{case}\"\ntitle = \"x\"\ncommand = [\"bin/count\", \"{case}\", \"a b; $HOME *\"]\n"
        );
    }
    let folder = package(&sw8, "source", &manifest);
    std::fs::write(format!("{folder}/bin/count"), ACT).unwrap();
    sw8.ok(&["addon", "install", "--yes", &folder]);
    for project in ["a", "b"] {
        sw8.ok(&["addon", "enable", "act", "--project", project]);
    }
    sw8
}

/// Waits until the action wrote it.
fn pid(sw8: &Instance, file: &str) -> u32 {
    let path = sw8.home().0.join(file);
    wait_for(file, || std::fs::read_to_string(&path).ok()?.trim().parse().ok())
}

#[test]
fn an_action_gives_its_output_or_its_error_and_runs_once() {
    let sw8 = act();
    let root = sw8.home().0.join("a").canonicalize().unwrap();
    let shown = stdout(&run(&sw8, "a", "act", "show"));
    let lines: Vec<_> = shown.split('\n').map(str::trim).collect();
    let stdin = r#"{"caller":"user","input":null}"#;
    assert_eq!(lines, [root.to_str().unwrap(), "2", "a b; $HOME *", stdin, "clean", "\u{fffd}", ""]);

    for (case, text) in
        [("fail", "no luck"), ("signal", "signal"), ("flood", "on stdout"), ("flood-err", "on stderr")]
    {
        let out = run(&sw8, "a", "act", case);
        assert_eq!(code(&out), "action_failed", "{case}");
        assert!(String::from_utf8_lossy(&out.stderr).contains(text), "{out:?}");
    }
    // It ends without its child, which holds the same output.
    assert_eq!(stdout(&run(&sw8, "a", "act", "background")), "done\n");
    let left = pid(&sw8, "a/background.pid");
    wait_for("the rest of the action ends", || (!alive(left)).then_some(()));
    assert_eq!(
        std::fs::read_to_string(root.join("runs")).unwrap(),
        "show\nfail\nsignal\nflood\nflood-err\nbackground\n"
    );

    // The same daemon still works, and nothing of the package is left.
    assert_eq!(sw8.processes().len(), 1);
}

#[test]
fn an_action_that_hangs_is_stopped() {
    let sw8 = act();
    std::thread::scope(|s| {
        let hung = s.spawn(|| run(&sw8, "a", "act", "hang"));
        let pids = [pid(&sw8, "a/main.pid"), pid(&sw8, "a/hang.pid")];
        // Other requests and the other project go on.
        stdout(&run(&sw8, "b", "act", "show"));
        // A process in its own session keeps the output open after the action.
        let escaped = s.spawn(|| (Instant::now(), run(&sw8, "b", "act", "escape"), Instant::now()));
        let _cleanup = KillOnDrop(pid(&sw8, "b/escape.pid"));

        // This waits for the action. Nothing of it runs afterwards.
        sw8.ok(&["addon", "disable", "act", "--project", "a"]);
        assert!(pids.iter().all(|pid| !alive(*pid)));
        assert_eq!(code(&hung.join().unwrap()), "action_failed");
        assert_eq!(code(&run(&sw8, "a", "act", "show")), "not_enabled");
        assert_eq!(std::fs::read_to_string(sw8.home().0.join("a/runs")).unwrap(), "hang\n");

        let (start, out, end) = escaped.join().unwrap();
        assert_eq!(code(&out), "action_failed");
        let took = end - start;
        assert!(took > Duration::from_secs(9) && took < Duration::from_secs(20), "{took:?}");
    });

    // The end of the daemon is also the end of the action, and nobody starts it again.
    std::fs::remove_file(sw8.home().0.join("b/runs")).unwrap();
    std::thread::scope(|s| {
        let hung = s.spawn(|| run(&sw8, "b", "act", "hang"));
        let pids = [pid(&sw8, "b/main.pid"), pid(&sw8, "b/hang.pid")];
        sw8.ok(&["daemon", "stop"]);
        hung.join().unwrap();
        wait_for("the action ends", || pids.iter().all(|pid| !alive(*pid)).then_some(()));
    });
    sw8.ok(&["project", "ls"]);
    assert_eq!(std::fs::read_to_string(sw8.home().0.join("b/runs")).unwrap(), "hang\n");
}

#[test]
fn the_lists_are_short_tables() {
    let sw8 = setup();
    sw8.ok(&["addon", "install", "--yes", ROBOT]);
    for project in ["a", "b"] {
        sw8.ok(&["addon", "enable", "robot", "--project", project]);
    }
    let added: Agent = sw8.json(&["agent", "add", "x", "--project", "a", "--provider", "robot"]);
    assert_eq!(added.state, AgentState::Starting, "its project is on");
    let agents = || sw8.json::<Vec<Agent>>(&["agent", "ls"]);
    // x starts in the background: the failing launch is only for y.
    wait_for("x is idle", || agents()[0].status.as_ref().is_some_and(|s| s.state == "idle").then_some(()));
    let fail = sw8.home().0.join("fail-launch");
    std::fs::write(&fail, "").unwrap();
    sw8.ok(&["agent", "add", "y", "--project", "b", "--provider", "robot"]);
    wait_for("y has a problem", || agents()[1].problem.is_some().then_some(()));
    std::fs::remove_file(&fail).unwrap();
    sw8.ok(&["terminal", "start", "--project", "a", "--", "/bin/cat"]);
    let short = |id: uuid::Uuid| id.to_string()[..7].to_owned();
    let lines = |text: String| -> Vec<Vec<String>> {
        assert!(text.lines().all(|line| line.chars().count() <= 80), "{text}");
        text.lines().map(|line| line.split_whitespace().map(str::to_owned).collect()).collect()
    };

    let terminals = lines(sw8.ok(&["terminal", "ls"]));
    assert_eq!(terminals[0], ["ID", "PROJECT", "KIND", "NAME", "STATE"]);
    let x = agents()[0].clone();
    assert_eq!(
        terminals[1],
        [short(x.terminal.unwrap()), "a".into(), "agent".into(), "x".into(), "idle".into()]
    );
    assert_eq!(terminals[2][1..], ["a", "terminal", "cat", "running"], "no argv or paths");
    assert_eq!(terminals.len(), 3);
    sw8.ok(&["terminal", "kill", &terminals[2][0]]);

    let listed = lines(sw8.ok(&["agent", "ls"]));
    let y = agents()[1].clone();
    assert_eq!(
        listed[0],
        ["ID", "NAME", "PROJECT", "PROVIDER", "STATE", "MODEL", "CONTEXT", "LIMIT", "LAST", "CALL"]
    );
    assert_eq!(listed[1][..5], [short(x.id), "x".into(), "a".into(), "robot".into(), "idle".into()]);
    assert_eq!(listed[2][..5], [short(y.id), "y".into(), "b".into(), "robot".into(), "stopped".into()]);
    assert_eq!(listed[3][..3], ["!".to_owned(), short(y.id), "y:".into()]);
    assert!(listed[3].join(" ").ends_with("robot cannot start now"), "{:?}", listed[3]);

    // A name wins over the start of an id.
    let projects = sw8.json::<Vec<Project>>(&["project", "ls"]);
    let named = &projects[0].id.to_string()[..4];
    let folder = sw8.home().0.join(named);
    std::fs::create_dir(&folder).unwrap();
    sw8.ok(&["project", "create", named, "--path", folder.to_str().unwrap()]);
    let off = lines(sw8.ok(&["project", "off", named]));
    assert_eq!(off[1][1..3], [named, "off"]);
    let all = lines(sw8.ok(&["project", "ls"]));
    assert_eq!(all[0], ["ID", "NAME", "STATE", "FOLDER"]);
    let first = all.iter().find(|row| row[1] == projects[0].name).unwrap();
    assert_eq!(first[..3], [short(projects[0].id), projects[0].name.clone(), "on".into()]);
    // In a project's folder too, with that one marked.
    let inside = sw8.command(&["project", "ls"]).current_dir(sw8.home().0.join("a")).output().unwrap();
    let inside = lines(String::from_utf8(inside.stdout).unwrap());
    assert_eq!(inside.len(), all.len());
    assert_eq!(inside.iter().filter(|row| row[0] == "*").map(|row| &row[2][..]).collect::<Vec<_>>(), ["a"]);
    sw8.ok(&["project", "off", "a"]);
    sw8.ok(&["project", "off", "b"]);
}

/// Only the user fixes a project file that sw8shop cannot read. Until then the computer and the
/// other projects work.
#[test]
fn a_project_file_that_cannot_be_read_stops_only_its_project() {
    let sw8 = setup();
    sw8.ok(&["addon", "install", "--yes", ROBOT]);
    sw8.ok(&["addon", "enable", "robot", "--project", "a"]);
    sw8.ok(&["agent", "add", "x", "--project", "a", "--provider", "robot"]);
    let file = sw8.project("b").root.join(".sw8shop/project.json");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("\"addons\": {}", "\"addons\": {\"robot\": {\"pin\": \"@1.0.0\"}}"))
        .unwrap();
    for _ in ["now", "after a restart"] {
        let b = sw8.project("b");
        assert!(b.problem.as_deref().is_some_and(|p| p.contains("invalid type: map")), "{b:?}");
        assert_eq!(sw8.project("a").problem, None);
        assert!(sw8.ok(&["project", "ls"]).contains("b: "));
        sw8.ok(&["addon", "ls", "--project", "a"]);
        let waited: Agent = sw8.json(&["agent", "wait", "x", "--project", "a"]);
        assert_eq!(waited.state, AgentState::Running);
        sw8.ok(&["daemon", "stop"]);
    }
    // The error quotes a key of the file, which can carry escape sequences for the terminal.
    // Some terminals also read DEL and the 8-bit controls, which JSON keeps, as escape sequences.
    let key = "\"\\u001b]52;c;aGk=\\u0007\\u009b31m\\u007f\": 1, \"addons\"";
    std::fs::write(&file, text.replace("\"addons\"", key)).unwrap();
    let raw = |all: &[u8]| {
        all.contains(&0x1b)
            || all.contains(&0x07)
            || all.contains(&0x7f)
            || all.windows(2).any(|w| w == [0xc2, 0x9b])
    };
    for words in [
        &["project", "ls"][..],
        &["addon", "ls", "--project", "b"],
        &["--json", "project", "ls"],
        &["--json", "addon", "ls", "--project", "b"],
    ] {
        let out = sw8.run(words);
        let all = [out.stdout, out.stderr].concat();
        let text = String::from_utf8_lossy(&all);
        assert!(!raw(&all), "{words:?}: {text}");
        assert!(text.contains("\\u{1b}]52") || text.contains("\\u001b]52"), "{words:?}: {text}");
    }
    let listed: Vec<Project> = sw8.json(&["project", "ls"]);
    assert!(
        listed.iter().any(|p| p.problem.as_deref().is_some_and(|p| p.contains('\u{9b}'))),
        "JSON readers get the text"
    );
}

/// The home and the project folder that the previous release made: `project create old`, the robot
/// addon, `agent add x`, `project on old` and `agent prompt x "remember crow"`. Its database holds
/// what that release wrote, with @ROOT@ and @DIGEST@ for this test's folder and package. When the
/// schema changes, this test fails: the release needs a manual step, and then a new copy of this home.
const PREVIOUS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/previous");

/// An update starts the agents of a home that the previous release made, in their conversations.
#[test]
fn the_agents_of_the_previous_release_go_on_after_an_update() {
    let sw8 = Instance::new();
    let home = sw8.home();
    let root = home.0.join("old");
    let copy = |from: &str, to: &std::path::Path| {
        assert!(std::process::Command::new("/bin/cp").args(["-R", from]).arg(to).status().unwrap().success());
    };
    copy(&format!("{PREVIOUS}/old"), &root);
    let digest = sw8.ok(&["addon", "digest", ROBOT]).trim().to_owned();
    std::fs::create_dir_all(home.packages()).unwrap();
    copy(ROBOT, &home.packages().join(&digest));
    let sql = std::fs::read_to_string(format!("{PREVIOUS}/state.sql")).unwrap();
    let sql =
        sql.replace("@ROOT@", root.canonicalize().unwrap().to_str().unwrap()).replace("@DIGEST@", &digest);
    sqlite(&home.database(), &sql);

    // The project is on, so its agent starts with the daemon.
    let x: Agent = sw8.json(&["agent", "wait", "x", "--project", "old"]);
    assert_eq!((x.state, x.problem), (AgentState::Running, None));
    sw8.ok(&["agent", "prompt", "x", "recall", "--project", "old", "--wait"]);
    assert!(sw8.ok(&["agent", "read", "x", "--project", "old"]).contains("WORD=crow"));
}

/// A database with the tables of another version stops the daemon before anything starts.
#[test]
fn a_database_of_another_version_stops_the_daemon() {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    sw8.ok(&["daemon", "stop"]);
    sqlite(&sw8.home().database(), "CREATE TABLE terminal (id BLOB PRIMARY KEY NOT NULL);");
    let (_, message) = fails(&sw8, &["project", "ls"]);
    assert!(
        message.contains("was made by another version of sw8shop") && message.contains("project open"),
        "{message}"
    );
}

fn sqlite(database: &std::path::Path, sql: &str) {
    let mut sqlite = std::process::Command::new("/usr/bin/sqlite3")
        .arg(database)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut sqlite.stdin.take().unwrap(), sql.as_bytes()).unwrap();
    assert!(sqlite.wait().unwrap().success());
}

/// The window and the phone choose a folder of the daemon's computer with this.
#[test]
fn a_client_lists_a_folder_of_the_computer() {
    let sw8 = Instance::new();
    let place = sw8.home().0.join("place");
    std::fs::create_dir_all(place.join("plain")).unwrap();
    // The daemon starts here, with the home folder of its user in the test's folder.
    assert!(sw8.command(&["project", "ls"]).env("HOME", &place).status().unwrap().success());
    std::fs::create_dir(place.join("work")).unwrap();
    sw8.ok(&["project", "create", "work", "--path", place.join("work").to_str().unwrap()]);
    std::fs::write(place.join(".hidden"), "").unwrap();
    std::fs::write(place.join("notes.md"), "").unwrap();
    std::os::unix::fs::symlink(place.join("plain"), place.join("link")).unwrap();
    let list = |path: Option<std::path::PathBuf>| match sw8.window(&Request::FolderList { path }) {
        Ok(Reply::Folder(folder)) => Ok(folder),
        other => other.map(|reply| panic!("{reply:?}")),
    };
    let folder = list(Some(place.join("link/.."))).unwrap();
    let place = place.canonicalize().unwrap();
    let head = (&folder.path, folder.parent.as_deref(), folder.project, folder.truncated);
    assert_eq!(head, (&place, place.parent(), false, false));
    let entries: Vec<_> = folder.entries.iter().map(|e| (&e.name[..], e.folder)).collect();
    assert_eq!(
        entries,
        [(".hidden", false), ("link", true), ("notes.md", false), ("plain", true), ("work", true)]
    );
    assert!(list(Some(place.join("work"))).unwrap().project);
    assert_eq!(list(Some(place.join("nothing"))).unwrap_err(), "not_found");
    assert_eq!(list(Some(place.join("notes.md"))).unwrap_err(), "invalid_request");
    assert_eq!(list(None).unwrap().path, place, "the home folder of the daemon's user");
}

/// Installs the robot with a chat: `beside` its terminal, or `alone`.
fn install_robot_with_chat(sw8: &Instance, chat: &str) {
    let copy = sw8.home().0.join("robot-with-chat");
    assert!(
        std::process::Command::new("/bin/cp").arg("-R").arg(ROBOT).arg(&copy).status().unwrap().success()
    );
    let manifest = copy.join("sw8shop-addon.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        text.replace("plan = true", &format!("plan = true\nchat = \"{chat}\"\ncalls = \"Robot hears you.\"")),
    )
    .unwrap();
    sw8.ok(&["addon", "install", "--yes", copy.to_str().unwrap()]);
}

/// A call from its start to each of its ends. The robot is the provider, and no sound exists.
#[test]
fn a_call_ends_with_its_agent_and_with_the_daemon() {
    let sw8 = setup();
    install_robot_with_chat(&sw8, "beside");
    sw8.ok(&["addon", "enable", "robot", "--project", "a"]);
    let x: Agent = sw8.json(&["agent", "add", "x", "--project", "a", "--provider", "robot"]);
    assert_eq!(x.calls.as_deref(), Some("Robot hears you."));
    let now = || sw8.json::<Vec<Agent>>(&["agent", "ls"]).remove(0);
    let runs = || wait_for("x runs", || Some(now()).filter(|x| x.state == AgentState::Running));
    runs();
    let start = |id, offer: &str| {
        sw8.window(&Request::CallStart { agent: x.id, id: Uuid::from_u128(id), offer: offer.into() })
    };
    let read =
        |id, after| match sw8.window(&Request::CallRead { agent: x.id, id: Uuid::from_u128(id), after }) {
            Ok(Reply::Call(now)) => now,
            other => panic!("{other:?}"),
        };
    let heard = || std::fs::read_to_string(sw8.home().0.join("a/calls")).unwrap_or_default();
    let answer = |text: &str| Ok(Reply::CallAnswer { answer: text.into() });

    assert_eq!(start(9, "bad"), Err("action_failed".into()));
    assert_eq!(now().call, None);
    assert_eq!(start(1, "here"), answer("answer to here"));
    assert_eq!(start(1, "here"), answer("answer to here"), "asked again");
    assert_eq!(start(1, "lost"), answer("answer to lost"), "the same call with a new connection");
    assert_eq!(heard(), "call_start\ncall_end\ncall_start\ncall_start\n");
    assert_eq!(now().call, Some(Uuid::from_u128(1)));

    // The newest call wins, also over one that still waits for its answer.
    std::thread::scope(|s| {
        let silent = s.spawn(|| start(2, "silent"));
        wait_for("the second call", || (now().call == Some(Uuid::from_u128(2))).then_some(()));
        assert_eq!(start(5, "here"), answer("answer to here"));
        assert_eq!(silent.join().unwrap(), Err("conflict".into()));
    });
    assert!(read(1, None).call.replaced && read(2, None).call.replaced);
    let end = |id| sw8.window(&Request::CallEnd { agent: x.id, id: Uuid::from_u128(id) });
    assert_eq!(end(1), Ok(Reply::Done));
    assert_eq!(now().call, Some(Uuid::from_u128(5)), "an old id does nothing");

    let on = wait_for("the end of the call at the latest", || {
        Some(read(5, None)).filter(|c| c.call.until.is_some())
    });
    let ended = std::thread::scope(|s| {
        let next = s.spawn(|| {
            let mut now = read(5, Some(on.mark));
            while now.call.state == CallState::On {
                now = read(5, Some(now.mark));
            }
            now
        });
        sw8.ok(&["agent", "hang-up", "x", "--project", "a"]);
        next.join().unwrap()
    });
    assert_eq!(ended.call.reason, None);
    assert_eq!(start(5, "late"), Err("conflict".into()), "it is over");

    assert_eq!(start(3, "here"), answer("answer to here"));
    sw8.ok(&["agent", "stop", "x", "--project", "a"]);
    let ended =
        wait_for("the end", || Some(read(3, None).call).filter(|call| call.state == CallState::Ended));
    assert_eq!(ended.reason.as_deref(), Some("The agent stopped."));

    sw8.ok(&["agent", "start", "x", "--project", "a"]);
    runs();
    assert_eq!(start(4, "here"), answer("answer to here"));
    sw8.ok(&["daemon", "stop"]);
    assert!(heard().ends_with("call_start\ncall_end\n"), "{}", heard());
}

/// The chat beside an agent's terminal: what it shows first, a message and its streamed answer, a message
/// sent again, and settings that the next start keeps.
#[test]
fn a_chat_shows_the_conversation_beside_the_terminal() {
    let sw8 = setup();
    install_robot_with_chat(&sw8, "beside");
    sw8.ok(&["addon", "enable", "robot", "--project", "a"]);
    let x: Agent = sw8.json(&["agent", "add", "x", "--project", "a", "--provider", "robot"]);
    assert!(x.chat);
    wait_for("x runs", || {
        sw8.json::<Vec<Agent>>(&["agent", "ls"]).into_iter().find(|a| a.terminal.is_some())
    });
    let read = |after: Option<ChatMark>| match sw8.window(&Request::ChatRead { agent: x.id, after }) {
        Ok(Reply::Chat(chat)) => chat,
        other => panic!("{other:?}"),
    };
    let ids = |chat: &Chat| chat.items.iter().map(|item| item.id.clone()).collect::<Vec<_>>();

    let first = read(None);
    assert_eq!(ids(&first), ["old-0", "old-1", "old-2"], "the newest of the CLI's store");
    assert!(first.more);
    assert_eq!(first.status.as_ref().unwrap().state, "idle");
    assert_eq!(first.settings.as_ref().unwrap().permissions.len(), 2);
    let text = sw8.ok(&["agent", "chat", "x", "--project", "a"]);
    assert!(
        text.contains("Earlier ones: sw8shop agent chat AGENT --before old-0") && text.contains("  old 2"),
        "{text}"
    );
    let older = sw8.json::<serde_json::Value>(&["agent", "chat", "x", "--project", "a", "--before", "old-0"]);
    assert_eq!(older, serde_json::json!({"items": [], "more": false}));

    let send = || {
        sw8.window(&Request::ChatSend {
            agent: x.id,
            id: "m1".into(),
            text: "hi".into(),
            files: vec![],
            revision: None,
        })
    };
    assert_eq!(send(), Ok(Reply::Done));
    let mut mark = ChatMark { chat: first.chat, revision: first.revision };
    let mut answer = String::new();
    while answer != "You said: hi" {
        let next = read(Some(mark));
        assert_eq!(next.chat, first.chat);
        mark.revision = next.revision;
        let item = next.items.iter().find(|item| item.id == "m1-answer");
        answer = item.map_or(answer, |item| item.text.clone());
    }
    let all = read(None);
    assert_eq!(ids(&all), ["old-0", "old-1", "old-2", "m1", "m1-answer"]);
    assert_eq!(all.items[3].state.as_deref(), Some("sent"));
    assert_eq!(send(), Ok(Reply::Done), "again after a lost answer");
    assert_eq!(sw8.ok(&["agent", "interrupt", "x", "--project", "a"]), "");
    // A stop withdraws a message that the CLI has not read yet, and says which.
    sw8.ok(&["agent", "wait", "x", "--project", "a"]);
    sw8.ok(&["agent", "prompt", "x", "later then", "--project", "a"]);
    let withdrawn = sw8.ok(&["agent", "interrupt", "x", "--project", "a"]);
    assert!(withdrawn.ends_with("\n- later then\n"), "{withdrawn}");
    let sent = sw8.home().0.join("a/sent");
    assert_eq!(std::fs::read_to_string(&sent).unwrap(), "hi\n", "only once");
    // A message of sw8shop goes through the chat too, and not as keys into the terminal.
    sw8.ok(&["agent", "prompt", "x", "from sw8shop", "--project", "a"]);
    wait_for("the message in the chat", || {
        (std::fs::read_to_string(&sent).unwrap() == "hi\nfrom sw8shop\n").then_some(())
    });
    // The CLI can refuse one, and the sender learns why.
    let refused = sw8.run(&["--json", "agent", "prompt", "x", "never mind", "--project", "a"]);
    assert_eq!(code(&refused), "not_ready");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("it compacts"), "{refused:?}");

    sw8.ok(&["agent", "set", "x", "--project", "a", "--model", "fast", "--permission", "all"]);
    wait_for("the new settings", || {
        let settings = read(None).settings?;
        (settings.permission.as_deref() == Some("all")).then_some(())
    });
    let x: Agent = sw8.json::<Vec<Agent>>(&["agent", "ls", "--project", "a"]).remove(0);
    assert_eq!(
        (x.model.as_deref(), x.options.get("permission").map(String::as_str)),
        (Some("fast"), Some("all"))
    );
    assert_eq!(
        code(&sw8.run(&["--json", "agent", "set", "x", "--project", "a", "--effort", "a\u{1b}b"])),
        "invalid_request"
    );
    let refused = sw8.run(&["agent", "set", "x", "--project", "a", "--model", "slow"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("there is no slow"), "{refused:?}");

    // A recording becomes text at the end of what the user has not sent. A client that knew only its own
    // text sends that, and the rest stays.
    let message = || read(None).message_box;
    let dictation = message().dictation.unwrap();
    assert_eq!((dictation.state, &dictation.addon[..]), (DictationState::Ready, "robot"));
    let save =
        |revision, text: &str| sw8.window(&Request::MessageSave { agent: x.id, revision, text: text.into() });
    let Ok(Reply::MessageBox(typed)) = save(0, "typed") else { panic!() };
    assert_eq!(save(0, "other"), Err("conflict".into()));
    let speech = sw8.home().0.join("speech.wav");
    let speak = |word: &str| {
        std::fs::write(&speech, [b"RIFF".as_slice(), &[0; 40], word.as_bytes()].concat()).unwrap();
        sw8.ok(&["agent", "dictate", "x", speech.to_str().unwrap(), "--project", "a"]);
    };
    assert_eq!(sw8.window(&Request::DictateReady { agent: x.id }), Ok(Reply::Done));
    speak("spoken");
    wait_for("the text", || (message().text == "typed spoken").then_some(()));
    speak("again");
    wait_for("the next text", || (message().text == "typed spoken again").then_some(()));
    assert!(message().recordings.is_empty());
    let (id, revision) = ("m2".into(), Some(typed.revision));
    let sent = Request::ChatSend { agent: x.id, id, text: "typed".into(), files: vec![], revision };
    assert_eq!(sw8.window(&sent), Ok(Reply::Done));
    assert_eq!(message().text, "spoken again");
    speak("fail");
    let failed = wait_for("the failure", || message().recordings.pop().filter(|r| r.reason.is_some()));
    assert_eq!((failed.state, failed.reason.as_deref()), (RecordingState::Failed, Some("too loud")));
    sw8.ok(&["agent", "dictate", "x", "--discard", &failed.id.to_string(), "--project", "a"]);
    assert!(message().recordings.is_empty());
    // The addon knows what they wrote last.
    speak("chat");
    wait_for("the chat's words", || {
        message().text.starts_with("spoken again agent You said: ").then_some(())
    });

    a_file_of_another_device_goes_with_a_message(&sw8, x.id, &message);

    // The user learns that it asks something, and what somebody sends.
    sw8.ok(&["agent", "send-keys", "x", "block", "enter", "--project", "a"]);
    let news = |after| match sw8.window(&Request::Notices { after }) {
        Ok(Reply::Notices { mark, notices }) => (mark, notices),
        other => panic!("{other:?}"),
    };
    let asks = wait_for("the question", || news(None).1.pop());
    assert_eq!((asks.kind, asks.from.unwrap().name), (NoticeKind::Asks, "x".into()));
    assert!(sw8.ok(&["notify", "all", "done"]).contains("waits"), "no window is open");
    sw8.ok(&["agent", "send-keys", "x", "yes", "enter", "--project", "a"]);
    let left = wait_for("the end of the question", || Some(news(None)).filter(|(_, left)| left.len() == 1));
    assert_eq!((&left.1[0].text[..], left.1[0].from.as_ref()), ("all done", None));
    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    assert_eq!(news(None).1, left.1, "over a restart");
    std::thread::scope(|s| {
        // This client has the first one, and gets the next one at once.
        let next = s.spawn(|| news(Some(left.0)));
        wait_for("the client has it", || news(None).1.is_empty().then_some(()));
        sw8.ok(&["notify", "more"]);
        assert_eq!(next.join().unwrap().1[0].text, "more");
    });

    sw8.ok(&["agent", "stop", "x", "--project", "a"]);
    let later = sw8.ok(&["agent", "set", "x", "--project", "a", "--model", ""]);
    assert!(later.contains("next start"), "{later}");
    assert_eq!(sw8.json::<Vec<Agent>>(&["agent", "ls", "--project", "a"]).remove(0).model, None);
    let old = sw8.ok(&["agent", "chat", "x", "--project", "a"]);
    assert!(old.contains("The word was"), "from the CLI's store: {old}");
    sw8.ok(&["agent", "start", "x", "--project", "a"]);
    let again =
        wait_for("a new chat", || sw8.window(&Request::ChatRead { agent: x.id, after: Some(mark) }).ok());
    let Reply::Chat(again) = again else { panic!("{again:?}") };
    assert_ne!(again.chat, first.chat, "the terminal is another one");
    assert_eq!(again.settings.unwrap().permission.as_deref(), Some("all"), "kept for the next start");
}

/// A CLI that runs alone in its chat has no terminal and takes no keys. `agent mode` moves it into one in the
/// same conversation and back. A question that only its terminal can ask moves it there
/// by itself, and it goes back once the conversation is open.
#[test]
fn a_cli_alone_in_its_chat_moves_into_a_terminal_and_back() {
    let sw8 = setup();
    install_robot_with_chat(&sw8, "alone");
    sw8.ok(&["addon", "enable", "robot", "--project", "a"]);
    let trust = sw8.home().0.join("a/mode");
    std::fs::write(&trust, "setup").unwrap();
    sw8.ok(&["agent", "add", "x", "--project", "a", "--provider", "robot"]);
    let agent = || sw8.json::<Vec<Agent>>(&["agent", "ls", "--project", "a"]).remove(0);
    let in_chat = || Some(agent()).filter(|x| x.terminal.is_none() && x.state == AgentState::Running);

    wait_for("its question in a terminal", || {
        Some(agent()).filter(|x| x.terminal.is_some() && x.setup.is_some())
    });
    sw8.ok(&["agent", "send-keys", "x", "--project", "a", "enter"]);
    wait_for("back in its chat", in_chat);
    std::fs::remove_file(&trust).unwrap();

    sw8.ok(&["agent", "prompt", "x", "remember owl", "--project", "a", "--wait"]);
    let read = sw8.ok(&["agent", "read", "x", "--project", "a"]);
    assert!(read.contains("You said: remember owl"), "{read}");
    assert_eq!(agent().terminal, None, "reading takes nothing");
    // Its commands are its own, also after a new start, and an addon knows its session.
    let vault = sw8.home().0.join("vault");
    std::fs::create_dir(&vault).unwrap();
    let action =
        |id: &str| format!("[[actions]]\nid = \"{id}\"\ntitle = \"x\"\ncommand = [\"./vault\", \"{id}\"]\n");
    let head =
        "manifest_version = 15\nid = \"vault\"\nname = \"Vault\"\nversion = \"1.0.0\"\nmemory = true\n\
        attention = \"wait\"\n"
            .to_owned();
    let actions = action("ask") + &action("see") + "asks = true\n" + &action("wait");
    std::fs::write(vault.join("sw8shop-addon.toml"), head + &actions).unwrap();
    let script = "#!/usr/bin/python3\nimport json, sys\ns = json.load(sys.stdin)\n\
        if sys.argv[1] == 'ask': print(json.dumps({'output': '', 'sessions': {s['caller']['session']: 'asks'}}))\n\
        elif sys.argv[1] == 'wait': print(json.dumps({'output': json.dumps({'text': 'Wait' if s['sessions'] else None})}))\n\
        else: print(json.dumps({'output': ','.join(s['sessions'].values())}))\n";
    std::fs::write(vault.join("vault"), script).unwrap();
    std::fs::set_permissions(vault.join("vault"), std::fs::Permissions::from_mode(0o755)).unwrap();
    sw8.ok(&["addon", "install", "--yes", vault.to_str().unwrap()]);
    sw8.ok(&["addon", "enable", "vault", "--project", "a"]);
    let see = || sw8.ok(&["addon", "run", "--project", "a", "vault", "see"]);
    let mark = || sw8.json::<Vec<Project>>(&["project", "ls"])[0].attention.get("vault")?.text.clone();
    for text in ["hi", "again"] {
        assert_eq!(see().trim(), "", "a new session has nothing");
        wait_for("no mark", || mark().is_none().then_some(()));
        sw8.ok(&["agent", "prompt", "x", "run sw8shop addon run vault ask", "--project", "a"]);
        wait_for("the memory of its session", || (see().trim() == "asks").then_some(()));
        assert_eq!(wait_for("the mark of the tab", mark), "Wait");
        sw8.ok(&["agent", "prompt", "x", &format!("run sw8shop agent prompt x {text}"), "--project", "a"]);
        wait_for("its message with its name", || {
            let sent = std::fs::read_to_string(sw8.home().0.join("a/sent")).unwrap_or_default();
            sent.contains(&format!("\n[x] {text}\n")).then_some(())
        });
        sw8.ok(&["agent", "restart", "x", "--project", "a"]);
        wait_for("it runs again", in_chat);
    }
    let asks = std::fs::read_to_string(sw8.home().0.join("a/asks")).unwrap();
    let ask: serde_json::Value = serde_json::from_str(asks.lines().last().unwrap()).unwrap();
    let is_free = |id: &str| {
        ask["free"].as_array().unwrap().contains(&serde_json::json!(["addon", "run", "vault", id]))
    };
    assert!(is_free("ask") && !is_free("see"));
    assert_eq!(fails(&sw8, &["agent", "attach", "x", "--project", "a", "--observe"]).0, "not_ready");

    let (code, why) = fails(&sw8, &["agent", "send-keys", "x", "--project", "a", "recall", "enter"]);
    assert!(
        code == "not_ready" && why.contains("agent prompt x") && why.contains("agent mode x terminal"),
        "{why}"
    );
    assert_eq!(sw8.ok(&["agent", "mode", "x", "--project", "a"]), "structured\n");
    sw8.ok(&["agent", "mode", "x", "terminal", "--project", "a"]);
    wait_for("in its terminal", || {
        Some(agent()).filter(|x| x.terminal.is_some() && x.state == AgentState::Running)
    });
    assert!(agent().taken);
    assert_eq!(sw8.ok(&["agent", "mode", "x", "--project", "a"]), "terminal\n");
    sw8.ok(&["agent", "send-keys", "x", "--project", "a", "recall", "enter"]);
    wait_for("its answer in its terminal", || {
        sw8.ok(&["agent", "read", "x", "--project", "a"]).contains("WORD=owl").then_some(())
    });
    sw8.ok(&["agent", "send-keys", "x", "--project", "a", "half a line"]);
    sw8.ok(&["agent", "mode", "x", "structured", "--project", "a"]);
    let session = wait_for("in its chat again", in_chat).native_session;
    assert!(!agent().taken);

    let mode = sw8.home().0.join("a/mode");
    std::fs::write(&mode, "setup").unwrap();
    sw8.ok(&["agent", "mode", "x", "terminal", "--project", "a"]);
    wait_for("a dialog before its conversation", || {
        sw8.ok(&["agent", "read", "x", "--project", "a"]).contains("TRUST?").then_some(())
    });
    std::fs::remove_file(&mode).unwrap();
    sw8.ok(&["agent", "mode", "x", "structured", "--project", "a"]);
    assert_eq!(wait_for("its chat after the dialog", in_chat).native_session, session);

    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
    assert_eq!(wait_for("its chat after a restart", in_chat).native_session, session);

    // The user gave its permission for this conversation, and project.json can name another one.
    sw8.ok(&["agent", "set", "x", "--project", "a", "--permission", "all"]);
    sw8.ok(&["agent", "restart", "x", "--project", "a"]);
    assert_eq!(wait_for("its chat with a permission", in_chat).options["permission"], "all");
    sw8.ok(&["agent", "stop", "x", "--project", "a"]);
    let file = sw8.home().0.join("a/.sw8shop/project.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    (settings["agents"][0]["session"], settings["agents"][0]["used"]) =
        (serde_json::Value::Null, false.into());
    std::fs::write(&file, settings.to_string()).unwrap();
    sw8.ok(&["agent", "start", "x", "--project", "a"]);
    assert!(wait_for("its new chat", in_chat).options.is_empty());
    wait_for("the reason in its chat", || {
        sw8.ok(&["agent", "chat", "x", "--project", "a"]).contains("default permission again").then_some(())
    });

    sw8.ok(&["agent", "add", "y", "--project", "a", "--provider", "robot"]);
    wait_for("one that never had a terminal, in its chat", || {
        let all = sw8.json::<Vec<Agent>>(&["agent", "ls", "--project", "a"]);
        all.into_iter().find(|y| y.name == "y" && y.terminal.is_none() && y.state == AgentState::Running)
    });
    let run = |command: &str| {
        sw8.ok(&["agent", "prompt", "y", &format!("run sw8shop {command}"), "--project", "a", "--wait"]);
        std::fs::read_to_string(sw8.home().0.join("a/output")).unwrap()
    };
    // An agent installs no foreign addon, also not with the user's flag.
    let refused = run(&format!("addon install --yes {}", package(&sw8, "foreign", NOTES)));
    assert!(refused.contains("Only the user can install an addon"), "{refused}");
    // And it gives nobody a permission without questions.
    let set = |level: &str| run(&format!("agent set x --permission {level}"));
    let refused = set("all");
    assert!(refused.contains("Only the user can give x this permission"), "{refused}");
    assert!(agent().options.is_empty());
    set("ask");
    assert_eq!(agent().options["permission"], "ask");
}

fn a_file_of_another_device_goes_with_a_message(
    sw8: &Instance,
    agent: AgentId,
    message: &dyn Fn() -> MessageBox,
) {
    let id = Uuid::new_v4();
    let copy = |name: &str, size, pieces: &[&str]| {
        let mut wire = Wire::connect(&sw8.home().daemon_socket());
        wire.send(&Hello::default());
        let _: Reply = wire.message();
        wire.send(&Request::FileCopy { agent, id, name: name.into(), size });
        let first = wire.message::<Reply>();
        if first != Reply::Done {
            return first;
        }
        pieces.iter().for_each(|piece| wire.input(piece));
        match pieces.concat().len() as u64 == size {
            true => wire.message(),
            false => first,
        }
    };
    assert!(matches!(copy("../a.png", 1, &[]), Reply::Error(_)), "its name leads out");
    assert!(matches!(copy("a.png", MOST_COPIED + 1, &[]), Reply::Error(_)));
    copy("a.png", 6, &["abc"]);
    let file = || message().files.pop();
    wait_for("the cut", || file().filter(|file| file.state == FileState::Failed));
    let send = |id: &str, text: &str, file| {
        let (id, text) = (id.into(), text.into());
        sw8.window(&Request::ChatSend { agent, id, text, files: vec![file], revision: None })
    };
    assert_eq!(send("f1", "", id), Err("not_ready".into()));

    assert_eq!(copy("a.png", 6, &["abc", "def"]), Reply::Done);
    let ready = file().unwrap();
    assert_eq!((ready.state, std::fs::read(&ready.path).unwrap()), (FileState::Ready, b"abcdef".to_vec()));
    assert_eq!(send("f1", "", id), Ok(Reply::Done));
    assert_eq!(file(), None);
    let sent = || match sw8.window(&Request::ChatRead { agent, after: None }) {
        Ok(Reply::Chat(chat)) => chat.items.into_iter().find(|item| item.id == "f1"),
        other => panic!("{other:?}"),
    };
    assert_eq!(wait_for("the message", sent).paths, std::slice::from_ref(&ready.path));
    assert!(ready.path.ancestors().nth(3).unwrap().join(".gitignore").exists());

    // Only a picture that is really in the project can be read by its path alone.
    let read = |path: &str| sw8.window(&Request::ChatFile { agent, path: path.into() });
    let root = sw8.project("a").root;
    std::fs::write(root.join("in.png"), "in").unwrap();
    std::fs::write(root.join("in.txt"), "in").unwrap();
    std::fs::write(sw8.home().0.join("out.png"), "out").unwrap();
    std::os::unix::fs::symlink(sw8.home().0.join("out.png"), root.join("link.png")).unwrap();
    assert!(matches!(read("in.png"), Ok(Reply::File { size: 2, .. })));
    for other in ["in.txt", "link.png", "../out.png", "gone.png"] {
        assert_eq!(read(other), Err("not_found".into()), "{other}");
    }

    // Not every CLI can open HEIC.
    #[cfg(target_os = "macos")]
    {
        let (heic, id) = (sw8.home().0.join("photo.HEIC"), Uuid::new_v4());
        let icon = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../mobile/sw8shop/Assets.xcassets/AppIcon.appiconset/icon.png"
        );
        let mut sips = std::process::Command::new("sips");
        sips.args(["-s", "format", "heic", icon, "--out"]).arg(&heic);
        assert!(sips.output().unwrap().status.success());
        sw8.window(&Request::FileAdd { agent, id, path: heic.clone() }).unwrap();
        let jpeg = file().unwrap();
        assert_eq!((&jpeg.name[..], jpeg.state), ("photo.jpg", FileState::Ready));
        assert!(std::fs::read(&jpeg.path).unwrap().starts_with(&[0xff, 0xd8]));
        sw8.window(&Request::FileRemove { agent, id }).unwrap();
        assert!(heic.exists() && !jpeg.path.exists());
    }

    // A file of this computer is no copy, so it stays when it leaves the box.
    let (own, mine) = (sw8.home().0.join("mine.txt"), Uuid::new_v4());
    std::fs::write(&own, "mine").unwrap();
    let add = Request::FileAdd { agent, id: mine, path: own.clone() };
    assert!(matches!(sw8.window(&add), Ok(Reply::MessageBox(_))));
    assert!(matches!(sw8.window(&Request::FileRemove { agent, id: mine }), Ok(Reply::MessageBox(_))));
    assert!(own.exists() && file().is_none());
    // A stop gives the files back too.
    sw8.ok(&["agent", "prompt", "x", "later", "--file", own.to_str().unwrap(), "--project", "a"]);
    let withdrawn = sw8.ok(&["agent", "interrupt", "x", "--project", "a"]);
    assert!(withdrawn.contains(own.to_str().unwrap()), "{withdrawn}");
}
