//! `sw8shop daemon firewall`: if the firewall of this computer lets the sound of calls in on the straight way.
//! Without it calls still work, through the connection of the client. Only macOS says it so far.

use anyhow::{Context, bail};
use serde::Serialize;
use std::{
    net::UdpSocket,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};
use sw8_discovery::Network;
use sw8_protocol::Home;

const TOOL: &str = "/usr/libexec/ApplicationFirewall/socketfilterfw";
/// For the user's answer to the question of macOS.
const ANSWER_WAIT: Duration = Duration::from_secs(120);

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Allowed,
    /// macOS does not ask again. The user changes it in System Settings.
    Refused,
    /// macOS asks at the first packet from outside.
    NeverAsked,
    /// This computer does not say it.
    Unknown,
}

impl State {
    pub fn text(self) -> &'static str {
        match self {
            State::Allowed => "The firewall lets sw8shop in.",
            State::Refused => {
                "The firewall does not let sw8shop in. Change it in System Settings > Network > Firewall."
            }
            State::NeverAsked => {
                "The firewall has not asked yet. Let it ask with: sw8shop daemon firewall --ask"
            }
            State::Unknown => "This computer does not say if its firewall lets sw8shop in.",
        }
    }
}

pub fn state() -> anyhow::Result<State> {
    if !cfg!(target_os = "macos") {
        return Ok(State::Unknown);
    }
    let ask = |what: &str| -> anyhow::Result<String> {
        Ok(String::from_utf8_lossy(&Command::new(TOOL).arg(what).output().context(TOOL)?.stdout).into_owned())
    };
    if ask("--getglobalstate")?.contains("State = 0") {
        return Ok(State::Allowed);
    }
    Ok(listed(&ask("--listapps")?, &std::env::current_exe()?))
}

/// Two lines for each program: `3 : PATH `, and what holds for it. `--getappblocked` says "permitted" for a
/// program that it does not know.
fn listed(apps: &str, program: &Path) -> State {
    let mut lines = apps.lines();
    while let Some(line) = lines.next() {
        if line.split_once(" : ").is_some_and(|(_, path)| Path::new(path.trim_end()) == program) {
            return match lines.next() {
                Some(rule) if rule.contains("Allow") => State::Allowed,
                Some(rule) if rule.contains("Block") => State::Refused,
                _ => State::Unknown,
            };
        }
    }
    State::NeverAsked
}

/// Makes macOS ask the user on this computer's screen, if it never did, and waits for the answer.
pub fn ask(home: &Home) -> anyhow::Result<State> {
    let before = state()?;
    if before != State::NeverAsked {
        return Ok(before);
    }
    if !matches!(Network::from_env(home)?, Some(Network::Lan)) {
        bail!("this sw8shop is not on the network");
    }
    // The relay of a call does it too, so the question and the answer are for the same program.
    sw8_platform::count_as_itself()?;
    let cards = if_addrs::get_if_addrs()?;
    let card = cards.iter().find(|card| card.ip().is_ipv4() && !card.is_loopback() && !card.is_link_local());
    let socket = UdpSocket::bind((card.context("this computer has no network now")?.ip(), 0))?;
    let end = Instant::now() + ANSWER_WAIT;
    while Instant::now() < end {
        socket.send_to(b"sw8shop", socket.local_addr()?)?;
        thread::sleep(Duration::from_secs(1));
        let now = state()?;
        if now != State::NeverAsked {
            return Ok(now);
        }
    }
    Ok(State::NeverAsked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_of_the_firewall_is_read() {
        let apps = "Total number of apps = 2 \n1 : /a b/sw8shop \n             (Block incoming connections)\n\
                    2 : /c/sw8shop \n             (Allow incoming connections)\n";
        for (program, state) in [
            ("/a b/sw8shop", State::Refused),
            ("/c/sw8shop", State::Allowed),
            ("/sw8shop", State::NeverAsked),
        ] {
            assert_eq!(listed(apps, Path::new(program)), state, "{program}");
        }
    }
}
