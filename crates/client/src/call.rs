//! The call of this client with an agent. The sound is a WebRTC connection of the page, or of the platform where
//! `Surface::calls` says so. Here is what the user sees of the call, the way of the offer and the answer, and
//! each end. After every end the sound and the microphone are closed, whoever ended it.

use crate::{
    Client, Event, Reader,
    computer::{self, ComputerId},
    daemon,
    sound::Way,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use sw8_protocol::{
    AgentId, ProjectId,
    client::{CALL_ALONE, CallNow, CallState, Reply, Request},
};
use uuid::Uuid;

/// Before the next try, when the sound is gone.
const AGAIN: Duration = Duration::from_secs(2);
/// A call from the system's list of calls waits so long for its computer.
const REACH: Duration = Duration::from_secs(15);

/// A call for the platform that has the sound itself.
pub struct SystemCall {
    pub id: Uuid,
    pub computer: ComputerId,
    pub agent: AgentId,
    /// `PROJECT/AGENT`.
    pub name: String,
}

/// What the side with the sound says about a call. The offer has keys: nobody logs it.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Told {
    /// With all its ICE candidates.
    Offer(String),
    /// The connection stands, or it is gone.
    Sound(bool),
    Muted(bool),
    Held(bool),
    Route(Route),
    /// From 0 to 1, some times a second while the client is in front. The page measures its own.
    Level {
        mine: f32,
        theirs: f32,
    },
    /// Without a reason the user hung up. `microphone`: the system does not let the client use it.
    Ended {
        reason: Option<String>,
        #[serde(default)]
        microphone: bool,
    },
}

/// Where a phone plays the sound.
#[derive(Serialize, Deserialize)]
pub struct Route {
    /// The loudspeaker has it now.
    speaker: bool,
    /// The headset or the car that has it now.
    name: Option<String>,
    /// A press opens the system's list. Else it turns the loudspeaker on or off.
    choice: bool,
    /// The whole sentence why the last press did not work.
    problem: Option<String>,
}

/// Why a request about a call did not work.
pub enum Trouble {
    Refused(String),
    /// Nobody answered.
    Away(String),
}

/// The open call as another start of the client finds it. Its sound is gone then.
#[derive(Serialize, Deserialize, Clone, Copy)]
pub struct Former {
    computer: ComputerId,
    agent: AgentId,
    id: Uuid,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Starting,
    On,
    /// The bar shows why until the user closes it.
    Over,
}

pub struct Call {
    /// Stays for the whole call, also when its sound starts again.
    pub id: Uuid,
    /// Counts the offers. An answer to an earlier one is dropped.
    attempt: u64,
    pub computer: ComputerId,
    project: ProjectId,
    agent: AgentId,
    name: String,
    project_name: String,
    state: State,
    since: Option<u64>,
    muted: bool,
    held: bool,
    /// `None`: this client does not choose it.
    route: Option<Route>,
    sound_gone: bool,
    link_gone: bool,
    /// Since when the sound or the link is gone.
    gap: Option<Instant>,
    now: Option<CallNow>,
    reason: Option<String>,
    microphone: bool,
    replaced: bool,
    reader: Option<Reader>,
    /// For the sound, while no straight one stands.
    way: Option<Way>,
}

impl Call {
    fn former(&self) -> Former {
        Former { computer: self.computer, agent: self.agent, id: self.id }
    }
}

fn ask(connect: &daemon::Connect, request: &Request) -> Result<Reply, Trouble> {
    daemon::try_change(connect, request).map_err(Trouble::Away)?.map_err(|e| Trouble::Refused(e.message))
}

impl Client {
    fn call_file(&self) -> PathBuf {
        self.home.0.join("call.json")
    }

    /// The call that an earlier run of this client left open.
    pub(crate) fn former_call(&self) -> Option<Former> {
        serde_json::from_slice(&fs::read(self.call_file()).ok()?).ok()
    }

    /// Its daemon learns that the sound is gone, once it can be asked.
    pub(crate) fn end_former(&mut self, computer: ComputerId) {
        if !self.computers.get(&computer).is_some_and(|c| c.up()) {
            return;
        }
        if let Some(former) = self.former.take_if(|former| former.computer == computer) {
            self.end_there(former);
            if self.call.is_none() {
                let _ = fs::remove_file(self.call_file());
            }
        }
    }

    /// The quit of the client waits for it.
    fn end_there(&mut self, Former { computer, agent, id }: Former) {
        // Without a link the daemon ends the call by itself, see `CALL_ALONE`.
        if self.ask(computer, Request::CallEnd { agent, id }, |_| Event::CallLeft) {
            self.last_actions += 1;
        }
    }

    /// The user calls. The newest call wins, so the open one ends. `id`: the one that the system has already.
    pub(crate) fn call(&mut self, id: Option<Uuid>, computer: ComputerId, agent: AgentId) {
        if self
            .call
            .as_ref()
            .is_some_and(|c| (c.computer, c.agent) == (computer, agent) && c.state != State::Over)
        {
            return;
        }
        self.redial = None;
        let known = self.computers.get(&computer).and_then(|c| c.state.as_ref());
        let tab = known.and_then(|s| s.tabs.iter().find(|tab| tab.id == agent));
        // The page offers no call to these. A list of calls outside this window can still have them.
        let no_call = tab.and_then(|tab| match tab.agent.as_ref()? {
            _ if tab.archived() => Some(format!("{} is archived.", tab.name)),
            agent if agent.taken => {
                Some(format!("{} is in its terminal. Go back to its chat to call it.", tab.name))
            }
            _ => None,
        });
        if let Some(text) = no_call {
            if let Some(id) = id {
                self.surface.call_end(id, Some(&text));
            }
            self.notice = Some(text);
            return;
        }
        let agent_tab = tab.and_then(|tab| tab.agent.as_ref());
        // Its addon must get something first, so its page opens and an open call goes on.
        if let Some(addon) = agent_tab.and_then(|a| a.calls_need.clone()) {
            if let Some(id) = id {
                self.surface.call_end(id, Some("Calls must be set up on that computer first."));
            }
            self.call.take_if(|c| c.state == State::Over);
            return self.set_up(computer, addon);
        }
        self.hang_up();
        let state = self.computers.get(&computer).filter(|c| c.up()).and_then(|c| c.state.as_ref());
        let Some((tab, project)) = state.and_then(|s| {
            let tab = s.tabs.iter().find(|tab| tab.id == agent)?;
            Some((tab, s.project(tab.project)?))
        }) else {
            self.notice = Some(crate::NOT_CONNECTED.into());
            return;
        };
        let id = id.unwrap_or_else(Uuid::new_v4);
        let call = Call {
            id,
            attempt: 0,
            computer,
            project: project.id,
            agent,
            name: tab.name.clone(),
            project_name: project.name.clone(),
            state: State::Starting,
            since: None,
            muted: false,
            held: false,
            route: None,
            sound_gone: false,
            link_gone: false,
            gap: None,
            now: None,
            reason: None,
            microphone: false,
            replaced: false,
            reader: None,
            way: None,
        };
        let name = format!("{}/{}", call.project_name, call.name);
        // Without the file only a crash leaves the call to the daemon's own time.
        let _ = serde_json::to_vec(&call.former()).map(|text| fs::write(self.call_file(), text));
        self.call = Some(call);
        self.surface.call_start(SystemCall { id, computer, agent, name });
    }

    /// From the system's list of calls, also before the computer is connected.
    pub(crate) fn call_again(&mut self, id: Uuid, computer: ComputerId, agent: AgentId) {
        self.redial = Some((id, computer, agent));
        self.redial(computer);
        if self.redial.is_some() {
            let proxy = self.proxy.clone();
            thread::spawn(move || {
                thread::sleep(REACH);
                let _ = proxy.send_event(Event::CallUnreached(id));
            });
        }
    }

    pub(crate) fn redial(&mut self, computer: ComputerId) {
        if let Some((id, _, agent)) =
            self.redial.filter(|(_, c, agent)| *c == computer && self.has_agent(computer, *agent))
            && self.computers.get(&computer).is_some_and(|c| c.up())
        {
            self.call(Some(id), computer, agent);
        }
    }

    pub(crate) fn unreached(&mut self, id: Uuid) {
        if let Some((_, computer, _)) = self.redial.take_if(|(waits, ..)| *waits == id) {
            let text = format!("Cannot reach {}.", self.name(computer).unwrap_or("that computer"));
            self.surface.call_end(id, Some(&text));
            self.notice = Some(text);
        }
    }

    /// Also for the end of the client and for a page that lost the sound.
    pub(crate) fn hang_up(&mut self) {
        let Some(call) = self.call.take() else { return };
        if call.state != State::Over {
            self.surface.call_end(call.id, None);
            self.end_there(call.former());
            let _ = fs::remove_file(self.call_file());
        }
    }

    /// The page is new. Where it had the sound, the call is gone with the old one.
    pub(crate) fn call_page(&mut self) {
        if !self.surface.calls() {
            self.hang_up();
        }
    }

    /// The bar keeps the reason.
    fn call_over(&mut self, reason: Option<String>) {
        let Some(call) = self.call.as_mut().filter(|c| c.state != State::Over) else { return };
        (call.state, call.reason, call.reader, call.gap) = (State::Over, reason, None, None);
        call.way = None;
        let (id, former) = (call.id, call.former());
        self.surface.call_end(id, self.call.as_ref().and_then(|c| c.reason.as_deref()));
        self.end_there(former);
        let _ = fs::remove_file(self.call_file());
    }

    pub(crate) fn call_told(&mut self, id: Uuid, told: Told) -> anyhow::Result<()> {
        let Some(call) = self.call.as_mut().filter(|c| c.id == id && c.state != State::Over) else {
            return Ok(());
        };
        match told {
            Told::Offer(offer) => {
                let Some(known) = self.computers.get(&call.computer) else {
                    self.call_over(Some(crate::NOT_CONNECTED.into()));
                    return Ok(());
                };
                let (connect, proxy) = (known.connect.clone(), self.proxy.clone());
                let (open, attempt) = (call.former(), call.attempt);
                thread::spawn(move || {
                    let result = match ask(&connect, &Request::CallStart { agent: open.agent, id, offer }) {
                        Ok(Reply::CallAnswer { answer }) => Ok(answer),
                        Ok(_) => Err(Trouble::Refused(crate::UNEXPECTED.into())),
                        Err(trouble) => Err(trouble),
                    };
                    let _ = proxy.send_event(Event::CallAnswered { open, attempt, result });
                });
            }
            Told::Sound(true) => {
                (call.state, call.sound_gone) = (State::On, false);
                call.since = call.since.or_else(|| call.now.as_ref().map(|now| now.call.since));
                self.call_gap();
            }
            Told::Sound(false) if call.state == State::Starting => {
                self.call_over(Some("The sound did not connect.".into()));
            }
            Told::Sound(false) => {
                call.sound_gone = true;
                self.call_gap();
                self.call_retry();
            }
            Told::Muted(on) => call.muted = on,
            Told::Held(on) => call.held = on,
            Told::Route(route) => call.route = Some(route),
            Told::Level { mine, theirs } => {
                self.tell_host("callLevel", &json!({ "mine": mine, "theirs": theirs }))?;
            }
            Told::Ended { reason: None, .. } => self.hang_up(),
            Told::Ended { reason, microphone } => {
                call.microphone = microphone;
                self.call_over(reason);
            }
        }
        Ok(())
    }

    /// Starts or ends the time that a call goes on without its sound or its link.
    fn call_gap(&mut self) {
        let Some(call) = &mut self.call else { return };
        if !call.sound_gone && !call.link_gone {
            call.gap = None;
        } else if call.gap.is_none() {
            let (id, since, proxy) = (call.id, Instant::now(), self.proxy.clone());
            call.gap = Some(since);
            thread::spawn(move || {
                thread::sleep(CALL_ALONE);
                let _ = proxy.send_event(Event::CallAlone { id, since });
            });
        }
    }

    pub(crate) fn call_alone(&mut self, id: Uuid, since: Instant) {
        if self.call.as_ref().is_some_and(|c| c.id == id && c.gap == Some(since)) {
            self.call_over(Some("The connection was lost.".into()));
        }
    }

    /// A new offer, because the sound is gone.
    fn call_retry(&self) {
        let Some(Call { id, attempt, .. }) = self.call else { return };
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            thread::sleep(AGAIN);
            let _ = proxy.send_event(Event::CallRetry { id, attempt });
        });
    }

    pub(crate) fn call_renew(&mut self, id: Uuid, attempt: u64) {
        if let Some(call) =
            self.call.as_mut().filter(|c| c.id == id && c.attempt == attempt && c.gap.is_some())
        {
            // The page sees the number and makes the offer.
            call.attempt += 1;
            call.way = None;
            self.surface.call_offer(id);
        }
    }

    pub(crate) fn call_answered(
        &mut self,
        open: Former,
        attempt: u64,
        result: Result<String, Trouble>,
    ) -> anyhow::Result<()> {
        let id = open.id;
        // The start can reach the daemon after the hang-up.
        if result.is_ok() && self.call.as_ref().is_none_or(|c| c.id != id || c.state == State::Over) {
            self.end_there(open);
            return Ok(());
        }
        let Some(call) =
            self.call.as_mut().filter(|c| c.id == id && c.attempt == attempt && c.state != State::Over)
        else {
            return Ok(());
        };
        match result {
            Ok(mut answer) => {
                let remote = self.computers.get(&call.computer).and_then(|c| c.remote.as_ref());
                if let Some(remote) = remote {
                    // Without it a straight way can still stand.
                    call.way = Way::open(remote.link.alone(), call.agent, id, &mut answer).ok().flatten();
                }
                self.surface.call_answer(id, &answer);
                if !self.surface.calls() {
                    let value = json!({ "id": id, "attempt": attempt, "answer": answer });
                    self.tell_host("callAnswer", &value)?;
                }
                self.read_call();
            }
            Err(Trouble::Away(_)) if call.gap.is_some() => self.call_retry(),
            Err(Trouble::Refused(text) | Trouble::Away(text)) => {
                let computer = call.computer;
                self.call_over(Some(text));
                // The daemon can know only since this call that something is missing.
                self.load(computer);
            }
        }
        Ok(())
    }

    fn read_call(&mut self) {
        let Some(call) = self.call.as_mut().filter(|c| c.reader.is_none()) else { return };
        let Some(known) = self.computers.get(&call.computer) else { return };
        let stop = Arc::new(AtomicBool::new(false));
        call.reader = Some(Reader(stop.clone()));
        let (connect, proxy, agent, id) = (known.connect.clone(), self.proxy.clone(), call.agent, call.id);
        // The call screen of a phone shows what the agent does and sends, also while another view is under it.
        if self.surface.calls() {
            let proxy = proxy.clone();
            crate::follow_chat(connect.clone(), agent, stop.clone(), move |after, result| {
                proxy.send_event(Event::CallChat { id, after, result }).is_ok()
            });
        }
        thread::spawn(move || {
            let mut after = None;
            while !stop.load(Ordering::Relaxed) {
                let result = match ask(&connect, &Request::CallRead { agent, id, after }) {
                    Ok(Reply::Call(now)) => Ok(Box::new(now)),
                    Ok(_) => Err(Trouble::Refused(crate::UNEXPECTED.into())),
                    Err(trouble) => Err(trouble),
                };
                let away = matches!(result, Err(Trouble::Away(_)));
                let over = match &result {
                    Ok(now) => {
                        after = Some(now.mark);
                        now.call.state == CallState::Ended
                    }
                    Err(trouble) => matches!(trouble, Trouble::Refused(_)),
                };
                if proxy.send_event(Event::CallNow { id, result }).is_err() || over {
                    return;
                }
                if away {
                    thread::sleep(AGAIN);
                }
            }
        });
    }

    pub(crate) fn call_now(&mut self, id: Uuid, result: Result<Box<CallNow>, Trouble>) {
        let Some(call) = self.call.as_mut().filter(|c| c.id == id && c.state != State::Over) else {
            return;
        };
        match result {
            Ok(now) => {
                call.link_gone = false;
                if call.state == State::On {
                    call.since = call.since.or(Some(now.call.since));
                }
                let (ended, reason) = (now.call.state == CallState::Ended, now.call.reason.clone());
                call.replaced = now.call.replaced;
                call.now = Some(*now);
                match (ended, call.replaced, reason) {
                    (false, ..) => {}
                    (true, true, _) => return self.call_over(None),
                    // Somebody hung up, for example in the CLI.
                    (true, false, None) => return self.hang_up(),
                    (true, false, reason) => return self.call_over(reason),
                }
            }
            Err(Trouble::Refused(text)) => return self.call_over(Some(text)),
            // Without its own daemon nothing of the call is left to go on with.
            Err(Trouble::Away(text)) if call.computer.is_none() => return self.call_over(Some(text)),
            Err(Trouble::Away(_)) => call.link_gone = true,
        }
        self.call_gap();
    }

    pub(crate) fn call_shown(&self) -> Value {
        let Some(call) = &self.call else { return Value::Null };
        let now = call.now.as_ref();
        let state = self.computers.get(&call.computer).and_then(|c| c.state.as_ref());
        let agent = state.and_then(|s| s.tabs.iter().find(|tab| tab.id == call.agent)?.agent.as_ref());
        json!({
            "id": call.id,
            "attempt": call.attempt,
            "computer": call.computer,
            "project": call.project,
            "agent": call.agent,
            "name": call.name,
            "project_name": call.project_name,
            "state": match call.state {
                State::Starting => "starting",
                State::On => "on",
                State::Over => "over",
            },
            "gap": call.gap.is_some(),
            "since": call.since,
            "until": now.and_then(|now| now.call.until),
            "muted": call.muted,
            "held": call.held,
            "route": call.route,
            "limit": now.and_then(|now| now.limit.as_ref()),
            "tab": now.map(|now| computer::tab(now.agent.clone())),
            "reason": call.reason.as_ref().filter(|_| call.state == State::Over),
            "microphone": call.microphone,
            // `Command::Call` opens the page of what is missing.
            "setup": call.state == State::Over && agent.is_some_and(|a| a.calls_need.is_some()),
            "replaced": call.replaced,
        })
    }
}
