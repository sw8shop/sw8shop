//! `sw8shop machine connect` through the real executable, with a stand-in for `ssh` that leads to the sw8shop of
//! another instance. No network, no account and no key of the real user.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::Output,
};
use sw8_protocol::{
    client::{Machine, Notice, Reply, Request},
    local_id,
};
use sw8_tests::{Instance, sw8shop};

const SSH: &str = r#"#!/bin/sh
[ "$1" = -G ] && exec /usr/bin/ssh -F /dev/null "$@"
for last; do target=$before; before=$last; done
case "$*" in *BatchMode=yes*StrictHostKeyChecking=yes*) ;; *) exit 9 ;; esac
case "$target" in
me@studio|me@elsewhere) HOME="$OTHER/home" SW8SHOP_HOME="$OTHER" PATH=/usr/bin:/bin exec /bin/sh -c "$last" ;;
changed) echo "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!
Host key verification failed." >&2; exit 255 ;;
off) echo "ssh: connect to host off port 22: Connection refused" >&2; exit 255 ;;
closed) exit 255 ;;
*) echo "$target: Permission denied (publickey)." >&2; exit 255 ;;
esac
"#;

#[test]
fn a_computer_connects_over_the_ssh_of_the_user_and_nothing_changes_there() {
    let (here, studio) = (Instance::new(), Instance::new());
    let (dir, other) = (here.home().0, studio.home().0);
    for folder in [&dir, &other] {
        fs::create_dir_all(folder.join("home/.ssh")).unwrap();
        fs::create_dir_all(folder.join("home/.local/bin")).unwrap();
        symlink(sw8shop(), folder.join("home/.local/bin/sw8shop")).unwrap();
    }
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(dir.join("bin/ssh"), SSH.replace("$OTHER", other.to_str().unwrap())).unwrap();
    fs::set_permissions(dir.join("bin/ssh"), fs::Permissions::from_mode(0o755)).unwrap();
    // What an earlier version left: a computer with a full login, and a phone.
    let keys = dir.join("home/.ssh/authorized_keys");
    let left = "ssh-ed25519 AAAA workshop sw8shop:8c3e4f9a-0000-4000-8000-000000000000\n\
                restrict,command=\"exec sw8shop peer serve\" ssh-ed25519 BBBB sw8shop:iPhone\n";
    fs::write(&keys, left).unwrap();
    fs::remove_file(dir.join("told-logins")).unwrap();
    studio.ok(&["project", "ls"]);

    let run = |args: &[&str]| -> Output {
        let mut command = here.command(args);
        command.env("HOME", dir.join("home")).env("PATH", format!("{}/bin:/usr/bin:/bin", dir.display()));
        command.output().unwrap()
    };
    let says = |target: &str| {
        let out = run(&["machine", "connect", target]);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        String::from_utf8(out.stderr).unwrap()
    };
    // The user's key is only read.
    assert!(says("me@locked").contains("ssh-keygen -t ed25519"));
    fs::write(dir.join("home/.ssh/id_ed25519.pub"), "ssh-ed25519 CCCC me@here\n").unwrap();
    let login = says("me@locked");
    assert!(
        login.contains("'ssh-ed25519 CCCC'") && login.contains("Permission denied (publickey)"),
        "{login}"
    );
    assert!(says("changed").contains("changed has another key than before."));
    assert!(says("off").contains("off does not answer to ssh."));
    assert!(says("closed").contains("closed does not answer to ssh."));
    assert!(says("a -oProxyCommand=x").contains("is not an ssh target"));

    let machines =
        || -> Vec<Machine> { serde_json::from_slice(&run(&["--json", "machine", "ls"]).stdout).unwrap() };
    // An SSH host at the same address becomes this computer and keeps its name.
    assert!(run(&["machine", "add", "me@studio", "Studio"]).status.success());
    let out = run(&["machine", "connect", "me@studio"]);
    assert!(out.status.success(), "{out:?}");
    let id = local_id(&studio.home().instance_id()).unwrap();
    let all = machines();
    assert_eq!((all.len(), all[0].id, all[0].name.as_deref()), (1, id, Some("Studio")));
    // At another address the id alone does not prove that it is the same computer.
    assert!(says("me@elsewhere").contains("does not prove it"));
    assert_eq!(machines(), all);

    assert_eq!(fs::read_to_string(&keys).unwrap(), left);
    assert_eq!(fs::read_dir(other.join("home/.ssh")).unwrap().count(), 0);
    // The user hears once of the full login that is still there.
    let Reply::Notices { notices, .. } = here.window(&Request::Notices { after: None }).unwrap() else {
        panic!()
    };
    let texts: Vec<&str> = notices.iter().map(|n: &Notice| n.text.as_str()).collect();
    assert_eq!(texts, ["workshop can still log in to this computer with full ssh access."]);

    // An older sw8shop that pairs, and the line that it gives its user.
    let old = String::from_utf8(run(&["peer", "pair"]).stdout).unwrap();
    let Ok(Reply::Error(e)) = serde_json::from_str(&old) else { panic!("{old}") };
    assert!(e.message.contains("no longer pairs"));
    let line = run(&["peer", "key", &id.to_string(), "ssh-ed25519", "DDDD", "old"]);
    assert!(!line.status.success() && String::from_utf8_lossy(&line.stderr).contains("no longer pairs"));
    // Only the user ends the old login, and the phone keeps its own.
    assert!(run(&["machine", "logins", "--remove", "workshop"]).status.success());
    assert_eq!(fs::read_to_string(&keys).unwrap(), left.lines().last().unwrap().to_owned() + "\n");
    assert!(run(&["machine", "remove", "me@studio"]).status.success());
    assert!(machines().is_empty());
}
