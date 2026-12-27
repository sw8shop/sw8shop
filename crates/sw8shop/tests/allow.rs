//! `sw8shop peer allow`, through the real executable, in a home of its own.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::{Command, Output},
};
use sw8_protocol::peer::over_ssh;
use sw8_tests::TempDir;

fn allow(home: &TempDir, name: &str, key: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sw8shop"))
        .args(["peer", "allow", name])
        .args(key.split(' '))
        .env("HOME", &home.0)
        .env("SW8SHOP_HOME", home.0.join("sw8"))
        .env_remove("SW8SHOP_TERMINAL")
        .output()
        .unwrap()
}

#[test]
fn a_phone_key_may_only_serve() {
    let home = TempDir::new();
    let ssh = home.0.join(".ssh");
    let file = ssh.join("authorized_keys");
    let key = home.0.join("phone");
    let made = Command::new("/usr/bin/ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "", "-f"])
        .arg(&key)
        .status()
        .unwrap();
    assert!(made.success());
    let public = fs::read_to_string(key.with_extension("pub")).unwrap();
    let public = public.trim_end();
    // Without its time, which must be there.
    let text = || {
        let text = fs::read_to_string(&file).unwrap();
        let words =
            |line: &str| line.split(' ').filter(|w| !w.starts_with("since=")).collect::<Vec<_>>().join(" ");
        text.lines().map(|line| words(line) + "\n").collect::<String>()
    };
    let line = |name: &str| {
        format!(
            "restrict,command=\"{}\" {public} sw8shop:{name}",
            over_ssh("peer serve").replace('"', "\\\"")
        )
    };

    assert!(allow(&home, "iPhone", public).status.success());
    assert_eq!(text(), format!("{}\n", line("iPhone")));
    assert!(fs::read_to_string(&file).unwrap().contains(" since="));
    assert_eq!(fs::metadata(&ssh).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    // ssh reads it as a key with options.
    let listed = Command::new("/usr/bin/ssh-keygen").arg("-lf").arg(&file).output().unwrap();
    assert!(listed.status.success(), "{}", String::from_utf8_lossy(&listed.stderr));

    // The same key again replaces its line, and the other keys stay.
    let mine = "ssh-rsa AAAAB3NzaC1yc2E me@mac";
    fs::write(&file, format!("{mine}\n{}", line("iPhone"))).unwrap();
    assert!(allow(&home, "iPad", public).status.success());
    assert_eq!(text(), format!("{mine}\n{}\n", line("iPad")));

    // Nothing else gets into the file, and nothing from an agent.
    let before = fs::read_to_string(&file).unwrap();
    let id = "8c3e4f9a-0000-4000-8000-000000000000";
    let agent = Command::new(env!("CARGO_BIN_EXE_sw8shop"))
        .args(["peer", "allow", "phone"])
        .args(public.split(' '))
        .env("HOME", &home.0)
        .env("SW8SHOP_HOME", home.0.join("sw8"))
        .env("SW8SHOP_TERMINAL", id)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&agent.stderr).contains("Only the user"), "{agent:?}");
    for (name, key) in [
        ("a b", public),
        ("x\"", public),
        ("phone", "ssh-ed25519 AAAA\nAAAA"),
        ("phone", "ssh-ed25519 AAAA\""),
        ("phone", "ssh-ed25519 "),
        ("phone", "ssh-rsa AAAAB3NzaC1yc2E"),
        ("phone", "command=\"sh\" ssh-ed25519 AAAA"),
        ("phone", ""),
    ] {
        assert!(!allow(&home, name, key).status.success(), "{name} {key}");
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), before);

    // A linked file stays a link.
    fs::rename(&file, ssh.join("keys")).unwrap();
    symlink(ssh.join("keys"), &file).unwrap();
    assert_eq!(allow(&home, "phone", public).status.code(), Some(1));
    assert!(file.is_symlink());
    assert_eq!(fs::read_dir(&ssh).unwrap().count(), 2, "no file of it is left");
}
