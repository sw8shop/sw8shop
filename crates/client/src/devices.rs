//! The user's computers on Tailscale, for the open sheet of a platform that adds a computer by itself. Each
//! connected computer is asked once, also one that connects while the sheet is open.

use crate::{
    Client, Event,
    computer::ComputerId,
    daemon,
    saved::{Entry, Range},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    thread,
};
use sw8_peer::LinkState;
use sw8_protocol::client::{Device, Reply, Request, is_host};
use uuid::Uuid;

/// What the sheet can say when it has no row to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Found {
    /// No computer is connected, so nobody was asked.
    Nobody,
    /// An answer is missing or an error, or there is no Tailscale.
    Open,
    /// The user's computers are on Tailscale, and this is all of them that are not here already.
    All,
}

pub enum Answer {
    Asked,
    Failed,
    Devices(Vec<Device>),
}

/// Of one opening of the sheet. A late answer to an earlier one is dropped by its number.
pub(crate) struct Search {
    number: u64,
    answers: BTreeMap<ComputerId, Answer>,
}

impl Client {
    pub(crate) fn search_devices(&mut self) {
        self.searches += 1;
        self.search = Some(Search { number: self.searches, answers: BTreeMap::new() });
        self.ask_devices();
    }

    /// Asks the connected computers that this search has not asked yet.
    pub(crate) fn ask_devices(&mut self) {
        let Some(search) = &mut self.search else { return };
        let up: HashSet<_> = self.computers.iter().filter(|(_, c)| c.up()).map(|(id, _)| *id).collect();
        // One that went away without an answer is asked again when it is back.
        search.answers.retain(|id, answer| up.contains(id) || matches!(answer, Answer::Devices(_)));
        for computer in up {
            if search.answers.contains_key(&computer) {
                continue;
            }
            search.answers.insert(computer, Answer::Asked);
            let (connect, proxy) = (self.computers[&computer].connect.clone(), self.proxy.clone());
            let number = search.number;
            thread::spawn(move || {
                let answer = match daemon::change(&connect, &Request::Devices) {
                    Ok(Reply::Devices(devices)) => Answer::Devices(devices),
                    _ => Answer::Failed,
                };
                let _ = proxy.send_event(Event::Devices { number, computer, answer });
            });
        }
        self.show_devices();
    }

    pub(crate) fn devices_answered(&mut self, number: u64, computer: ComputerId, answer: Answer) {
        if let Some(search) = self.search.as_mut().filter(|s| s.number == number) {
            search.answers.insert(computer, answer);
            self.show_devices();
        }
    }

    fn show_devices(&self) {
        let Some(search) = &self.search else { return };
        let mut all = BTreeMap::new();
        let mut complete = true;
        for answer in search.answers.values() {
            match answer {
                Answer::Devices(devices) => all.extend(devices.iter().map(|d| (&d.address, d))),
                Answer::Asked | Answer::Failed => complete = false,
            }
        }
        let found = match (search.answers.is_empty(), complete && !all.is_empty()) {
            (true, _) => Found::Nobody,
            (_, true) => Found::All,
            _ => Found::Open,
        };
        let here = |d: &Device| {
            let kept = |id: Option<Uuid>| id.is_some_and(|id| self.entries.contains_key(&id));
            let host = |e: &Entry| e.target.host() == d.address || e.hosts.contains(&d.address);
            kept(d.id) || kept(d.peer) || self.entries.values().any(host)
        };
        self.surface.devices(all.into_values().filter(|d| !here(d)).cloned().collect(), found);
    }

    /// Looks for a Tailscale address of each computer that does not answer and has none. It asks each connected
    /// computer once, and with a daemon here only that one. The host key of the target is the proof there.
    pub(crate) fn seek(&mut self) {
        let up: Vec<_> = match self.cli {
            Some(_) => vec![None],
            None => self.computers.iter().filter(|(_, c)| c.up()).map(|(id, _)| *id).collect(),
        };
        let mut asks = vec![];
        for (id, known) in &mut self.computers {
            let (Some(id), Some(remote)) = (*id, &mut known.remote) else { continue };
            let entry = self.entries.get(&id);
            let lost = matches!(remote.state, LinkState::Down { unreachable: true, .. })
                && entry.is_some_and(|e| e.range(remote.found.as_deref()) != Range::Tailscale);
            if lost {
                asks.extend(up.iter().filter(|c| remote.asked.insert(**c)).map(|c| (id, *c)));
            }
        }
        for (id, computer) in asks {
            let done = move |result| Event::Sought { id, result };
            if !self.ask(computer, Request::Devices, done)
                && let Some(remote) = self.computers.get_mut(&Some(id)).and_then(|c| c.remote.as_mut())
            {
                remote.asked.remove(&computer);
            }
        }
    }

    pub(crate) fn sought(&mut self, id: Uuid, result: Result<Reply, String>) {
        let Ok(Reply::Devices(devices)) = result else { return };
        let its = |d: &Device| (d.id == Some(id) || d.peer == Some(id)) && is_host(&d.address);
        let Some(device) = devices.into_iter().find(its) else { return };
        let Some(remote) = self.computers.get_mut(&Some(id)).and_then(|c| c.remote.as_mut()) else { return };
        remote.found = Some(device.address);
        self.set_hosts();
        if let Some(remote) = self.computers[&Some(id)].remote.as_ref()
            && !matches!(remote.state, LinkState::Up { .. })
        {
            remote.link.retry();
        }
    }
}
