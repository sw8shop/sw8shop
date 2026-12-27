//! A project folder moves and gets copied, between two instances that stand for two Macs.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};
use sw8_protocol::client::{AddonSelection, Agent, Hello, Project, ProjectState, Reply, Request};
use sw8_tests::{Instance, Wire, code};

fn mac() -> Instance {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    sw8
}

/// Creates the project of this folder or opens the one that is there. Both come off, and the user turns it
/// on.
fn add(sw8: &Instance, folder: &Path) -> Project {
    let path = folder.to_str().unwrap();
    let project: Project = match folder.join(".sw8shop/project.json").exists() {
        true => sw8.json(&["project", "open", path]),
        false => {
            sw8.json(&["project", "create", folder.file_name().unwrap().to_str().unwrap(), "--path", path])
        }
    };
    match project.state {
        ProjectState::Off => sw8.json(&["project", "on", &project.id.to_string()]),
        _ => project,
    }
}

fn settings(folder: &Path) -> Value {
    serde_json::from_slice(&fs::read(folder.join(".sw8shop/project.json")).unwrap()).unwrap()
}

fn save(folder: &Path, settings: &Value) {
    fs::write(folder.join(".sw8shop/project.json"), settings.to_string()).unwrap();
}

fn copy(from: &Path, to: &Path) {
    assert!(Command::new("/bin/cp").arg("-Rp").args([from, to]).status().unwrap().success());
}

fn install(sw8: &Instance, version: &str, text: &str) {
    let folder = sw8.home().0.join(format!("source-{version}"));
    fs::create_dir_all(&folder).unwrap();
    let manifest = format!(
        "id = \"hello\"\nname = \"Hello\"\nversion = \"{version}\"\n\
         [[actions]]\nid = \"say\"\ntitle = \"Say\"\ncommand = [\"./say\"]\n"
    );
    fs::write(folder.join("sw8shop-addon.toml"), manifest).unwrap();
    fs::write(folder.join("say"), format!("#!/bin/sh\ntouch ran\nprintf '{text}'\n")).unwrap();
    fs::set_permissions(folder.join("say"), fs::Permissions::from_mode(0o755)).unwrap();
    sw8.ok(&["addon", "install", "--yes", folder.to_str().unwrap()]);
}

fn selection(sw8: &Instance, project: &str) -> AddonSelection {
    let mut all: Vec<AddonSelection> = sw8.json(&["addon", "ls", "--project", project]);
    assert_eq!(all.len(), 1);
    all.remove(0)
}

fn say(sw8: &Instance, project: &Project) -> String {
    let project = project.id.to_string();
    let out: Output = sw8.run(&["addon", "run", "--project", &project, "--", "hello", "say"]);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_folder_is_the_project() {
    let (one, two) = (mac(), mac());
    let first = one.home().0.join("p");
    fs::create_dir(&first).unwrap();
    let original = add(&one, &first);
    install(&one, "1.0.0", "from one");
    one.ok(&["addon", "enable", "hello", "--project", "p"]);
    assert_eq!(settings(&first)["addons"], json!({ "hello": null }));
    assert!(!first.join(".sw8shop/packages").exists());
    // An agent with a conversation, as its provider left it.
    let mut file = settings(&first);
    let agent = "6f2d3f0c-6f5c-4f7e-9c55-0a2f5f6f7a01";
    file["agents"] = json!([{
        "id": agent, "name": "x", "provider": "hello",
        "used": true, "session": { "id": "native-1" },
    }]);
    save(&first, &file);
    fs::create_dir_all(first.join(".sw8shop/data/hello")).unwrap();
    fs::write(first.join(".sw8shop/data/hello/chat"), "history").unwrap();

    // A copy on the same Mac is another project from the start.
    let second = one.home().0.join("q");
    copy(&first, &second);
    let found: Project = one.json(&["project", "open", second.to_str().unwrap()]);
    assert_eq!(found.state, ProjectState::Off, "its agents wait for the user");
    let twin = add(&one, &second);
    assert!(twin.id == found.id && twin.name == "q" && twin.id != original.id);
    assert_eq!(add(&one, &first), original);
    let copied = settings(&second);
    assert_ne!(copied["agents"][0]["id"], agent);
    assert_eq!(copied["agents"][0]["session"], json!({ "id": "native-1", "copied": true }));
    assert_ne!(settings(&first)["agents"][0]["session"]["copied"], true);

    // A move on the same Mac keeps everything, but not while something runs.
    let moved = one.home().0.join("moved");
    one.ok(&["terminal", "start", "--project", "p", "--", "/bin/cat"]);
    fs::rename(&first, &moved).unwrap();
    let refused = one.run(&["--json", "project", "open", moved.to_str().unwrap()]);
    assert_eq!(code(&refused), "invalid_request");
    one.ok(&["project", "off", "p"]);
    assert_eq!(one.json::<Vec<Project>>(&["project", "ls"]), std::slice::from_ref(&twin));
    assert_eq!(add(&one, &moved).id, original.id);
    assert_eq!(settings(&moved)["agents"][0]["id"], agent);

    // The other Mac uses its own release of the addon.
    install(&two, "1.0.0", "from two");
    let other = two.home().0.join("other");
    fs::create_dir(&other).unwrap();
    let other = add(&two, &other);
    two.ok(&["addon", "enable", "hello", "--project", "other"]);
    let there = two.home().0.join("p");
    copy(&moved, &there);
    let _ = fs::remove_file(there.join("ran"));
    let arrived = add(&two, &there);
    assert_ne!(arrived.id, original.id);
    // Its provider must be able to ask if this login may see the conversation. A second copy here
    // shares it with the first one.
    assert_eq!(settings(&there)["agents"][0]["session"], json!({ "id": "native-1", "copied": false }));
    let again = two.home().0.join("again");
    copy(&moved, &again);
    add(&two, &again);
    assert_eq!(settings(&again)["agents"][0]["session"]["copied"], true);
    fs::remove_dir_all(&again).unwrap();
    assert!(!there.join("ran").exists(), "nothing of the folder runs by itself");
    assert_eq!(fs::read_to_string(there.join(".sw8shop/data/hello/chat")).unwrap(), "history");
    let agents: Vec<Agent> = two.json(&["agent", "ls"]);
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].project, arrived.id);
    assert_eq!(agents[0].native_session.as_deref(), Some("native-1"));
    for _ in 0..2 {
        assert_eq!((&say(&two, &arrived)[..], &say(&two, &other)[..]), ("from two", "from two"));
        two.ok(&["daemon", "stop"]);
        two.ok(&["project", "ls"]);
    }

    // Without its folder it is gone, and the other one stays.
    fs::remove_dir_all(&there).unwrap();
    assert_eq!(two.json::<Vec<Project>>(&["project", "ls"]), [other]);
}

#[test]
fn a_deleted_project_ends_its_terminals_and_comes_back_when_it_is_opened() {
    let sw8 = mac();
    let folder = sw8.home().projects().join("p");
    fs::create_dir_all(&folder).unwrap();
    let project = add(&sw8, &folder);
    sw8.ok(&["terminal", "start", "--project", "p", "--", "/bin/cat"]);
    let said = sw8.ok(&["project", "delete", "p"]);
    assert!(said.contains("Its folder stays in"), "{said}");
    assert!(sw8.json::<Vec<Value>>(&["terminal", "ls"]).is_empty(), "its terminal ended");
    assert!(sw8.json::<Vec<Project>>(&["project", "ls"]).is_empty());
    assert!(folder.join(".sw8shop/project.json").exists());
    let gone = sw8.run(&["--json", "project", "delete", &project.id.to_string()]);
    assert_eq!(code(&gone), "not_found");
    // This computer forgot it, so it comes back like a folder from another one.
    let back: Project = sw8.json(&["project", "open", folder.to_str().unwrap()]);
    assert_eq!((&back.name[..], back.state), ("p", ProjectState::Off));
    assert_eq!(sw8.json::<Vec<Project>>(&["project", "ls"]), [back]);
}

#[test]
fn a_missing_addon_waits_for_its_install() {
    let (one, two) = (mac(), mac());
    let folder = one.home().0.join("p");
    fs::create_dir(&folder).unwrap();
    add(&one, &folder);
    install(&one, "1.0.0", "old");
    one.ok(&["addon", "enable", "hello", "--project", "p"]);
    // As sw8shop up to 0.1.25 could write it.
    let mut file = settings(&folder);
    file["addons"]["hello"] = json!("0.9.0");
    save(&folder, &file);

    let project = add(&two, &folder);
    let found = selection(&two, "p");
    assert!(found.missing && found.version.is_none() && found.problem.is_some(), "{found:?}");
    assert_eq!(
        code(&two.run(&["--json", "addon", "run", "--project", "p", "--", "hello", "say"])),
        "not_found"
    );
    assert!(!folder.join("ran").exists());

    // The wrong package is refused before anything of it is here.
    let mut wire = Wire::connect(&two.home().daemon_socket());
    wire.send(&Hello::default());
    assert!(matches!(wire.message(), Reply::Daemon(_)));
    let mut bring = |addon: &str, agreed: Option<&str>| {
        let path = one.home().0.join("source-1.0.0");
        let agreed = agreed.map(str::to_owned);
        wire.send(&Request::AddonInstall { path, agreed, addon: Some(addon.into()) });
        wire.message::<Reply>()
    };
    let Reply::Error(e) = bring("other", None) else { panic!("it was installed") };
    assert_eq!(e.message, "this folder has hello, not other");
    // Not from sw8shop, so the user agrees to exactly this content.
    let Reply::AddonForeign(foreign) = bring("hello", None) else { panic!("it did not ask") };
    assert_eq!((&foreign.id[..], &foreign.version[..], &foreign.replaces), ("hello", "1.0.0", &None));
    assert!(matches!(bring("hello", Some("another")), Reply::AddonForeign(_)));
    assert!(selection(&two, "p").missing);
    assert!(matches!(bring("hello", Some(&foreign.digest)), Reply::AddonPackage(_)));
    assert!(matches!(bring("hello", None), Reply::AddonPackage(_)));
    let found = selection(&two, "p");
    assert!(!found.missing && found.problem.is_none(), "{found:?}");
    assert_eq!(say(&two, &project), "old");

    // A damaged release is a problem too, but it is not missing.
    fs::remove_dir_all(two.home().packages().join(found.release.unwrap())).unwrap();
    two.ok(&["daemon", "stop"]);
    two.ok(&["project", "ls"]);
    let found = selection(&two, "p");
    assert!(!found.missing && found.problem.is_some(), "{found:?}");
}

#[test]
fn a_wrong_folder_is_refused_and_stays_as_it_is() {
    let (one, two) = (mac(), mac());
    let folder = one.home().0.join("p");
    fs::create_dir(&folder).unwrap();
    add(&one, &folder);
    install(&one, "1.0.0", "x");
    one.ok(&["addon", "enable", "hello", "--project", "p"]);
    let good = settings(&folder);
    let refused = || {
        let before = settings(&folder);
        let out = two.run(&["--json", "project", "open", folder.to_str().unwrap()]);
        assert!(!out.status.success());
        assert_eq!(settings(&folder), before);
        assert!(two.json::<Vec<Project>>(&["project", "ls"]).is_empty());
    };
    let change = |change: &dyn Fn(&mut Value)| {
        let mut file = good.clone();
        change(&mut file);
        save(&folder, &file);
        refused();
    };
    change(&|file| file["format"] = json!(2));
    change(&|file| file["unknown"] = json!(1));
    change(&|file| file["addons"]["hello"] = json!({ "pin": "1.0.0" }));
    change(&|file| file["addons"] = json!({ "../../x": null }));
    // An argument of a CLI, and on Windows a hidden stream of the file `a`.
    for session in ["--version", "a:b"] {
        let agent = json!([{
            "id": "6f2d3f0c-6f5c-4f7e-9c55-0a2f5f6f7a01", "name": "x", "provider": "hello",
            "session": { "id": session },
        }]);
        change(&|file| file["agents"] = agent.clone());
    }
    save(&folder, &good);

    // The folder of sw8shop itself.
    let home = one.home().0.join("user");
    fs::create_dir_all(home.join(".sw8shop")).unwrap();
    fs::write(home.join(".sw8shop/state.db"), "").unwrap();
    let create = ["--json", "project", "create", "user", "--path", home.to_str().unwrap()];
    assert_eq!(code(&one.run(&create)), "invalid_request");
}

/// With the fake addon of the agent tests, whose conversations are files in the data of the project.
#[test]
fn a_conversation_moves_and_a_copy_goes_its_own_way() {
    const ROBOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/robot");
    let (one, two) = (mac(), mac());
    one.ok(&["addon", "install", "--yes", ROBOT]);
    let first = one.home().0.join("p");
    fs::create_dir(&first).unwrap();
    add(&one, &first);
    one.ok(&["addon", "enable", "robot", "--project", "p"]);
    one.ok(&["agent", "add", "x", "--project", "p", "--provider", "robot"]);
    let tell = |sw8: &Instance, agent: &Agent, text: &str| {
        sw8.ok(&["agent", "prompt", &agent.id.to_string(), text, "--wait"]);
    };
    // The only agent of this project, after its start.
    let start = |sw8: &Instance, project: &Project| {
        let find = || {
            let mut all: Vec<Agent> = sw8.json(&["agent", "ls"]);
            all.retain(|agent| agent.project == project.id);
            assert_eq!(all.len(), 1);
            all.remove(0)
        };
        sw8.ok(&["agent", "start", &find().id.to_string()]);
        find()
    };
    let how = |folder: &Path| {
        let starts = fs::read_to_string(folder.join("starts")).unwrap();
        starts.lines().last().unwrap().split(' ').next().unwrap().to_owned()
    };
    let remembers = |sw8: &Instance, agent: &Agent, word: &str| {
        tell(sw8, agent, "recall");
        let text = sw8.ok(&["agent", "read", &agent.id.to_string()]);
        // A loud robot answers in capitals.
        let found = text.to_uppercase().contains(&format!("WORD={word}").to_uppercase());
        assert!(found, "{text}");
    };

    let original = add(&one, &first);
    start(&one, &original);
    // An option is what the user allowed for this agent on this computer.
    one.ok(&["agent", "control", "x", "loud"]);
    let x = start(&one, &original);
    let options = |folder: &Path| {
        let asks = fs::read_to_string(folder.join("asks")).unwrap();
        serde_json::from_str::<Value>(asks.lines().last().unwrap()).unwrap()["options"].clone()
    };
    assert_eq!(options(&first), json!({ "loud": "yes" }));
    tell(&one, &x, "remember owl");
    one.ok(&["project", "off", "p"]);

    // To another Mac that never saw the addon: the same conversation goes on.
    let there = two.home().0.join("p");
    copy(&first, &there);
    let arrived = add(&two, &there);
    let id = two.json::<Vec<Agent>>(&["agent", "ls"])[0].id.to_string();
    assert_eq!(code(&two.run(&["--json", "agent", "start", &id])), "not_found");
    assert_eq!(fs::read(there.join("asks")).unwrap(), fs::read(first.join("asks")).unwrap());
    two.ok(&["addon", "install", "--yes", ROBOT]);
    let moved = start(&two, &arrived);
    assert_eq!((how(&there), &moved.native_session), ("resume".into(), &x.native_session));
    remembers(&two, &moved, "owl");
    assert_eq!(options(&there), json!({}));

    // On the same Mac both know the past, and nothing after the copy is shared.
    let second = one.home().0.join("q");
    copy(&first, &second);
    let twin = add(&one, &second);
    one.ok(&["project", "on", "p"]);
    let (x, y) = (start(&one, &original), start(&one, &twin));
    assert_eq!((how(&first), how(&second)), ("resume".into(), "fork".into()));
    assert_eq!((options(&first), options(&second)), (json!({ "loud": "yes" }), json!({})));
    assert_ne!(x.native_session, y.native_session);
    remembers(&one, &y, "owl");
    tell(&one, &y, "remember fox");
    remembers(&one, &x, "owl");
    one.ok(&["project", "off", "q"]);
    one.ok(&["project", "on", "q"]);
    let again = start(&one, &twin);
    assert_eq!((how(&second), &again.native_session), ("resume".into(), &y.native_session));
    remembers(&one, &again, "fox");
}
