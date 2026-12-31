//! A new project from a conversation with its own setup agent. The draft and its agent live in the
//! daemon of their computer. The window shows that agent like any other, and it reads the draft while
//! the draft is open. Nothing is written in a project folder before the user approves.

use crate::{
    Event, Proxy,
    computer::ComputerId,
    daemon::{self, Connect, Reader},
};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};
use sw8_protocol::client::{
    Agent, AgentState, Draft, DraftState, ErrorCode, Planner, ProposalText, Reply, Request, Text,
};
use uuid::Uuid;

/// Between two reads while the agent runs.
const BUSY: Duration = Duration::from_secs(1);
/// Between two reads while nothing runs: another window can change the draft.
const QUIET: Duration = Duration::from_secs(3);
/// After the last key, before the text is saved.
const TYPING: Duration = Duration::from_secs(1);
const AWAY: &str = "The connection broke. Waiting for this computer…";

/// The new project that the user works on, also while the window shows something else.
#[derive(Default)]
pub struct Create {
    /// Of the open draft, else where the next one goes.
    pub computer: ComputerId,
    /// What can set up a project there. `None`: not known yet.
    pub providers: Option<Vec<Planner>>,
    /// The question for `providers` is on its way, or it has its answer.
    pub asked: bool,
    /// `None`: an empty one, which exists only when the user writes.
    pub open: Option<Open>,
    /// Files are over the window.
    pub dropping: bool,
}

/// What the user has not sent yet. The daemon keeps a copy, and the last write wins.
/// `None` for model and effort: the CLI's own default.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Unsent {
    pub text: String,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl Unsent {
    fn request(&self, draft: Uuid) -> Request {
        Request::DraftSave {
            draft,
            provider: self.provider.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            text: self.text.clone(),
        }
    }
}

enum Job {
    /// `now`: a choice. Text waits until the user pauses.
    Save(Unsent, bool),
    Create {
        revision: Uuid,
    },
    /// The user's version of the saved `revision`. `seq` comes back with the answer.
    Edit {
        seq: u32,
        revision: Uuid,
        proposal: ProposalText,
    },
    Suggestion {
        revision: Uuid,
        accept: bool,
    },
    /// `say`: the user asked for it, so the answer of the daemon is shown.
    Delete {
        say: bool,
    },
}

pub enum News {
    /// A read, or the answer to a save.
    Draft(Box<Draft>),
    Created(Result<Box<Draft>, String>),
    /// The answer to the edit `seq`.
    Edited(u32, Result<Box<Draft>, String>),
    /// With what the daemon said, if the user asked for it.
    Deleted(Result<Option<String>, String>),
    /// The daemon said no to a save. Nothing changed there.
    Refused(String),
    /// The computer does not answer now. The reads go on.
    Away,
    /// Another window approved or deleted it.
    Gone,
}

/// The draft that the window shows.
pub struct Open {
    pub id: Uuid,
    pub computer: ComputerId,
    talk: Talk,
    jobs: Option<Sender<Job>>,
    worker: Option<thread::JoinHandle<()>>,
    connect: Connect,
    proxy: Proxy,
}

/// What the window knows of a draft.
#[derive(Default)]
pub struct Talk {
    /// What the daemon said last.
    pub known: Option<Draft>,
    pub unsent: Unsent,
    /// Counts the times that `unsent.text` came from the daemon, so the page puts it into its field.
    pub restored: u32,
    /// The daemon has it. Before that it is only in this window.
    pub saved: bool,
    /// Opened from the daemon and not read yet. A draft that this window made has nothing to read.
    pub reading: bool,
    /// The user sent the first message. The agent gets it as soon as it takes input.
    pub posting: bool,
    /// Its agent starts when the daemon has the draft.
    start: bool,
    /// The user pressed 'Dictate' or 'Call', so the agent starts without a first message.
    voice: bool,
    pub creating: bool,
    pub problem: Option<String>,
    /// The edit on its way.
    pub saving: Option<u32>,
    /// The last edit that got its answer, with the daemon's reason if it was not saved.
    pub edited: Option<(u32, Option<String>)>,
}

impl std::ops::Deref for Open {
    type Target = Talk;
    fn deref(&self) -> &Talk {
        &self.talk
    }
}

impl std::ops::DerefMut for Open {
    fn deref_mut(&mut self) -> &mut Talk {
        &mut self.talk
    }
}

impl Open {
    /// `saved`: one from the list of the daemon, which loads at once. Its agent starts if it has a
    /// conversation.
    pub fn new(id: Uuid, computer: ComputerId, saved: bool, connect: Connect, proxy: Proxy) -> Open {
        let talk = Talk { saved, reading: saved, start: saved, ..Talk::default() };
        let mut open = Open { id, computer, talk, jobs: None, worker: None, connect, proxy };
        if saved {
            open.worker(true);
        }
        open
    }

    /// Saves after the user paused. Nothing is saved before there is something, and a draft that the
    /// user emptied again before its conversation began is gone.
    pub fn edit(&mut self, now: bool) {
        if self.unsent.text.trim().is_empty() && !self.talking() && !self.voice {
            if self.saved {
                self.job(Job::Delete { say: false });
                // The next text is another draft. The answer to this delete finds no open one.
                (self.id, self.jobs, self.known) = (Uuid::new_v4(), None, None);
                (self.talk.saved, self.talk.reading) = (false, false);
            }
            return;
        }
        // The daemon keeps a draft only with its agent CLI. The text waits here until the list is known.
        if self.unsent.provider.is_empty() {
            return;
        }
        self.saved = true;
        let job = Job::Save(self.unsent.clone(), now);
        self.job(job);
    }

    /// The first message: the conversation begins.
    pub fn send(&mut self) {
        if self.posting || self.unsent.text.trim().is_empty() || !self.loaded() {
            return;
        }
        (self.posting, self.start, self.problem) = (true, true, None);
        self.edit(true);
    }

    pub fn start_voice(&mut self) {
        if self.loaded() && !self.talking() {
            (self.voice, self.start, self.problem) = (true, true, None);
            self.edit(true);
        }
    }

    pub fn create(&mut self, revision: Uuid) {
        if self.creating || !matches!(self.state(), "idle" | "running") {
            return;
        }
        (self.creating, self.problem) = (true, None);
        self.job(Job::Create { revision });
    }

    /// The user saves the edited proposal.
    pub fn save_proposal(&mut self, seq: u32, revision: Uuid, proposal: ProposalText) {
        if self.saving.is_some() {
            return;
        }
        self.saving = Some(seq);
        self.job(Job::Edit { seq, revision, proposal });
    }

    pub fn suggestion(&mut self, revision: Uuid, accept: bool) {
        self.problem = None;
        self.job(Job::Suggestion { revision, accept });
    }

    pub fn delete(&mut self) {
        self.job(Job::Delete { say: true });
    }

    fn job(&mut self, job: Job) {
        if self.jobs.is_none() {
            // Only its first save makes it known to the daemon.
            self.worker(false);
        }
        let _ = self.jobs.as_ref().unwrap().send(job);
    }

    /// When the window ends. The text that waits for the pause of the user is saved first.
    /// It waits at most 3 s for a computer that does not answer. Then that text is lost.
    pub fn close(mut self) {
        self.jobs = None;
        let Some(worker) = self.worker.take() else { return };
        let end = Instant::now() + Duration::from_secs(3);
        while !worker.is_finished() && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// `exists`: in the daemon already, so it is read at once.
    fn worker(&mut self, exists: bool) {
        let (jobs, queue) = mpsc::channel();
        self.jobs = Some(jobs);
        let (id, connect, proxy) = (self.id, self.connect.clone(), self.proxy.clone());
        self.worker = Some(thread::spawn(move || work(id, exists, &connect, &queue, &proxy)));
    }
}

impl Talk {
    /// The first agent CLI that works, until the user chooses. Model and effort stay the CLI's own.
    pub fn default_planner(&mut self, planners: &[Planner]) {
        if !self.unsent.provider.is_empty() || !self.loaded() {
            return;
        }
        // One that needs a sign-in first is better than none: the draft is saved meanwhile.
        if let Some(p) = planners.iter().find(|p| p.problem.is_none()).or(planners.first()) {
            self.unsent.provider = p.provider.clone();
        }
    }

    pub fn agent(&self) -> Option<&Agent> {
        self.known.as_ref()?.agent.as_ref()
    }

    /// Its conversation has begun, so the window shows its agent.
    pub fn talking(&self) -> bool {
        self.posting
            || self.agent().is_some_and(|a| a.native_session.is_some() || a.state != AgentState::Stopped)
    }

    /// The agent to start now, once.
    pub fn start_now(&mut self) -> Option<&Agent> {
        let agent = self.known.as_ref()?.agent.as_ref()?;
        // One that still stops starts after that.
        if !self.start || agent.state == AgentState::Stopping {
            return None;
        }
        self.start = false;
        let wanted = self.posting || self.voice || agent.native_session.is_some();
        (wanted && agent.state == AgentState::Stopped).then_some(agent)
    }

    /// The state for the page.
    pub fn state(&self) -> &'static str {
        match self.known.as_ref().map(|k| k.state) {
            _ if self.creating => "creating",
            Some(DraftState::Created) => "created",
            Some(DraftState::Running) => "running",
            Some(DraftState::Idle) => "idle",
            None if self.reading => "loading",
            None | Some(DraftState::Unknown) => "idle",
        }
    }

    pub fn loaded(&self) -> bool {
        !self.reading || self.known.is_some()
    }

    pub fn apply(&mut self, news: News) {
        match news {
            News::Draft(draft) => self.learn(*draft),
            News::Created(result) => {
                self.creating = false;
                match result {
                    Ok(draft) => self.learn(*draft),
                    Err(text) => self.problem = Some(text),
                }
            }
            News::Edited(seq, result) => {
                self.saving = None;
                let problem = match result {
                    Ok(draft) => {
                        self.learn(*draft);
                        None
                    }
                    Err(text) => Some(text),
                };
                self.edited = Some((seq, problem));
            }
            News::Refused(text) => (self.problem, self.posting) = (Some(text), false),
            News::Away => self.problem = Some(AWAY.into()),
            News::Deleted(_) | News::Gone => {}
        }
    }

    fn learn(&mut self, draft: Draft) {
        // What the user left unsent, also in another window. A draft that this window made has its text here.
        if self.known.is_none() && self.unsent.text.is_empty() {
            self.unsent = Unsent {
                text: draft.unsent.clone(),
                provider: draft.provider.clone(),
                model: draft.model.clone(),
                effort: draft.effort.clone(),
            };
            self.restored += 1;
        }
        if self.problem.as_deref() == Some(AWAY) {
            self.problem = None;
        }
        self.known = Some(draft);
    }
}

/// One connection for the reads and saves of one draft, in the order of the user. An approval goes
/// once on a connection of its own: after an error the draft is only read.
fn work(id: Uuid, mut exists: bool, connect: &Connect, queue: &Receiver<Job>, proxy: &Proxy) {
    let tell = |news| proxy.send_event(Event::Draft { id, news }).is_ok();
    let mut reader = Reader::new(connect.clone());
    let mut busy = true;
    let mut pending: Option<(Unsent, Instant)> = None;
    let mut next = Instant::now();
    loop {
        let due = pending.as_ref().map_or(next, |(_, at)| (*at).min(next));
        let job = match queue.recv_timeout(due.saturating_duration_since(Instant::now())) {
            Ok(Job::Save(unsent, now)) => {
                let at = if now { Instant::now() } else { Instant::now() + TYPING };
                pending = Some((unsent, at));
                None
            }
            Ok(job) => Some(job),
            Err(RecvTimeoutError::Timeout) => None,
            // The window closed the draft. What the user typed last still goes.
            Err(RecvTimeoutError::Disconnected) => {
                if let Some((unsent, _)) = pending {
                    let _ = reader.try_ask(&unsent.request(id));
                }
                return;
            }
        };
        let saves = pending.as_ref().is_some_and(|(_, at)| job.is_some() || *at <= Instant::now());
        if saves {
            let (unsent, _) = pending.take().unwrap();
            let news = match reader.try_ask(&unsent.request(id)) {
                Ok(Ok(Reply::Draft(draft))) => {
                    (exists, busy) = (true, draft.state == DraftState::Running);
                    News::Draft(draft.into())
                }
                Ok(Ok(_)) => News::Refused(crate::UNEXPECTED.into()),
                Ok(Err(e)) => News::Refused(e.message),
                Err(_) => News::Away,
            };
            if !tell(news) {
                return;
            }
        }
        let news = match job {
            None if exists && next <= Instant::now() => match reader.try_ask(&read(id)) {
                Ok(Ok(Reply::Draft(draft))) => {
                    busy = draft.state == DraftState::Running;
                    Some(News::Draft(draft.into()))
                }
                Ok(Err(e)) if e.code == ErrorCode::NotFound => Some(News::Gone),
                Ok(_) => None,
                Err(_) => Some(News::Away),
            },
            None => None,
            Some(Job::Save(..)) => unreachable!(),
            Some(Job::Create { revision }) => {
                let create = Request::DraftCreate { draft: id, revision };
                let result = match daemon::try_change(connect, &create) {
                    Ok(Ok(Reply::Draft(draft))) => Ok(draft),
                    Ok(Ok(_)) => Err(crate::UNEXPECTED.to_string()),
                    Ok(Err(e)) => Err(e.message),
                    // The same approval again gives the same project, and nothing twice.
                    Err(_) => match read_until(&mut reader, id, &tell) {
                        Some(draft) if draft.state == DraftState::Created => Ok(draft),
                        Some(_) => {
                            Err("The connection broke and the project was not created. Try again.".into())
                        }
                        None => return,
                    },
                };
                Some(News::Created(result.map(Box::new)))
            }
            Some(Job::Edit { seq, revision, proposal }) => {
                let request = Request::DraftEdit { draft: id, revision, proposal: proposal.clone() };
                let result = match daemon::try_change(connect, &request) {
                    Ok(Ok(Reply::Draft(draft))) => Ok(draft),
                    Ok(Ok(_)) => Err(crate::UNEXPECTED.to_string()),
                    Ok(Err(e)) => Err(e.message),
                    // Saved if the daemon now has exactly this one as the user's.
                    Err(_) => match read_until(&mut reader, id, &tell) {
                        Some(draft)
                            if draft.proposal.as_ref().is_some_and(|p| p.edited && p.text() == proposal) =>
                        {
                            Ok(draft)
                        }
                        Some(_) => {
                            Err("The connection broke and your edits are not saved. Save again.".into())
                        }
                        None => return,
                    },
                };
                Some(News::Edited(seq, result.map(Box::new)))
            }
            Some(Job::Suggestion { revision, accept }) => {
                match reader.try_ask(&Request::DraftSuggestion { draft: id, revision, accept }) {
                    Ok(Ok(Reply::Draft(draft))) => Some(News::Draft(draft.into())),
                    Ok(Ok(_)) => Some(News::Refused(crate::UNEXPECTED.into())),
                    Ok(Err(e)) => Some(News::Refused(e.message)),
                    Err(_) => Some(News::Away),
                }
            }
            Some(Job::Delete { say }) => {
                let result = match reader.try_ask(&Request::DraftDelete { draft: id }) {
                    Ok(Ok(Reply::Text(Text { text }))) => Ok(say.then_some(text)),
                    Ok(Ok(_)) => Ok(None),
                    Ok(Err(e)) if e.code == ErrorCode::NotFound => Ok(None),
                    Ok(Err(e)) => Err(e.message),
                    Err(text) => Err(text),
                };
                let _ = tell(News::Deleted(result));
                return;
            }
        };
        if let Some(news) = news
            && !tell(news)
        {
            return;
        }
        if next <= Instant::now() {
            next = Instant::now() + if busy { BUSY } else { QUIET };
        }
    }
}

fn read(draft: Uuid) -> Request {
    Request::DraftRead { draft }
}

/// Reads the draft until its computer answers. `None`: the window closed it meanwhile.
fn read_until(reader: &mut Reader, id: Uuid, tell: &impl Fn(News) -> bool) -> Option<Draft> {
    loop {
        match reader.try_ask(&read(id)) {
            Ok(Ok(Reply::Draft(draft))) => return Some(draft),
            Ok(_) | Err(_) if !tell(News::Away) => return None,
            _ => thread::sleep(BUSY),
        }
    }
}

/// The paths as words for a shell. Only one that needs it is quoted.
pub fn quoted(paths: &[PathBuf]) -> String {
    let word = |path: &PathBuf| {
        let text = path.to_string_lossy();
        let plain = !text.is_empty() && text.chars().all(|c| c.is_alphanumeric() || "/._-+,:@%".contains(c));
        if plain { text.into_owned() } else { format!("'{}'", text.replace('\'', r"'\''")) }
    };
    paths.iter().map(word).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(state: AgentState, session: Option<&str>) -> Box<Draft> {
        serde_json::from_value(serde_json::json!({
            "draft": Uuid::nil(), "title": "New project", "provider": "fake", "unsent": "kept",
            "state": "idle", "updated": 0,
            "agent": { "id": Uuid::nil(), "project": Uuid::nil(), "name": "setup", "provider": "fake",
                "state": state, "terminal": null, "native_session": session, "turns": 0 },
        }))
        .unwrap()
    }

    #[test]
    fn an_agent_starts_once_and_only_for_a_conversation() {
        // Opened from the list with only typed text: no agent shows, and nothing starts.
        let mut talk = Talk { saved: true, reading: true, start: true, ..Talk::default() };
        talk.apply(News::Draft(draft(AgentState::Stopped, None)));
        assert_eq!((talk.unsent.text.as_str(), talk.restored, talk.talking()), ("kept", 1, false));
        assert!(talk.start_now().is_none());

        // The user sends it: its agent starts once.
        (talk.posting, talk.start) = (true, true);
        assert!(talk.talking() && talk.start_now().is_some() && talk.start_now().is_none());

        // One with a conversation starts when it opens, and not while it runs.
        let mut talk = Talk { start: true, ..Talk::default() };
        talk.apply(News::Draft(draft(AgentState::Running, Some("s"))));
        assert!(talk.talking() && talk.start_now().is_none());
        let mut talk = Talk { start: true, ..Talk::default() };
        talk.apply(News::Draft(draft(AgentState::Stopped, Some("s"))));
        assert!(talk.start_now().is_some());

        // Left and opened again at once: it starts when its stop is over.
        let mut talk = Talk { start: true, ..Talk::default() };
        talk.apply(News::Draft(draft(AgentState::Stopping, Some("s"))));
        assert!(talk.start_now().is_none());
        talk.apply(News::Draft(draft(AgentState::Stopped, Some("s"))));
        assert!(talk.start_now().is_some() && talk.start_now().is_none());
    }

    #[test]
    fn paths_stay_whole_words() {
        let paths = ["/a/b.txt", "/My Files/it's", ""].map(PathBuf::from);
        assert_eq!(quoted(&paths), r"/a/b.txt '/My Files/it'\''s' ''");
    }
}
