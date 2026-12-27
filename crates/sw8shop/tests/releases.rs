//! The releases of one addon, through the real executable.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use sw8_protocol::client::{AddonPackage, AddonSelection, AddonUi, OfficialAddon, Publisher, Reply, Request};
use sw8_tests::{Instance, code, wait_for};

fn setup() -> Instance {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    for name in ["a", "b"] {
        let folder = sw8.home().0.join(name);
        fs::create_dir(&folder).unwrap();
        sw8.ok(&["project", "create", name, "--path", folder.to_str().unwrap()]);
        sw8.ok(&["project", "on", name]);
    }
    sw8
}

fn restart(sw8: &Instance) {
    sw8.ok(&["daemon", "stop"]);
    sw8.ok(&["project", "ls"]);
}

/// A package whose panel and actions tell its version. `wait` ends when the project has `go`.
fn write(sw8: &Instance, version: &str) -> PathBuf {
    let folder = sw8.home().0.join(format!("source-{version}"));
    fs::create_dir_all(folder.join("ui")).unwrap();
    let action = |id| format!("[[actions]]\nid = \"{id}\"\ntitle = \"x\"\ncommand = [\"./act\", \"{id}\"]\n");
    let manifest = format!("id = \"notes\"\nname = \"Notes\"\nversion = \"{version}\"\n");
    fs::write(folder.join("sw8shop-addon.toml"), manifest + &action("count") + &action("wait")).unwrap();
    fs::write(folder.join("ui/mod.json"), "{\"title\": \"Notes\"}").unwrap();
    fs::write(folder.join("ui/main.js"), format!("// {version}")).unwrap();
    fs::write(folder.join("version"), version).unwrap();
    let act = "#!/bin/sh\necho $1 >> runs\nif [ $1 = wait ]; then while [ ! -e go ]; do sleep 0.02; done; fi\n\
               cat \"${0%/*}/version\"\n";
    fs::write(folder.join("act"), act).unwrap();
    fs::set_permissions(folder.join("act"), fs::Permissions::from_mode(0o755)).unwrap();
    folder
}

fn install(sw8: &Instance, version: &str) -> AddonPackage {
    sw8.json(&["addon", "install", "--yes", write(sw8, version).to_str().unwrap()])
}

/// The only addon of the project.
fn selection(sw8: &Instance, project: &str) -> AddonSelection {
    let mut all: Vec<AddonSelection> = sw8.json(&["addon", "ls", "--project", project]);
    assert_eq!(all.len(), 1);
    all.remove(0)
}

fn versions(sw8: &Instance) -> [Option<String>; 2] {
    ["a", "b"].map(|project| selection(sw8, project).version)
}

fn both(version: &str) -> [Option<String>; 2] {
    [Some(version.into()), Some(version.into())]
}

fn packages(sw8: &Instance) -> usize {
    fs::read_dir(sw8.home().packages()).unwrap().count()
}

fn ui(sw8: &Instance, project: &str) -> AddonUi {
    sw8.panel(project, "notes").unwrap()
}

fn add(sw8: &Instance) {
    for project in ["a", "b"] {
        sw8.ok(&["addon", "enable", "notes", "--project", project]);
    }
}

#[test]
fn every_project_uses_the_newest_release() {
    let sw8 = setup();
    let first = install(&sw8, "1.9.0");
    assert_eq!(first.publisher, Publisher::ThirdParty);
    add(&sw8);
    // As sw8shop up to 0.1.25 could write it. The next change of the file drops it.
    let file = sw8.home().0.join("b/.sw8shop/project.json");
    let text = fs::read_to_string(&file).unwrap();
    let old = text.replace("\"notes\": null", "\"notes\": \"1.9.0\"");
    assert_ne!(old, text);
    fs::write(&file, old).unwrap();

    // Numbers, not text: 1.10 is newer than 1.9.
    let second = install(&sw8, "1.10.0");
    assert_ne!(first.release, second.release);
    for _ in 0..2 {
        assert_eq!((versions(&sw8), packages(&sw8)), (both("1.10.0"), 1));
        let ui = ui(&sw8, "b");
        assert_eq!((&*ui.source, &ui.version, &ui.release), ("// 1.10.0", &second.version, &second.release));
        assert_eq!(sw8.json::<Vec<AddonPackage>>(&["addon", "ls"]), std::slice::from_ref(&second));
        restart(&sw8);
    }
    assert_eq!(selection(&sw8, "b").page.as_deref(), Some("Notes"));
    sw8.ok(&["project", "rename", "b", "c"]);
    sw8.ok(&["project", "rename", "c", "b"]);
    assert_eq!(fs::read_to_string(&file).unwrap(), text);

    // The same content again is the same release. Other content needs another version, and an older version
    // does not come back.
    assert_eq!(install(&sw8, "1.10.0").release, second.release);
    let changed = write(&sw8, "1.10.0");
    fs::set_permissions(changed.join("version"), fs::Permissions::from_mode(0o755)).unwrap();
    for refused in [changed, write(&sw8, "1.9.0")] {
        let refused = sw8.run(&["--json", "addon", "install", "--yes", refused.to_str().unwrap()]);
        assert_eq!(code(&refused), "invalid_request");
    }
    assert_eq!((versions(&sw8), packages(&sw8)), (both("1.10.0"), 1));

    install(&sw8, "2.0.0-beta.1");
    assert_eq!(versions(&sw8), both("2.0.0-beta.1"));
    assert_eq!(sw8.window(&Request::AddonSelect {}).unwrap_err(), "invalid_request");
}

#[test]
fn a_version_must_be_semantic() {
    let sw8 = setup();
    let refused = sw8.run(&["--json", "addon", "install", "--yes", write(&sw8, "spring").to_str().unwrap()]);
    assert_eq!(code(&refused), "invalid_request");
    assert_eq!(fs::read_dir(sw8.home().packages()).unwrap().count(), 0);
}

fn cli(sw8: &Instance, project: &str, action: &str) -> Output {
    sw8.run(&["--json", "addon", "run", "--project", project, "--", "notes", action])
}

/// As a panel of `release` runs the action, or the CLI with `None`.
fn run(sw8: &Instance, project: &str, action: &str, release: Option<&str>) -> Result<String, String> {
    let (project, addon, action) = (Some(sw8.project(project).id), "notes".into(), action.into());
    let (release, input) = (release.map(Into::into), serde_json::Value::Null);
    match sw8.window(&Request::AddonRun { project, addon, action, release, input })? {
        Reply::AddonOutput(output) => Ok(output.stdout),
        other => panic!("{other:?}"),
    }
}

/// What started in the project, one line each.
fn started(sw8: &Instance, project: &str) -> String {
    fs::read_to_string(sw8.home().0.join(project).join("runs")).unwrap_or_default()
}

#[test]
fn a_panel_never_starts_the_action_of_another_release() {
    let sw8 = setup();
    let first = install(&sw8, "1.0.0").release;
    add(&sw8);
    assert_eq!(run(&sw8, "a", "count", Some("other")).unwrap_err(), "stale_release");

    std::thread::scope(|s| {
        // It starts with 1.0.0 and reads its files after 2.0.0 is there.
        let running = s.spawn(|| run(&sw8, "a", "wait", Some(&first)));
        wait_for("the action runs", || started(&sw8, "a").ends_with("wait\n").then_some(()));
        let second = install(&sw8, "2.0.0").release;
        assert_eq!((versions(&sw8), packages(&sw8)), (both("2.0.0"), 2));
        // The panel of 1.0.0 is still open.
        let before = started(&sw8, "a");
        assert_eq!(run(&sw8, "a", "count", Some(&first)).unwrap_err(), "stale_release");
        assert_eq!(started(&sw8, "a"), before, "nothing started");

        assert_eq!(run(&sw8, "a", "count", Some(&second)).unwrap(), "2.0.0");
        assert_eq!(run(&sw8, "a", "count", None).unwrap(), "2.0.0");
        fs::write(sw8.home().0.join("a/go"), "").unwrap();
        assert_eq!(running.join().unwrap().unwrap(), "1.0.0");
    });
    restart(&sw8);
    assert_eq!((versions(&sw8), packages(&sw8)), (both("2.0.0"), 1), "nothing runs from 1.0.0 now");
}

/// One file of the release changes by accident.
#[test]
fn a_damaged_release_is_refused_until_its_content_is_back() {
    for file in ["ui/main.js", "act", "sw8shop-addon.toml", "version", "extra"] {
        let sw8 = setup();
        let release = install(&sw8, "2.0.0").release;
        add(&sw8);
        let copy = sw8.home().packages().join(&release);
        let damage = || {
            let mut content = fs::read(copy.join(file)).unwrap_or_default();
            // A valid file of each kind, so only its content tells.
            content.extend(if file.ends_with(".js") { &b"\n//"[..] } else { b"\n#" });
            fs::write(copy.join(file), content).unwrap();
        };
        let panel = || sw8.panel("a", "notes");
        let repair = || {
            assert_eq!(install(&sw8, "2.0.0").release, release);
            assert_eq!(versions(&sw8), both("2.0.0"));
            assert_eq!(ui(&sw8, "a").source, "// 2.0.0");
            assert_eq!(run(&sw8, "a", "count", Some(&release)).unwrap(), "2.0.0");
        };
        repair();

        // While the daemon runs, a click looks at the files that it uses.
        damage();
        let before = started(&sw8, "a");
        let manifest = file == "sw8shop-addon.toml";
        if manifest || file == "ui/main.js" {
            assert_eq!(panel().unwrap_err(), "not_found", "{file}");
        }
        if manifest || file == "act" {
            let out = cli(&sw8, "a", "count");
            assert_eq!(code(&out), "not_found", "{file}");
            assert!(String::from_utf8_lossy(&out.stderr).contains("install the same content"), "{out:?}");
            assert_eq!(started(&sw8, "a"), before, "nothing started");
        }
        repair();

        // A start looks at everything.
        damage();
        restart(&sw8);
        let a = selection(&sw8, "a");
        assert!(a.version.is_none() && a.problem.unwrap().starts_with("release 2.0.0 of"), "{file}");
        assert_eq!(
            (panel().unwrap_err(), run(&sw8, "a", "count", Some(&release)).unwrap_err()),
            ("not_found".into(), "not_found".into())
        );
        // An older one does not help, a newer one does.
        let older = sw8.run(&["--json", "addon", "install", "--yes", write(&sw8, "1.5.0").to_str().unwrap()]);
        assert_eq!(code(&older), "invalid_request");
        if file == "extra" {
            install(&sw8, "3.0.0");
            for _ in 0..2 {
                assert_eq!(versions(&sw8), both("3.0.0"));
                restart(&sw8);
            }
            continue;
        }
        repair();
        restart(&sw8);
        repair();
        assert_eq!(packages(&sw8), 1, "the damaged copies are gone");
    }
}

/// Signs the files of `feed` with this home's key, and makes the home take `<home>/feed` as its source of
/// updates.
fn sign(sw8: &Instance, feed: &Path) {
    let home = sw8.home().0;
    let key = home.join("key");
    let run = |command: &mut Command| assert!(command.status().unwrap().success(), "{command:?}");
    if !key.exists() {
        run(Command::new("/usr/bin/ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"])
            .arg(&key));
    }
    let mut files: Vec<_> = fs::read_dir(feed).unwrap().map(|e| e.unwrap()).collect();
    files.retain(|e| {
        e.file_type().unwrap().is_file() && !e.file_name().to_string_lossy().starts_with("SHA256SUMS")
    });
    let mut files: Vec<_> = files.into_iter().map(|e| e.file_name()).collect();
    files.sort();
    let sums =
        Command::new("/usr/bin/shasum").arg("-a").arg("256").args(&files).current_dir(feed).output().unwrap();
    fs::write(feed.join("SHA256SUMS"), sums.stdout).unwrap();
    let _ = fs::remove_file(feed.join("SHA256SUMS.sig"));
    run(Command::new("/usr/bin/ssh-keygen")
        .args(["-q", "-Y", "sign", "-n", "sw8shop-release", "-f"])
        .arg(&key)
        .arg(feed.join("SHA256SUMS")));
    fs::create_dir_all(home.join("update")).unwrap();
    fs::write(home.join("update/url"), format!("file://{}", home.join("feed").display())).unwrap();
    let public = fs::read_to_string(home.join("key.pub")).unwrap();
    fs::write(home.join("update/allowed_signers"), format!("sw8shop {public}")).unwrap();
}

/// The signed list of the official addon notes with these releases of `write`, as the site has it, and the
/// signed release.json that names notes as official. Again: the list names only the new ones.
fn feed(sw8: &Instance, versions: &[&str]) -> PathBuf {
    let root = sw8.home().0.join("feed");
    let feed = root.join("addons/notes");
    fs::create_dir_all(&feed).unwrap();
    let mut entries = vec![];
    for version in versions {
        let packed = sw8.home().0.join(format!("packed-{version}"));
        fs::create_dir(&packed).unwrap();
        let folder = packed.join("sw8shop-addon-notes");
        fs::rename(write(sw8, version), &folder).unwrap();
        entries.push(sw8.ok(&["--json", "addon", "digest", folder.to_str().unwrap()]).trim().to_owned());
        let tar = Command::new("/usr/bin/tar")
            .env("COPYFILE_DISABLE", "1")
            .arg("-czf")
            .arg(feed.join(format!("sw8shop-addon-notes-{version}-{}.tar.gz", sw8_platform::TARGET)))
            .arg("-C")
            .arg(&packed)
            .arg("sw8shop-addon-notes")
            .status()
            .unwrap();
        assert!(tar.success());
    }
    fs::write(feed.join("addons.json"), format!("{{\"addons\":[{}]}}", entries.join(","))).unwrap();
    sign(sw8, &feed);
    fs::write(root.join("release.json"), r#"{"version":"9.0.0","addons":["notes"]}"#).unwrap();
    sign(sw8, &root);
    feed
}

#[test]
fn official_releases_come_from_the_signed_list() {
    let sw8 = setup();
    let folder = feed(&sw8, &["1.0.0"]);
    let listed: Vec<OfficialAddon> = sw8.json(&["addon", "ls", "--official"]);
    assert_eq!(listed.iter().map(|a| (&*a.id, &*a.version)).collect::<Vec<_>>(), [("notes", "1.0.0")]);
    let word = sw8.command(&["addon", "install", "a"]).current_dir(sw8.home().0).output().unwrap();
    assert!(String::from_utf8_lossy(&word.stderr).contains("sw8shop addon install ./a"), "{word:?}");
    // Downloads of the list at the same time, as from two windows.
    let at_once: Vec<_> = (0..8)
        .map(|_| sw8.command(&["addon", "ls", "--official"]).stdout(Stdio::null()).spawn().unwrap())
        .collect();
    assert!(at_once.into_iter().all(|mut child| child.wait().unwrap().success()));

    let first: AddonPackage = sw8.json(&["addon", "install", "notes"]);
    assert_eq!((&*first.version, first.publisher), ("1.0.0", Publisher::Official));
    let used: Vec<AddonSelection> = sw8.json(&["addon", "ls", "--project", "a"]);
    assert!(used.is_empty(), "it is enabled nowhere");
    // A resend after a lost reply changes nothing.
    assert_eq!(sw8.json::<AddonPackage>(&["addon", "install", "notes"]), first);
    add(&sw8);

    // The site keeps only the newest one. What is installed stays official, also after a restart.
    feed(&sw8, &["1.1.0"]);
    let _: Vec<OfficialAddon> = sw8.json(&["addon", "ls", "--official"]);
    restart(&sw8);
    assert_eq!(sw8.json::<Vec<AddonPackage>>(&["addon", "ls"]), [first]);

    // Only the archive that the signed sums name installs.
    let archive = folder.join(format!("sw8shop-addon-notes-1.1.0-{}.tar.gz", sw8_platform::TARGET));
    let good = fs::read(&archive).unwrap();
    fs::write(&archive, "another").unwrap();
    let out = sw8.run(&["addon", "update"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("is not the one that SHA256SUMS names"), "{out:?}");
    assert_eq!(versions(&sw8), both("1.0.0"), "the working one stays");
    fs::write(&archive, good).unwrap();

    let updated: Vec<AddonPackage> = sw8.json(&["addon", "update"]);
    assert_eq!(
        updated.iter().map(|p| (&*p.version, p.publisher)).collect::<Vec<_>>(),
        [("1.1.0", Publisher::Official)]
    );
    let nothing: Vec<AddonPackage> = sw8.json(&["addon", "update"]);
    assert!(nothing.is_empty());
    assert_eq!((versions(&sw8), packages(&sw8)), (both("1.1.0"), 1));

    // The question before a foreign one says what it replaces.
    let foreign = Request::AddonInstall { path: write(&sw8, "1.2.0"), agreed: None, addon: None };
    let Ok(Reply::AddonForeign(foreign)) = sw8.window(&foreign) else { panic!("it did not ask") };
    assert_eq!(foreign.replaces.as_deref(), Some("the official Notes 1.1.0"));

    // A list names only releases of its own addon, because the same key signs every list.
    let list = folder.join("addons.json");
    let text = fs::read_to_string(&list).unwrap();
    fs::write(&list, text.replacen("\"id\":\"notes\"", "\"id\":\"other\"", 1)).unwrap();
    sign(&sw8, &folder);
    let out = sw8.run(&["addon", "install", "notes"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("the list of notes names other"), "{out:?}");
    fs::write(&list, text).unwrap();
    sign(&sw8, &folder);

    // Only a signature of a trusted key counts, also for the kept list.
    fs::remove_file(sw8.home().0.join("key")).unwrap();
    fs::remove_file(sw8.home().0.join("key.pub")).unwrap();
    let trusted = fs::read(sw8.home().0.join("update/allowed_signers")).unwrap();
    sign(&sw8, &folder);
    fs::write(sw8.home().0.join("update/allowed_signers"), trusted).unwrap();
    let out = sw8.run(&["--json", "addon", "ls", "--official"]);
    assert_eq!(code(&out), "not_ready");
    fs::write(sw8.home().0.join("update/allowed_signers"), "").unwrap();
    restart(&sw8);
    let all: Vec<AddonPackage> = sw8.json(&["addon", "ls"]);
    assert_eq!(all[0].publisher, Publisher::ThirdParty);
}
