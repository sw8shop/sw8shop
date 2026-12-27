//! Who can log in at this computer over SSH: the lines of sw8shop in the `authorized_keys` of its user, one for
//! each phone, and for each computer that a version up to 0.1.25 let in. A line ends with its mark, `sw8shop:<instance id>` or
//! `sw8shop:<name of a phone>`. Every other line belongs to the user and stays as it is.

use crate::{Daemon, Result, internal};
use std::{
    fs, io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use sw8_peer::public_key;
use sw8_platform::Private;
use sw8_protocol::{
    Home,
    client::{Error, ErrorCode, Login, Reply},
    peer::over_ssh,
};
use uuid::Uuid;

const MARK: &str = "sw8shop:";
const SINCE: &str = "since=";

pub fn refused(text: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::NotReady, text)
}

fn is_kind(word: &str) -> bool {
    word.starts_with("ssh-") || word.starts_with("ecdsa-")
}

/// Writes a file of keys all or nothing, for this user only. A link stays: its file can be shared.
fn write_keys(file: &Path, text: &str) -> io::Result<()> {
    let folder = file.parent().ok_or_else(|| io::Error::other("the keys have no folder"))?;
    fs::DirBuilder::new().private().recursive(true).create(folder)?;
    if file.is_symlink() {
        return Err(io::Error::other("it is a link, so change its file yourself"));
    }
    // No other live process has this pid, so only a crash of an earlier one can have left the file.
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let new = folder.join(format!(".{name}-{}", std::process::id()));
    let _ = fs::remove_file(&new);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .private()
        .open(&new)
        .and_then(|mut f| io::Write::write_all(&mut f, text.as_bytes()).and_then(|()| f.sync_all()))
        .and_then(|()| sw8_platform::seal_keys(&new))
        .and_then(|()| fs::rename(&new, file));
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
}

fn lines_of(file: &Path) -> Result<Vec<String>> {
    match fs::read_to_string(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        text => Ok(text.map_err(|e| failed(file, e))?.lines().map(str::to_owned).collect()),
    }
}

fn failed(file: &Path, e: io::Error) -> Error {
    internal(format!("{}: {e}", file.display()))
}

/// Puts `line` in place of those that `goes` names. Every other line stays as it is.
fn replace(file: &Path, goes: impl Fn(&str) -> bool, line: Option<String>) -> Result<()> {
    let old = lines_of(file)?;
    let mut new: Vec<String> = old.iter().filter(|line| !goes(line)).cloned().collect();
    new.extend(line);
    if new == old {
        return Ok(());
    }
    let text: String = new.iter().map(|line| format!("{line}\n")).collect();
    write_keys(file, &text).map_err(|e| failed(file, e))
}

/// One of our lines.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// The options in front of the key. A phone has them.
    options: String,
    /// The type and the key.
    key: String,
    /// Of a computer, one word.
    name: String,
    since: Option<u64>,
    /// After `MARK`: the instance of a computer or the name of a phone.
    who: String,
}

impl Entry {
    fn read(line: &str) -> Option<Entry> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let who = words.last()?.strip_prefix(MARK)?;
        let at = words.iter().position(|word| is_kind(word))?;
        let rest = words.get(at + 2..words.len() - 1)?;
        let since = rest.iter().find_map(|word| word.strip_prefix(SINCE)?.parse().ok());
        let name = rest.iter().find(|word| !word.starts_with(SINCE)).copied().unwrap_or_default();
        Some(Entry {
            options: words[..at].join(" "),
            key: public_key(&words[at..].join(" "))?,
            name: name.into(),
            since,
            who: who.into(),
        })
    }

    fn line(&self) -> String {
        let since = self.since.map(|at| format!("{SINCE}{at}")).unwrap_or_default();
        let mark = format!("{MARK}{}", self.who);
        let words = [&self.options, &self.key, &self.name, &since, &mark];
        words.into_iter().filter(|word| !word.is_empty()).map(String::as_str).collect::<Vec<_>>().join(" ")
    }

    /// Without the type, as `Login::key`.
    fn key(&self) -> &str {
        self.key.split_once(' ').map_or("", |(_, key)| key)
    }

    /// Not held to our one command.
    fn full(&self) -> bool {
        !(self.options.contains("command=\"") && self.options.contains("peer serve"))
    }

    /// `login`: the key, or what stands after the mark.
    fn is(&self, login: &str) -> bool {
        self.key() == login || self.who == login
    }
}

/// The line lets this key in, whoever wrote it.
fn has_key(line: &str, key: &str) -> bool {
    line.split_whitespace().any(|word| word == key)
}

fn now() -> Option<u64> {
    SystemTime::now().duration_since(UNIX_EPOCH).ok().map(|now| now.as_secs())
}

/// Takes the line with this key, of this instance or of this phone away.
///
/// Windows has the keys of all administrators in one file, which only a process with their rights reads or
/// changes. So our lines are also in the user's own file. There the daemon sees them, and Windows asks the user
/// only for a change. The copy can be out of date, so a command that the user typed (`by_user`) always asks.
pub fn shut_out(login: &str, by_user: bool) -> Result<()> {
    let own = sw8_platform::ssh_folder().map_err(internal)?.join("authorized_keys");
    let ours = |line: &str| Entry::read(line).is_some_and(|entry| entry.is(login));
    #[cfg(windows)]
    if sw8_platform::limited() {
        if by_user || lines_of(&own)?.iter().any(|line| ours(line)) {
            sw8_platform::run_raised(&["peer", "key", login]).map_err(|e| {
                refused(format!(
                    "Windows protects the SSH keys of administrators, and their change failed: {e}"
                ))
            })?;
        }
        return Ok(());
    }
    let _ = by_user;
    let file = sw8_platform::authorized_keys().map_err(internal)?;
    if file != own {
        replace(&own, ours, None)?;
    }
    replace(&file, ours, None)
}

/// In place of our line with the same key, whose time it keeps.
fn put(file: &Path, new: &Entry) -> Result<()> {
    let ours = |line: &str| Entry::read(line).filter(|old| old.key == new.key);
    let old = lines_of(file)?.iter().find_map(|line| ours(line));
    let since = old.map_or(new.since, |old| old.since);
    replace(file, |line| ours(line).is_some(), Some(Entry { since, ..new.clone() }.line()))
}

/// Lets a phone in, and only to `peer serve`. Both words must be checked: they go into the file as they are.
/// It takes the place of every line with this key, because the SSH server counts the first one.
pub fn let_phone_in(name: &str, key: &str) -> Result<()> {
    let serve = over_ssh("peer serve").replace('"', "\\\"");
    let entry = Entry {
        options: format!("restrict,command=\"{serve}\""),
        key: format!("ssh-ed25519 {key}"),
        name: String::new(),
        since: now(),
        who: name.into(),
    };
    let own = sw8_platform::ssh_folder().map_err(internal)?.join("authorized_keys");
    let file = sw8_platform::authorized_keys().map_err(internal)?;
    if file.is_symlink() {
        let text =
            format!("{} is a link, so add this line to its file yourself: {}", file.display(), entry.line());
        return Err(refused(text));
    }
    for file in if file == own { vec![file] } else { vec![file, own] } {
        let foreign = |line: &str| Entry::read(line).is_none() && has_key(line, key);
        put(&file, &entry)?;
        replace(&file, foreign, None)?;
    }
    Ok(())
}

impl Daemon {
    /// The lines that this process can read, and if they are those of the SSH server.
    fn key_lines() -> Result<(Vec<String>, bool)> {
        let own = sw8_platform::ssh_folder().map_err(internal)?.join("authorized_keys");
        #[cfg(windows)]
        if sw8_platform::limited() {
            return Ok((lines_of(&own)?, false));
        }
        Ok((lines_of(&sw8_platform::authorized_keys().unwrap_or(own))?, true))
    }

    /// See `Logins`.
    pub fn logins(&self) -> Result<Reply> {
        let machines = self.machines()?;
        let (lines, all) = Self::key_lines()?;
        let lines =
            lines.iter().map(|line| line.trim()).filter(|line| !line.is_empty() && !line.starts_with('#'));
        let (mut logins, mut others) = (vec![], 0);
        for line in lines {
            let Some(entry) = Entry::read(line) else {
                others += 1;
                continue;
            };
            let machine = entry.who.parse::<Uuid>().ok();
            let listed = machines.iter().find(|m| Some(m.id) == machine).map(|m| m.shown().to_owned());
            let name =
                listed.unwrap_or(if machine.is_some() { entry.name.clone() } else { entry.who.clone() });
            let full = entry.full();
            logins.push(Login { key: entry.key().into(), name, machine, full, since: entry.since });
        }
        Ok(Reply::Logins { logins, others: all.then_some(others) })
    }

    /// See `LoginRemove`, and with `only_phones` `LoginLeave`.
    pub async fn remove_login(&self, key: &str, only_phones: bool) -> Result<Vec<String>> {
        let Reply::Logins { logins, .. } = self.logins()? else { return Err(internal("no list of logins")) };
        let found = logins.into_iter().find(|login| login.key == key);
        let login = found.ok_or_else(|| {
            Error::new(ErrorCode::NotFound, "sw8shop let nobody in with that key, or it is gone already")
        })?;
        if only_phones && login.full {
            return Err(Error::new(
                ErrorCode::InvalidRequest,
                "only the user of that computer can end a full login",
            ));
        }
        let word = key.to_owned();
        tokio::task::spawn_blocking(move || shut_out(&word, false)).await.map_err(internal)??;
        end_links(&self.home);
        let mut notes = vec![];
        let name = if login.name.is_empty() { "That computer" } else { &login.name };
        if Self::key_lines()?.0.iter().any(|line| has_key(line, key)) {
            notes.push(format!(
                "Your own line in authorized_keys has the same key, so {name} can still log in here."
            ));
        }
        Ok(notes)
    }
}

/// Ends each SSH connection over which another computer or phone uses this sw8shop: `peer serve` sees the new
/// time of this file. SSH does not say which key a connection used, so it ends all of them. Those that may log
/// in come back by themselves.
pub fn end_links(home: &Home) {
    let file = home.login_removed();
    if let Err(e) = fs::write(&file, Uuid::new_v4().to_string()) {
        eprintln!("{}: {e}", file.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_lines_of_a_key_file_change() {
        let folder = std::env::temp_dir().join(format!("sw8-keys-{}", Uuid::new_v4().simple()));
        let file = folder.join("authorized_keys");
        fs::create_dir_all(&folder).unwrap();
        let users = "ssh-ed25519 AAAA not ours\n# a note\n";
        fs::write(&file, format!("{users}ssh-ed25519 BBBB sw8shop:other")).unwrap();
        let line = "ssh-ed25519 CCCC studio since=1 sw8shop:one";
        let entry = Entry::read(line).unwrap();
        let text = || fs::read_to_string(&file).unwrap();
        put(&file, &entry).unwrap();
        let first = text();
        assert_eq!(first.lines().last(), Some(line));
        put(&file, &Entry { since: Some(2), ..entry.clone() }).unwrap();
        assert_eq!(text(), first, "it keeps its time");
        // Options of the user do not hold a login to our command.
        let full = |options: &str| Entry::read(&format!("{options} {line}")).unwrap().full();
        assert!(full("") && full("from=\"10.0.0.0/8\""));
        assert!(!full(&format!("restrict,command=\"{}\"", over_ssh("peer serve"))));
        assert!(entry.is("CCCC") && entry.is("one") && !entry.is("studio"));
        replace(&file, |line| Entry::read(line).is_some_and(|old| old.is("one")), None).unwrap();
        assert_eq!(text(), format!("{users}ssh-ed25519 BBBB sw8shop:other\n"));
        fs::remove_dir_all(&folder).unwrap();
    }
}
