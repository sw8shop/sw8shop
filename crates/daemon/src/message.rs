//! The message box of each agent: the text that the user has not sent, the same on every client, and the
//! recordings that an addon with `[dictation]` turns into text at its end. Both last over a restart.
//!
//! One program runs for the whole computer and takes one recording at a time, in the order they came,
//! because a speech model needs much memory. It ends soon after its last use.

use crate::{
    Daemon, Result, action,
    agent::Runner,
    at,
    chat::Chat,
    files::{CUT_OFF, Copying},
    internal,
    speech::Speech,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use sw8_contract::dictation::{Done, Recorded};
use sw8_platform::Private;
use sw8_protocol::{
    AgentId, Home, ProjectId,
    client::{
        BoxFile, Dictation, DictationState, Error, ErrorCode, FileState, MessageBox, Recording,
        RecordingState,
    },
};
use tokio::{
    sync::Notify,
    time::{Instant, sleep},
};
use uuid::Uuid;

/// Of 16 kHz mono with 16 bits, after the head of the file.
const BYTES_A_SECOND: usize = 32_000;
const WAV_HEAD: usize = 44;
/// The shortest time that a program stays without a use. A client that records says so more often.
const SHORTEST_IDLE: Duration = Duration::from_secs(30);
/// Of the chat, for the names and terms of the work.
const MOST_SAID: usize = 20;
/// While the model is not there, a reader learns this soon that it came.
const CHECK_AGAIN: Duration = Duration::from_secs(5);
const CHECK_CALLS_AGAIN: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Messages {
    pub boxes: Mutex<HashMap<AgentId, Held>>,
    /// The copies into them, by file.
    pub copies: Mutex<HashMap<Uuid, Arc<Copying>>>,
    queue: Mutex<Queue>,
    /// Something new is in the queue.
    new: Notify,
    /// The program that runs.
    pub speech: tokio::sync::Mutex<Option<Arc<Speech>>>,
    /// What the program of a release said last about its model, by the release's digest.
    checked: Mutex<HashMap<String, (Dictation, Instant)>>,
    /// One look at a time at what is not in `checked`.
    looks: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
struct Queue {
    /// `None`: only the program starts, because a recording comes soon.
    waiting: VecDeque<(AgentId, Option<Uuid>)>,
    /// A task works on it.
    works: bool,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Held {
    text: String,
    /// Goes up with each change of the text.
    revision: u64,
    /// The revision that a client wrote last. The later ones only added at the end.
    written: u64,
    /// What each later one added.
    added: Vec<(u64, String)>,
    recordings: Vec<Recording>,
    #[serde(default)]
    pub files: Vec<BoxFile>,
}

impl Held {
    fn add(&mut self, text: &str) {
        let space = !self.text.is_empty() && !self.text.ends_with(char::is_whitespace);
        let text = format!("{}{text}", if space { " " } else { "" });
        self.text.push_str(&text);
        self.revision += 1;
        self.added.push((self.revision, text));
    }

    /// `text` of a client that knew `revision`, and what came at the end since then.
    fn write(&mut self, revision: u64, text: &str) {
        let since = self.added.iter().filter(|(at, _)| *at > revision).map(|(_, text)| &text[..]);
        self.text = std::iter::once(text).chain(since).collect();
        self.revision += 1;
        self.written = self.revision;
        self.added.clear();
    }

    fn recording(&mut self, id: Uuid) -> Result<&mut Recording> {
        let missing = || Error::new(ErrorCode::NotFound, "there is no such recording any more");
        self.recordings.iter_mut().find(|recording| recording.id == id).ok_or_else(missing)
    }
}

impl Messages {
    /// Its page for this computer can have changed what it has.
    pub fn forget_checks(&self, addon: &str) {
        self.checked.lock().unwrap().retain(|_, (known, _)| known.addon != addon);
    }

    /// The program of an addon that goes. It has a model in memory and its files open.
    pub async fn end_speech(&self, addon: &str) {
        let speech = self.speech.lock().await.take_if(|speech| speech.addon == addon);
        if let Some(speech) = speech {
            speech.end().await;
        }
    }

    /// Those of the last daemon. What it worked on begins again.
    pub fn load(home: &Home) -> Messages {
        let messages = Messages::default();
        {
            let (mut boxes, mut queue) = (messages.boxes.lock().unwrap(), messages.queue.lock().unwrap());
            let folders = fs::read_dir(home.messages()).into_iter().flatten().flatten();
            let mut waiting = vec![];
            for folder in folders {
                let Ok(agent) = folder.file_name().to_string_lossy().parse::<AgentId>() else { continue };
                let read = fs::read(folder.path().join("box.json")).unwrap_or_default();
                let Ok(mut held) = serde_json::from_slice::<Held>(&read) else { continue };
                for file in held.files.iter_mut().filter(|file| file.state == FileState::Copying) {
                    (file.state, file.reason) = (FileState::Failed, Some(CUT_OFF.into()));
                }
                for recording in &mut held.recordings {
                    if matches!(recording.state, RecordingState::Waiting | RecordingState::Working) {
                        recording.state = RecordingState::Waiting;
                        waiting.push((recording.at, agent, recording.id));
                    }
                }
                boxes.insert(agent, held);
            }
            waiting.sort();
            queue.waiting = waiting.into_iter().map(|(_, agent, id)| (agent, Some(id))).collect();
        }
        messages
    }
}

/// When the addon can have got what it needs meanwhile. `None`: it has all.
fn check_again(known: &Dictation) -> Option<Duration> {
    let calls = known.calls.as_ref().map(|calls| calls.state);
    match (known.state, calls) {
        (DictationState::Ready, None | Some(DictationState::Ready)) => None,
        // Many need no calls, and each look starts a program.
        (DictationState::Ready, Some(DictationState::Missing)) => Some(CHECK_CALLS_AGAIN),
        _ => Some(CHECK_AGAIN),
    }
}

impl Daemon {
    /// If a call through this release needs something first. Also while nobody asked it.
    pub fn voice_missing(&self, digest: &str) -> bool {
        let checked = self.messages.checked.lock().unwrap();
        checked.get(digest).is_none_or(|(known, _)| {
            known.calls.as_ref().is_some_and(|calls| calls.state != DictationState::Ready)
        })
    }

    /// Asks the voices of these projects that nobody asked yet, so that the next list of agents knows it.
    pub fn look_at_voices(self: &Arc<Self>, projects: HashSet<ProjectId>) {
        let unknown = |project: &ProjectId| {
            let release = self.speech_release(*project);
            release.is_some_and(|r| {
                r.manifest.dictation.as_ref().is_some_and(|dictation| dictation.calls.is_some())
                    && !self.messages.checked.lock().unwrap().contains_key(&r.digest)
            })
        };
        let projects: Vec<_> = projects.into_iter().filter(unknown).collect();
        if projects.is_empty() {
            return;
        }
        let Ok(look) = self.messages.looks.clone().try_lock_owned() else { return };
        let daemon = self.clone();
        tokio::spawn(async move {
            for project in projects {
                daemon.dictation(project, false).await;
            }
            drop(look);
        });
    }

    pub fn message_folder(&self, agent: AgentId) -> PathBuf {
        self.home.messages().join(agent.to_string())
    }

    fn recording_file(&self, agent: AgentId, id: Uuid) -> PathBuf {
        self.message_folder(agent).join(format!("{id}.wav"))
    }

    /// Changes the box, keeps it on the disk and wakes who reads the chat.
    pub async fn change_box<T>(
        &self,
        agent: AgentId,
        change: impl FnOnce(&mut Held) -> Result<T>,
    ) -> Result<(T, Held)> {
        let done = {
            let mut boxes = self.messages.boxes.lock().unwrap();
            let held = boxes.entry(agent).or_default();
            let done = change(held)?;
            let folder = self.message_folder(agent);
            let file = folder.join("box.json");
            let new = folder.join("box.new");
            let text = serde_json::to_vec(held).map_err(internal)?;
            fs::DirBuilder::new()
                .recursive(true)
                .private()
                .create(&folder)
                .and_then(|()| fs::write(&new, &text))
                .and_then(|()| fs::rename(&new, &file))
                .map_err(|e| at(&file, e))?;
            (done, serde_json::from_slice(&text).map_err(internal)?)
        };
        self.wake_chat(agent).await;
        Ok(done)
    }

    pub async fn wake_chat(&self, agent: AgentId) {
        if let Some(chat) = self.open_chat(agent).await {
            chat.wake();
        }
    }

    /// Starts none.
    async fn open_chat(&self, agent: AgentId) -> Option<Arc<Chat>> {
        if let Some(Runner::Chat(chat)) = self.agent_runner(agent) {
            return Some(chat);
        }
        let slot = self.chats.lock().unwrap().get(&agent).cloned()?;
        slot.lock().await.clone()
    }

    /// `fresh`: a client opens the chat now.
    pub async fn message_box(&self, agent: AgentId, project: ProjectId, fresh: bool) -> MessageBox {
        let dictation = self.dictation(project, fresh).await;
        let boxes = self.messages.boxes.lock().unwrap();
        let (text, revision, recordings, files) = boxes
            .get(&agent)
            .map(|held| (held.text.clone(), held.revision, held.recordings.clone(), held.files.clone()))
            .unwrap_or_default();
        MessageBox { text, revision, recordings, files, dictation }
    }

    /// See `Request::MessageSave`.
    pub async fn save_message(&self, agent: AgentId, revision: u64, text: &str) -> Result<MessageBox> {
        let project = self.agent(agent)?.agent.project;
        self.change_box(agent, |held| {
            if revision < held.written {
                return Err(Error::new(ErrorCode::Conflict, "another client changed the text meanwhile"));
            }
            held.write(revision, text);
            Ok(())
        })
        .await?;
        Ok(self.message_box(agent, project, false).await)
    }

    /// The text of a client that knew `revision` is sent. What came at the end since then stays.
    pub async fn sent_message(&self, agent: AgentId, revision: u64, text: &str) -> Result<()> {
        let change = |held: &mut Held| {
            // Another client wrote it later: only the same text is the one that was sent.
            if revision >= held.written || held.text == text {
                held.write(revision, "");
                held.text = held.text.trim_start().to_owned();
            }
            Ok(())
        };
        self.change_box(agent, change).await.map(drop)
    }

    pub async fn dictation(&self, project: ProjectId, fresh: bool) -> Option<Dictation> {
        let release = self.speech_release(project)?;
        let known = self.messages.checked.lock().unwrap().get(&release.digest).cloned();
        if let Some((known, at)) = known
            && !fresh
            && check_again(&known).is_none_or(|time| at.elapsed() < time)
        {
            return Some(known);
        }
        let check = async {
            let command = self.speech_command(&release, "check")?;
            let output = action::run(command.into(), vec![], ()).await?;
            serde_json::from_str::<Dictation>(&output).map_err(internal)
        };
        let mut found = check.await.unwrap_or_else(|e| Dictation {
            addon: String::new(),
            state: DictationState::Missing,
            text: format!("{} does not work: {}", release.manifest.name, e.message),
            calls: None,
        });
        found.addon = release.manifest.id.clone();
        let now = (found.clone(), Instant::now());
        self.messages.checked.lock().unwrap().insert(release.digest.clone(), now);
        Some(found)
    }

    /// See `Request::Dictate`.
    pub async fn dictate(self: &Arc<Self>, agent: AgentId, id: Uuid, audio: &str) -> Result<()> {
        let invalid = |message: &str| Error::new(ErrorCode::InvalidRequest, message);
        let project = self.agent(agent)?.agent.project;
        if self.speech_release(project).is_none() {
            return Err(Error::new(ErrorCode::NotEnabled, "the project has no addon for dictation"));
        }
        let bytes = STANDARD.decode(audio).map_err(|_| invalid("the recording is not base64"))?;
        if !bytes.starts_with(b"RIFF") || bytes.len() <= WAV_HEAD {
            return Err(invalid("the recording is not a WAV file, or it is empty"));
        }
        let known = |held: &Held| held.recordings.iter().any(|recording| recording.id == id);
        if self.messages.boxes.lock().unwrap().get(&agent).is_some_and(known) {
            return Ok(());
        }
        let seconds = ((bytes.len() - WAV_HEAD) / BYTES_A_SECOND) as u32;
        let file = self.recording_file(agent, id);
        let folder = self.message_folder(agent);
        fs::DirBuilder::new().recursive(true).private().create(&folder).map_err(|e| at(&folder, e))?;
        fs::write(&file, bytes).map_err(|e| at(&file, e))?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let recording = Recording {
            id,
            at: now.saturating_sub(seconds.into()),
            seconds,
            state: RecordingState::Waiting,
            reason: None,
        };
        self.change_box(agent, |held| {
            held.recordings.push(recording);
            Ok(())
        })
        .await?;
        self.queue_recording(agent, Some(id));
        Ok(())
    }

    pub async fn retry_recording(self: &Arc<Self>, agent: AgentId, id: Uuid) -> Result<()> {
        let change = |held: &mut Held| {
            let recording = held.recording(id)?;
            if matches!(recording.state, RecordingState::Waiting | RecordingState::Working) {
                return Ok(false);
            }
            (recording.state, recording.reason) = (RecordingState::Waiting, None);
            Ok(true)
        };
        if self.change_box(agent, change).await?.0 {
            self.queue_recording(agent, Some(id));
        }
        Ok(())
    }

    pub async fn discard_recording(&self, agent: AgentId, id: Uuid) -> Result<()> {
        self.change_box(agent, |held| {
            held.recording(id)?;
            held.recordings.retain(|recording| recording.id != id);
            Ok(())
        })
        .await?;
        let _ = fs::remove_file(self.recording_file(agent, id));
        Ok(())
    }

    /// The agent is gone, and its text and recordings with it.
    pub fn forget_message(&self, agent: AgentId) {
        self.messages.boxes.lock().unwrap().remove(&agent);
        let _ = fs::remove_dir_all(self.message_folder(agent));
    }

    pub fn queue_recording(self: &Arc<Self>, agent: AgentId, id: Option<Uuid>) {
        self.messages.queue.lock().unwrap().waiting.push_back((agent, id));
        self.work_on_recordings();
    }

    pub fn work_on_recordings(self: &Arc<Self>) {
        let mut queue = self.messages.queue.lock().unwrap();
        if queue.works {
            self.messages.new.notify_one();
        } else if !queue.waiting.is_empty() {
            queue.works = true;
            let daemon = self.clone();
            tokio::spawn(async move { daemon.dictate_all().await });
        }
    }

    async fn dictate_all(self: Arc<Self>) {
        let mut keep = SHORTEST_IDLE;
        loop {
            let running = self.messages.speech.lock().await.clone();
            let next = {
                let mut queue = self.messages.queue.lock().unwrap();
                let next = queue.waiting.pop_front();
                if next.is_none() && running.is_none() {
                    queue.works = false;
                    return;
                }
                next
            };
            let Some((agent, id)) = next else {
                if let Some(running) = running {
                    let over = tokio::select! {
                        () = self.messages.new.notified() => false,
                        () = sleep(keep) => true,
                        () = running.until_ended() => true,
                    };
                    // With the lock, so that no call begins meanwhile.
                    let mut now = self.messages.speech.lock().await;
                    if over && (running.ended() || !running.in_a_call()) {
                        *now = None;
                    }
                }
                continue;
            };
            let Some(id) = id else {
                // Why it does not start comes with the recording.
                let _ = self.speech(&mut *self.messages.speech.lock().await, agent);
                continue;
            };
            let begin = |held: &mut Held| {
                held.recording(id)?.state = RecordingState::Working;
                Ok(())
            };
            // Discarded meanwhile.
            if self.change_box(agent, begin).await.is_err() {
                continue;
            }
            let done = self.dictate_one(&mut keep, agent, id).await;
            let mut finished = false;
            let end = |held: &mut Held| {
                let recording = held.recording(id)?;
                match done {
                    Ok(text) if text.trim().is_empty() => recording.state = RecordingState::Silent,
                    Ok(text) => {
                        held.recordings.retain(|recording| recording.id != id);
                        held.add(text.trim());
                        finished = true;
                    }
                    Err(reason) => {
                        (recording.state, recording.reason) = (RecordingState::Failed, Some(reason));
                    }
                }
                Ok(())
            };
            let ended = self.change_box(agent, end).await;
            if ended.is_ok() && finished {
                let _ = fs::remove_file(self.recording_file(agent, id));
            }
        }
    }

    /// The text, or why there is none.
    async fn dictate_one(
        &self,
        keep: &mut Duration,
        agent: AgentId,
        id: Uuid,
    ) -> std::result::Result<String, String> {
        let chat = self.open_chat(agent).await.map(|chat| chat.said(MOST_SAID)).unwrap_or_default();
        let recorded = Recorded { id, path: self.recording_file(agent, id), chat };
        loop {
            let speech = self.speech(&mut *self.messages.speech.lock().await, agent);
            let (speech, idle) = speech.map_err(|e| e.message)?;
            let done = speech.work(recorded.clone()).await;
            if done.is_err() {
                self.messages.speech.lock().await.take_if(|now| Arc::ptr_eq(now, &speech));
            }
            if let Ok(Done { keep: Some(seconds), .. }) = &done {
                *keep = Duration::from_secs(*seconds).max(SHORTEST_IDLE);
            }
            match done {
                Ok(Done { error: Some(error), .. }) => return Err(error),
                Ok(done) => return Ok(done.text.unwrap_or_default()),
                // It ended by itself in the moment that it got the recording. A new one takes it.
                Err(_) if idle => {}
                Err(e) => return Err(e.to_string()),
            }
        }
    }
}
