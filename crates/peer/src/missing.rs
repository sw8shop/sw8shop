//! What a user must set up before `ssh` works to another computer, and how. sw8shop does none of it itself. The
//! window and the CLI show the same words.

use crate::SshTarget;
use std::fs;
use sw8_protocol::client::{Lacks, Missing, Step, System};

/// Those that `ssh` offers by itself, the likeliest first.
const KEYS: [&str; 3] = ["id_ed25519", "id_ecdsa", "id_rsa"];

/// A public key as a key file takes it: the type and the key, and nothing that could add an option or a line.
pub fn public_key(line: &str) -> Option<String> {
    let mut words = line.split_whitespace();
    let (kind, key) = (words.next()?, words.next()?);
    let kind_fits = kind.chars().all(|c| c.is_ascii_alphanumeric() || "-@.".contains(c));
    let key_fits = key.chars().all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c));
    let is_kind = kind.starts_with("ssh-") || kind.starts_with("ecdsa-");
    (kind_fits && key_fits && is_kind).then(|| format!("{kind} {key}"))
}

/// `words`: those of `ssh`.
pub fn missing(what: Lacks, target: &SshTarget, words: String) -> Missing {
    let folder = sw8_platform::ssh_folder().ok();
    let read = |name: &&str| fs::read_to_string(folder.as_ref()?.join(format!("{name}.pub"))).ok();
    let key = KEYS.iter().find_map(|name| public_key(&read(name)?));
    with_key(what, target, words, key)
}

fn with_key(what: Lacks, target: &SshTarget, words: String, key: Option<String>) -> Missing {
    let name = target.host();
    let step = |on, text: &str, command: Option<String>| Step { on, text: text.into(), command };
    let (mac, windows) = (Some(System::Macos), Some(System::Windows));
    let (sentence, steps) = match (what, key) {
        (Lacks::NoAnswer, _) => (
            format!("{name} does not answer to ssh."),
            vec![
                step(None, "Is it on, and is the name right?", None),
                step(mac, "Turn on Remote Login in System Settings > General > Sharing.", None),
                step(
                    windows,
                    "Turn on its ssh server, in PowerShell with Run as administrator:",
                    Some(
                        "Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0; Start-Service sshd; \
                         Set-Service -Name sshd -StartupType Automatic"
                            .into(),
                    ),
                ),
            ],
        ),
        (Lacks::HostKey, _) => (
            format!("This computer does not know {name} yet."),
            vec![step(
                None,
                &format!(
                    "Run this in a terminal here. ssh shows the key of {name}: answer yes only if it is your \
                     computer. More help shows how to compare it."
                ),
                Some(format!("ssh {}", target.as_str())),
            )],
        ),
        (Lacks::HostKeyChanged, _) => (
            format!("{name} has another key than before."),
            vec![step(
                None,
                "It was set up anew, or it is another computer. Find out which before you go on.",
                None,
            )],
        ),
        (Lacks::Login, None) => (
            "This computer has no ssh key yet.".into(),
            vec![step(
                None,
                "Make one, in a terminal here. Then connect again:",
                Some("ssh-keygen -t ed25519".into()),
            )],
        ),
        (Lacks::Login, Some(key)) => (
            format!("ssh cannot log in to {name} without a password."),
            vec![
                step(
                    None,
                    &format!(
                        "Run one of these in a terminal on {name}. It gives this computer, and every agent on it, a full login there."
                    ),
                    None,
                ),
                // The last line of a file can lack its end, and then the key would join it.
                step(
                    mac,
                    "In Terminal:",
                    Some(format!(
                        "mkdir -p -m 700 ~/.ssh; printf '\\n%s\\n' '{key}' >> ~/.ssh/authorized_keys; \
                         chmod 600 ~/.ssh/authorized_keys"
                    )),
                ),
                // Windows takes the keys of administrators only from this file, and only with these rights.
                step(
                    windows,
                    "For an administrator, in PowerShell with Run as administrator. It opens every administrator account there.",
                    Some(format!(
                        "$f = \"$env:ProgramData\\ssh\\administrators_authorized_keys\"; Add-Content -Force $f \
                         \"`n{key}\"; icacls $f /inheritance:r /grant \"*S-1-5-32-544:F\" /grant \
                         \"*S-1-5-18:F\""
                    )),
                ),
                step(None, "Done that already? A key with a passphrase must be in your ssh agent.", None),
            ],
        ),
        (Lacks::NotInstalled, _) => (
            format!("sw8shop is not installed on {name}."),
            vec![
                step(mac, "In Terminal:", Some("curl -fsSL https://sw8shop.com/install | sh".into())),
                step(windows, "In PowerShell:", Some("irm https://sw8shop.com/install.ps1 | iex".into())),
            ],
        ),
    };
    let part = match what {
        Lacks::NoAnswer => "no_answer",
        Lacks::HostKey => "host_key",
        Lacks::HostKeyChanged => "host_key_changed",
        Lacks::Login => "login",
        Lacks::NotInstalled => "not_installed",
    };
    let help = format!("https://sw8shop.com/docs/connect/#{part}");
    Missing { what, sentence, steps, words, help }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_needs_a_key_first_and_then_its_line_there() {
        let studio = SshTarget::new("me@studio").unwrap();
        let none = with_key(Lacks::Login, &studio, String::new(), None);
        assert_eq!(none.steps[0].command.as_deref(), Some("ssh-keygen -t ed25519"));
        assert_eq!(none.help, "https://sw8shop.com/docs/connect/#login");
        let key = public_key("ssh-ed25519 AAAA+/= me@mac").unwrap();
        let lines = with_key(Lacks::Login, &studio, String::new(), Some(key)).steps;
        let with_key =
            |step: &&Step| step.command.as_ref().is_some_and(|c| c.contains("ssh-ed25519 AAAA+/="));
        assert_eq!(lines.iter().filter(with_key).count(), 2);
        assert_eq!(public_key("command=\"x\" ssh-ed25519 AAAA"), None);
        assert_eq!(public_key("ssh-ed25519 AA'A"), None);
    }
}
