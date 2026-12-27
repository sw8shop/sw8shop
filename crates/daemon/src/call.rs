//! Calls of the user with an agent. The voice comes from the agent's own addon, or from another one, see
//! `voice`. The daemon passes the offer and the answer, and says how the call stands.

use crate::{
    Daemon, Result,
    chat::Chat,
    internal,
    voice::{self, Voice},
};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, atomic::Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use sw8_contract::chat::ChatIn;
use sw8_protocol::{
    AgentId,
    client::{Agent, CALL_ALONE, Call, CallNow, CallState, Error, ErrorCode, Reply},
};
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

/// The addon answers within 10 s.
const ANSWER_WAIT: Duration = Duration::from_secs(15);
const LONGEST_READ: Duration = Duration::from_secs(10);
/// For the provider's end of the calls before the daemon stops.
const END_WAIT: Duration = Duration::from_secs(3);
pub const LOOK_AGAIN: Duration = Duration::from_millis(250);

/// So that a client that was away learns why its call ended.
const KEPT: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub struct Calls {
    /// The last press of Call. It wins over every other one.
    newest: Option<Uuid>,
    /// Also those that ended not long ago.
    known: HashMap<Uuid, Known>,
}

/// How it stands is in its chat.
#[derive(Clone)]
struct Known {
    agent: AgentId,
    chat: Arc<Chat>,
    /// `None`: the agent's own addon has the call.
    voice: Option<Arc<Voice>>,
    /// By its client.
    read: Instant,
    /// The last offer and its answer, with one start at a time. Only in memory: they have the keys of the
    /// connection.
    dialed: Arc<tokio::sync::Mutex<Option<(String, String)>>>,
}

impl Known {
    fn hang_up(&self, id: Uuid, reason: Option<String>, replaced: bool) {
        match &self.voice {
            None => self.chat.hang_up(id, reason, replaced),
            Some(voice) => {
                self.chat.close_call(id, reason, replaced);
                voice.end();
            }
        }
    }
}

fn over(id: Uuid, known: &Known) -> bool {
    known.chat.call(id).is_none_or(|call| call.state == CallState::Ended)
}

fn conflict(message: &str) -> Error {
    Error::new(ErrorCode::Conflict, message)
}

impl Daemon {
    fn open_calls(&self) -> Vec<(Uuid, Known)> {
        let calls = self.calls.lock().unwrap();
        calls.known.iter().filter(|(id, known)| !over(**id, known)).map(|(id, k)| (*id, k.clone())).collect()
    }

    pub fn open_call(&self, agent: AgentId) -> Option<Uuid> {
        self.open_calls().into_iter().find(|(_, known)| known.agent == agent).map(|(id, _)| id)
    }

    /// The open calls that need an addon: of its own agents, or with its voice.
    pub fn calls_with(&self, addon: &str) -> Result<Vec<(Uuid, Agent)>> {
        let mut with = vec![];
        for (id, known) in self.open_calls() {
            let agent = self.agent(known.agent)?.agent;
            let its = match known.voice {
                None => agent.provider == addon,
                Some(voice) => voice.addon() == addon || agent.provider == addon,
            };
            if its {
                with.push((id, agent));
            }
        }
        Ok(with)
    }

    pub fn in_a_call(&self) -> bool {
        !self.open_calls().is_empty()
    }

    fn known_call(&self, agent: AgentId, id: Uuid) -> Option<Known> {
        self.calls.lock().unwrap().known.get(&id).filter(|known| known.agent == agent).cloned()
    }

    /// See `Request::CallStart`.
    pub async fn start_call(self: &Arc<Self>, agent: AgentId, id: Uuid, offer: String) -> Result<String> {
        let row = self.agent_now(agent)?;
        crate::agent::not_archived(&row)?;
        let name = row.name;
        if row.calls.is_none() {
            let message = format!("{name} cannot be called: no addon of the project gives it a voice");
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        let known = match self.known_call(agent, id) {
            Some(known) => known,
            None => self.new_call(agent, id).await?,
        };
        let mut dialed = known.dialed.lock().await;
        if over(id, &known) {
            return Err(conflict("this call is over"));
        }
        // Asked again after an answer that got lost.
        if let Some((_, answer)) = dialed.as_ref().filter(|(last, _)| *last == offer) {
            return Ok(answer.clone());
        }
        let answer = match &known.voice {
            None => known.chat.dial(id, offer.clone()),
            Some(voice) => voice.dial(self, &known.chat, offer.clone()).await,
        };
        let answer = answer.inspect_err(|e| known.hang_up(id, Some(e.message.clone()), false))?;
        let problem = match timeout(ANSWER_WAIT, answer).await {
            Ok(Ok(Ok(answer))) => {
                *dialed = Some((offer, answer.clone()));
                return Ok(answer);
            }
            Ok(Ok(Err(problem))) => Error::new(ErrorCode::ActionFailed, problem),
            Ok(Err(_)) => conflict("this call is over"),
            Err(_) => Error::new(ErrorCode::NotAnswering, format!("{name} did not answer the call")),
        };
        // Nobody would talk in a call that starts after this.
        known.hang_up(id, Some(problem.message.clone()), false);
        Err(problem)
    }

    /// Ends every other call first.
    async fn new_call(self: &Arc<Self>, agent: AgentId, id: Uuid) -> Result<Known> {
        self.calls.lock().unwrap().newest = Some(id);
        for (old, known) in self.open_calls() {
            if old != id {
                known.hang_up(old, Some("Another call took its place.".into()), true);
            }
        }
        let chat = self.chat(agent, None).await?;
        let (voice, outs) = match self.has_own_calls(agent)? {
            true => (None, None),
            false => self.voice(agent, id).await.map(|(voice, outs)| (Some(voice), Some(outs)))?,
        };
        let since = SystemTime::now().duration_since(UNIX_EPOCH).map_err(internal)?.as_secs();
        let known = {
            let mut calls = self.calls.lock().unwrap();
            if calls.newest != Some(id) {
                return Err(conflict("another call took its place"));
            }
            if self.stopping.load(Ordering::SeqCst) {
                return Err(Error::new(ErrorCode::NotReady, "the daemon stops"));
            }
            if let Some(known) = calls.known.get(&id) {
                return Ok(known.clone());
            }
            calls.known.retain(|id, known| !over(*id, known) || known.read.elapsed() < KEPT);
            chat.add_call(Call {
                id,
                state: CallState::On,
                since,
                until: None,
                reason: None,
                replaced: false,
            });
            let known = Known { agent, chat, voice, read: Instant::now(), dialed: Arc::default() };
            calls.known.insert(id, known.clone());
            known
        };
        if let (Some(voice), Some(outs)) = (&known.voice, outs) {
            tokio::spawn(self.clone().talk(agent, known.chat.clone(), voice.clone(), outs));
        }
        let daemon = self.clone();
        tokio::spawn(async move { daemon.watch_call(agent, id).await });
        Ok(known)
    }

    /// Ends the call when its client is gone: nobody else could close the microphone that the provider hears.
    async fn watch_call(&self, agent: AgentId, id: Uuid) {
        while let Some(known) = self.known_call(agent, id).filter(|known| !over(id, known)) {
            if known.read.elapsed() >= CALL_ALONE {
                known.hang_up(id, Some("The connection was lost.".into()), false);
            }
            sleep(LOOK_AGAIN).await;
        }
    }

    /// Before the daemon stops. It waits for the addons, which tell the provider.
    pub async fn end_calls(&self) {
        for (id, known) in self.open_calls() {
            match &known.voice {
                None => drop(known.chat.tell(&ChatIn::CallEnd { id })),
                Some(_) => known.hang_up(id, None, false),
            }
        }
        let ended = async {
            while self.in_a_call() {
                sleep(Duration::from_millis(20)).await;
            }
        };
        let _ = timeout(END_WAIT, ended).await;
    }

    /// See `Request::CallRead`.
    pub async fn read_call(&self, agent: AgentId, id: Uuid, after: Option<u64>) -> Result<CallNow> {
        let end = Instant::now() + LONGEST_READ;
        loop {
            // Also while it waits: a link that breaks meanwhile leaves the client its whole time.
            if let Some(known) = self.calls.lock().unwrap().known.get_mut(&id) {
                known.read = Instant::now();
            }
            let gone = || Error::new(ErrorCode::NotFound, "this call is not known here");
            let known = self.known_call(agent, id).ok_or_else(gone)?;
            let call = known.chat.call(id).ok_or_else(gone)?;
            let mut now = CallNow { mark: 0, call, limit: known.chat.limit(), agent: self.agent_now(agent)? };
            // Its parts have no common revision.
            let mut hash = DefaultHasher::new();
            serde_json::to_vec(&now).map_err(internal)?.hash(&mut hash);
            // JavaScript has 53 bits for a whole number.
            now.mark = hash.finish() >> 11;
            if after != Some(now.mark) || Instant::now() >= end {
                return Ok(now);
            }
            sleep(LOOK_AGAIN).await;
        }
    }

    pub fn end_call(&self, agent: AgentId, id: Uuid) {
        if let Some(known) = self.known_call(agent, id) {
            known.hang_up(id, None, false);
        }
    }

    /// For `Request::CallSound`: brings the packets to the relay of the call.
    pub async fn call_sound(
        &self,
        stream: &mut sw8_platform::Stream,
        agent: AgentId,
        id: Uuid,
    ) -> Result<()> {
        let known = self.known_call(agent, id).filter(|known| !over(id, known));
        let known = known.ok_or_else(|| conflict("this call is over"))?;
        let relay = known.voice.as_ref().and_then(|voice| voice.local());
        let elsewhere = || Error::new(ErrorCode::InvalidRequest, "the sound of this call does not come here");
        let relay = relay.ok_or_else(elsewhere)?;
        crate::reply(stream, Reply::Done).await.map_err(internal)?;
        // A new connection of the same call has a relay of its own.
        let goes_on = || known.voice.as_ref().and_then(|voice| voice.local()) == Some(relay);
        let _ = voice::carry(stream, relay, goes_on).await;
        Ok(())
    }
}
