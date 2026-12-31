//! The program of the addon with `[dictation]`. One runs for the whole computer, because a speech model needs
//! much memory: it takes the recordings, and from version 11 also the calls, see `sw8_contract::voice`.

use crate::{Daemon, Result, action::Group, internal, package::Release};
use std::{
    collections::HashMap,
    io,
    process::{Command, Stdio},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use sw8_contract::{
    dictation::{Done, Recorded},
    voice::{In, Out},
};
use sw8_protocol::{
    AgentId, ProjectId,
    client::{Error, ErrorCode, Publisher},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    sync::{Notify, mpsc, oneshot, watch},
    time::timeout,
};
use uuid::Uuid;

/// The first version of the contract whose program takes calls, and names the type of each line.
pub const TAKES_CALLS: i64 = 11;
/// For the text of one recording, with the load of the model on a slow computer. A program that hangs must
/// not hold up all later ones.
const LONGEST_WORK: Duration = Duration::from_secs(600);
/// A program that writes without a newline must not fill the memory.
const LONGEST_LINE: u64 = 1 << 20;
/// Lines that the program has not read yet, so that they cannot fill the memory.
const MOST_WAITING: usize = 256;

pub struct Speech {
    pub addon: String,
    pub digest: String,
    lines: mpsc::Sender<Vec<u8>>,
    /// Of the recording that it works on.
    done: Mutex<Option<oneshot::Sender<Done>>>,
    calls: Mutex<HashMap<Uuid, mpsc::UnboundedSender<Out>>>,
    stop: Arc<Notify>,
    ended: watch::Receiver<bool>,
}

impl Drop for Speech {
    fn drop(&mut self) {
        self.stop.notify_one();
    }
}

impl Speech {
    pub fn tell(&self, line: &In) -> io::Result<()> {
        let mut line = serde_json::to_vec(line)?;
        line.push(b'\n');
        self.lines.try_send(line).map_err(|_| io::Error::other("the dictation program takes nothing now"))
    }

    /// One at a time.
    pub async fn work(&self, recorded: Recorded) -> io::Result<Done> {
        let id = recorded.id;
        let (answer, done) = oneshot::channel();
        *self.done.lock().unwrap() = Some(answer);
        let ended = || io::Error::other("the dictation program ended");
        if self.ended() {
            return Err(ended());
        }
        self.tell(&In::Recorded(recorded))?;
        let done = timeout(LONGEST_WORK, done).await;
        let done = done.map_err(|_| io::Error::other("the dictation program hangs"))?.map_err(|_| ended())?;
        match done.id == id {
            true => Ok(done),
            false => Err(io::Error::other("the dictation program answered for another recording")),
        }
    }

    pub fn ended(&self) -> bool {
        *self.ended.borrow()
    }

    pub async fn end(&self) {
        self.stop.notify_one();
        self.until_ended().await;
    }

    pub async fn until_ended(&self) {
        let _ = self.ended.clone().wait_for(|ended| *ended).await;
    }

    /// What it says about a call, until `end_call`.
    pub fn add_call(&self, id: Uuid) -> mpsc::UnboundedReceiver<Out> {
        let (to, from) = mpsc::unbounded_channel();
        let mut calls = self.calls.lock().unwrap();
        // Nobody would end the wait for a program that is gone.
        if !self.ended() {
            calls.insert(id, to);
        }
        from
    }

    pub fn end_call(&self, id: Uuid) {
        if self.calls.lock().unwrap().remove(&id).is_some() {
            let _ = self.tell(&In::CallEnd { id });
        }
    }

    pub fn in_a_call(&self) -> bool {
        !self.calls.lock().unwrap().is_empty()
    }

    fn take(&self, out: Out) {
        let id = match &out {
            Out::Done(done) => {
                // An idle program has nothing to say.
                if let Some(answer) = self.done.lock().unwrap().take() {
                    let _ = answer.send(done.clone());
                }
                return;
            }
            Out::CallAnswer { id, .. }
            | Out::CallSaid { id, .. }
            | Out::CallMore { id, .. }
            | Out::CallFailed { id, .. } => *id,
            Out::Other => return,
        };
        if let Some(call) = self.calls.lock().unwrap().get(&id) {
            let _ = call.send(out);
        }
    }

    /// Until it ends or nobody needs it.
    async fn pass(
        this: &Weak<Speech>,
        typed: bool,
        mut stdin: ChildStdin,
        stdout: ChildStdout,
        mut lines: mpsc::Receiver<Vec<u8>>,
        stop: &Notify,
    ) {
        let write = async {
            while let Some(line) = lines.recv().await {
                if stdin.write_all(&line).await.is_err() {
                    break;
                }
            }
        };
        let read = async {
            let mut stdout = BufReader::new(stdout);
            loop {
                let mut line = vec![];
                match (&mut stdout).take(LONGEST_LINE).read_until(b'\n', &mut line).await {
                    Ok(_) if line.ends_with(b"\n") => {}
                    _ => return,
                }
                let out = match typed {
                    true => serde_json::from_slice(&line),
                    false => serde_json::from_slice(&line).map(Out::Done),
                };
                let (Ok(out), Some(speech)) = (out, this.upgrade()) else { return };
                speech.take(out);
            }
        };
        tokio::select! {
            () = write => {}
            () = read => {}
            () = stop.notified() => {}
        }
    }
}

impl Daemon {
    /// The first addon of the project with `[dictation]`. A draft has only its provider, so it takes an
    /// installed one, an official one first.
    pub fn speech_release(&self, project: ProjectId) -> Option<Arc<Release>> {
        if self.drafts.lock().unwrap().contains_key(&project) {
            let mut all = self.offered();
            all.retain(|release| release.manifest.dictation.is_some());
            let catalog = self.catalog.lock().unwrap();
            all.sort_by_key(|release| catalog.publisher(release) != Publisher::Official);
            return all.into_iter().next();
        }
        let addons = self.settings(project).ok()?.addons;
        let mut releases = addons.iter().filter_map(|addon| self.release_of(project, addon).ok());
        releases.find(|release| release.manifest.dictation.is_some())
    }

    pub fn speech_command(&self, release: &Release, verb: &str) -> Result<Command> {
        let none = || internal(format!("the addon {:?} has no dictation", release.manifest.id));
        let dictation = release.manifest.dictation.as_ref().ok_or_else(none)?;
        let mut command = self.addon_command(release, &dictation.command, &self.home.0)?;
        command.arg(verb);
        Ok(command)
    }

    /// The program of the agent's project, and if it ran already. `now`: the one of the computer.
    pub fn speech(&self, now: &mut Option<Arc<Speech>>, agent: AgentId) -> Result<(Arc<Speech>, bool)> {
        let none = || Error::new(ErrorCode::NotEnabled, "the project has no addon for dictation now");
        let release = self.speech_release(self.agent(agent)?.agent.project).ok_or_else(none)?;
        let fits = |speech: &&Arc<Speech>| {
            // A call keeps its program, also when another project has another version.
            !speech.ended() && (speech.digest == release.digest || speech.in_a_call())
        };
        if let Some(speech) = now.as_ref().filter(fits) {
            return Ok((speech.clone(), true));
        }
        // First the old one ends, because two models need much memory.
        *now = None;
        let speech = self.start_speech(&release)?;
        *now = Some(speech.clone());
        Ok((speech, false))
    }

    fn start_speech(&self, release: &Release) -> Result<Arc<Speech>> {
        let mut command = tokio::process::Command::from(self.speech_command(release, "run")?);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        let mut child = command.spawn().map_err(|e| Error::new(ErrorCode::SpawnFailed, e))?;
        let group = Group::of(&child)?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(internal("the dictation program has no pipes"));
        };
        let (lines, waiting) = mpsc::channel(MOST_WAITING);
        let (end, ended) = watch::channel(false);
        let stop = Arc::new(Notify::new());
        let speech = Arc::new(Speech {
            addon: release.manifest.id.clone(),
            digest: release.digest.clone(),
            lines,
            done: Mutex::default(),
            calls: Mutex::default(),
            stop: stop.clone(),
            ended,
        });
        let this = Arc::downgrade(&speech);
        let typed = release.manifest.manifest_version >= TAKES_CALLS;
        tokio::spawn(async move {
            Speech::pass(&this, typed, stdin, stdout, waiting, &stop).await;
            // The group ends before the child is let go, while its pid still holds the id of the group.
            drop(group);
            drop(child);
            end.send_replace(true);
            if let Some(speech) = this.upgrade() {
                // Whoever waits for it learns the end.
                speech.done.lock().unwrap().take();
                speech.calls.lock().unwrap().clear();
            }
        });
        Ok(speech)
    }
}
