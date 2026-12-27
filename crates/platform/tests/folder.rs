//! The folder module with real files, links and junctions.
#![cfg(feature = "folder")]

use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::PathBuf,
    sync::mpsc,
    thread,
    time::Duration,
};
use sw8_platform::folder::{Folder, Kind, links};

struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp() -> Temp {
    let path =
        std::env::temp_dir().join(format!("sw8-folder-{}-{:?}", std::process::id(), thread::current().id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir(&path).unwrap();
    Temp(path)
}

fn kind_of<T>(result: std::io::Result<T>) -> ErrorKind {
    result.err().expect("an error").kind()
}

#[test]
fn files_are_made_renamed_and_removed() {
    let t = temp();
    let root = Folder::open(&t.0).unwrap();
    root.make("notes").unwrap();
    assert_eq!(kind_of(root.make("notes")), ErrorKind::AlreadyExists);
    let notes = root.folder("notes").unwrap();

    let mut file = notes.create("a.md", None).unwrap();
    file.write_all(b"one").unwrap();
    drop(file);
    assert_eq!(kind_of(notes.create("a.md", None)), ErrorKind::AlreadyExists);
    let (mut file, info) = notes.file("a.md").unwrap();
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    assert_eq!((text.as_str(), info.kind, info.size), ("one", Kind::File, 3));
    assert_eq!(links(&file).unwrap(), 1);
    assert!(info.modified > 1_700_000_000);

    // A new file replaces the old one in one step, while the old one is open, or not at all.
    let (old, _) = notes.file("a.md").unwrap();
    notes.create("b.md", Some(&old)).unwrap().write_all(b"two").unwrap();
    assert_eq!(kind_of(notes.rename("b.md", "a.md", false)), ErrorKind::AlreadyExists);
    notes.rename("b.md", "a.md", true).unwrap();
    drop(old);
    assert_eq!(fs::read_to_string(t.0.join("notes/a.md")).unwrap(), "two");
    assert_eq!(kind_of(notes.info("b.md")), ErrorKind::NotFound);
    notes.create("c.md", None).unwrap();
    notes.rename("c.md", "d.md", false).unwrap();
    notes.remove("d.md").unwrap();

    let mut entries = root.entries().unwrap();
    entries.extend(notes.entries().unwrap());
    let entries: Vec<_> = entries.iter().map(|(name, info)| (name.as_str(), info.kind, info.size)).collect();
    assert_eq!(entries, [("notes", Kind::Folder, entries[0].2), ("a.md", Kind::File, 3)]);
    assert_eq!(kind_of(root.folder("missing")), ErrorKind::NotFound);
    assert_eq!(kind_of(notes.folder("a.md")), ErrorKind::NotADirectory);

    assert!(notes.writable("a.md").unwrap());
    let before = fs::metadata(t.0.join("notes/a.md")).unwrap().permissions();
    let mut read_only = before.clone();
    read_only.set_readonly(true);
    fs::set_permissions(t.0.join("notes/a.md"), read_only).unwrap();
    assert!(!notes.writable("a.md").unwrap());
    fs::set_permissions(t.0.join("notes/a.md"), before).unwrap();

    fs::hard_link(t.0.join("notes/a.md"), t.0.join("hard.md")).unwrap();
    assert_eq!(links(&notes.file("a.md").unwrap().0).unwrap(), 2);
}

#[test]
fn names_stay_in_the_folder() {
    let t = temp();
    let root = Folder::open(&t.0).unwrap();
    let mut refused = vec!["", ".", "..", "a/b", "/a", "a\0b"];
    if cfg!(windows) {
        refused.extend([
            "a\\b",
            "..\\a",
            "a:b",
            "a.md:stream",
            "CON",
            "con.txt",
            "COM1",
            "lpt9.md",
            "a.",
            "a ",
            "a*",
            "a\u{1}",
        ]);
    }
    for name in refused {
        assert_eq!(kind_of(root.create(name, None)), ErrorKind::InvalidInput, "{name:?}");
        assert_eq!(kind_of(root.info(name)), ErrorKind::InvalidInput, "{name:?}");
    }
    for name in ["console.md", "COM10", "ölçü 🦆.md", ".hidden", "a b"] {
        root.create(name, None).unwrap();
    }
    assert_eq!(root.entries().unwrap().len(), 5);
}

#[test]
fn links_lead_nowhere() {
    let t = temp();
    let outside = t.0.join("outside");
    fs::create_dir_all(outside.join("in")).unwrap();
    fs::write(outside.join("secret.md"), "secret").unwrap();
    fs::create_dir(t.0.join("project")).unwrap();
    let project = Folder::open(&t.0.join("project")).unwrap();

    let mut linked = vec![];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, t.0.join("project/folder")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.md"), t.0.join("project/file.md")).unwrap();
        linked.extend([("folder", "outside"), ("file.md", "secret.md")]);
    }
    #[cfg(windows)]
    {
        let junction = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(t.0.join("project\\junction"))
            .arg(&outside)
            .output()
            .unwrap();
        assert!(junction.status.success(), "{junction:?}");
        linked.push(("junction", "outside"));
        // Symlinks need Developer Mode or an administrator.
        match std::os::windows::fs::symlink_file(outside.join("secret.md"), t.0.join("project\\file.md")) {
            Ok(()) => linked.push(("file.md", "secret.md")),
            Err(e) => eprintln!("no symlink: {e}"),
        }
        match std::os::windows::fs::symlink_dir(&outside, t.0.join("project\\folder")) {
            Ok(()) => linked.push(("folder", "outside")),
            Err(e) => eprintln!("no symlink: {e}"),
        }
    }
    for (name, target) in &linked {
        assert_eq!(kind_of(project.folder(name)), ErrorKind::NotADirectory, "{name}");
        assert_eq!(kind_of(project.file(name)), ErrorKind::NotADirectory, "{name}");
        assert_eq!(project.info(name).unwrap().kind, Kind::Link, "{name}");
        assert!(project.target(name).unwrap().ends_with(target), "{name}");
    }
    let mut kinds: Vec<_> =
        project.entries().unwrap().into_iter().map(|(name, info)| (name, info.kind)).collect();
    kinds.sort();
    let mut expected: Vec<_> = linked.iter().map(|(name, _)| (name.to_string(), Kind::Link)).collect();
    expected.sort();
    assert_eq!(kinds, expected);
    eprintln!("checked links: {linked:?}");
}

#[test]
fn one_lock_at_a_time() {
    let t = temp();
    let (tx, rx) = mpsc::channel();
    let first = Folder::open(&t.0).unwrap();
    let lock = first.lock().unwrap();
    let path = t.0.clone();
    let other = thread::spawn(move || {
        let second = Folder::open(&path).unwrap();
        let _lock = second.lock().unwrap();
        tx.send(()).unwrap();
    });
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "it waits");
    drop(lock);
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    other.join().unwrap();
}
