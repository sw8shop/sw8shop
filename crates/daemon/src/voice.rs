//! A call whose voice comes from the addon with `calls` under `[dictation]`, for an agent whose own addon has
//! no calls, see `sw8_contract::voice`. What the user says is a message in the agent's chat, and the voice
//! gets what the agent writes there. The daemon sees no sound.

use crate::{Daemon, Result, call::LOOK_AGAIN, chat::Chat, internal, read_frame, speech::Speech};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use sw8_contract::voice::{In, Out, Turn};
use sw8_protocol::{
    AgentId, ProjectId,
    client::{CallState, DictationState, Error, ErrorCode},
    frame::{Frame, Kind},
    sound::{Got, Sound},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UdpSocket,
    process::{Child, ChildStdin, Command},
    sync::{Notify, mpsc, oneshot},
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;

/// For the names and terms of the work.
const MOST_SAID: usize = 20;
const RELAY_START: Duration = Duration::from_secs(5);
/// The user waits for the answer meanwhile.
const REST_WAIT: Duration = Duration::from_secs(1);

type Answer = std::result::Result<String, String>;

pub struct Voice {
    id: Uuid,
    speech: Arc<Speech>,
    relay: Mutex<Option<Relay>>,
    answer: Mutex<Option<oneshot::Sender<Answer>>>,
}

/// It ends with its stdin, see `relay`.
struct Relay {
    _stdin: ChildStdin,
    _child: Child,
    file: PathBuf,
    /// Its socket on 127.0.0.1.
    local: SocketAddr,
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.end();
    }
}

impl Voice {
    pub fn addon(&self) -> &str {
        &self.speech.addon
    }

    /// Its connection closes, and its sockets.
    pub fn end(&self) {
        self.speech.end_call(self.id);
        self.relay.lock().unwrap().take();
    }

    /// Whoever waited for an older answer gets none.
    pub async fn dial(
        &self,
        daemon: &Daemon,
        chat: &Chat,
        offer: String,
    ) -> Result<oneshot::Receiver<Answer>> {
        let (relay, addresses) = daemon.start_relay().await?;
        let socket = relay.file.clone();
        let (answers, answer) = oneshot::channel();
        *self.answer.lock().unwrap() = Some(answers);
        *self.relay.lock().unwrap() = Some(relay);
        let start = In::CallStart { id: self.id, offer, socket, addresses, chat: chat.said(MOST_SAID) };
        self.speech.tell(&start).map_err(internal)?;
        Ok(answer)
    }

    pub fn local(&self) -> Option<SocketAddr> {
        self.relay.lock().unwrap().as_ref().map(|relay| relay.local)
    }

    fn tell(&self, line: In) {
        // The program hangs or is gone, and then its end ends the call.
        let _ = self.speech.tell(&line);
    }
}

/// The talk between the voice and the chat.
struct Talk {
    chat: Arc<Chat>,
    voice: Arc<Voice>,
    turn: u64,
    /// The agent has no message of this call yet.
    first: bool,
    /// The last state of this turn that the voice knows.
    state: Option<Turn>,
    /// How much of each text of the agent the voice has or does not need, and the turn in which it began: the
    /// agent can write on at an old answer after the user's next message.
    passed: HashMap<String, (usize, u64)>,
    /// The tools used before this turn.
    tools: HashSet<String>,
    /// `Chat::turns` before this turn.
    before: (u64, u64),
    questions: Vec<String>,
    looked: Option<Instant>,
    /// The message of this turn, as the CLI got it, and what stood before the user's own words.
    last: Option<(String, String)>,
    /// For the first message, and again when that one was withdrawn.
    spoken: Option<String>,
    written: Option<String>,
}

impl Talk {
    fn new(chat: Arc<Chat>, voice: Arc<Voice>) -> Talk {
        let passed = chat.items(|items| {
            let texts = items.filter(|item| item.kind == "agent");
            texts.map(|item| (item.id.clone(), (item.text.len(), 0))).collect()
        });
        Talk {
            chat,
            voice,
            turn: 0,
            first: true,
            state: None,
            passed,
            tools: HashSet::new(),
            before: (0, 0),
            questions: vec![],
            looked: None,
            last: None,
            spoken: None,
            written: None,
        }
    }

    fn tools(&self) -> HashSet<String> {
        self.chat.items(|items| items.filter(|i| i.kind == "tool").map(|i| i.id.clone()).collect())
    }

    fn turned(&mut self, state: Turn, error: Option<String>) {
        if self.state != Some(state) {
            self.state = Some(state);
            self.voice.tell(In::CallTurn { id: self.voice.id, turn: self.turn, state, error });
        }
    }

    fn say(&mut self, text: &str, note: Option<String>) {
        // What the agent wrote until now belongs to the last turn.
        self.pass_text();
        let first = self.spoken.clone().filter(|_| std::mem::take(&mut self.first));
        let note: Vec<String> = first.into_iter().chain(note).collect();
        let note = note.join("\n");
        self.turn += 1;
        self.state = None;
        self.tools = self.tools();
        self.before = self.chat.turns();
        // The turn that runs takes the message.
        self.before.1 -= u64::from(self.works());
        match self.chat.speak(text, &note) {
            Ok((id, whole)) => self.last = Some((id, whole)),
            Err(e) => self.turned(Turn::Failed, Some(e.message)),
        }
    }

    /// The user went on after a pause.
    async fn say_more(&mut self, text: &str, both: &str, note: Option<String>) {
        let used_a_tool = self.tools().difference(&self.tools).next().is_some();
        let mut all = false;
        if self.works()
            && !used_a_tool
            && let Some((_, whole)) = self.last.clone()
        {
            // Without a confirmed stop nobody knows if the CLI has the first part, so only the new one goes.
            for withdrawn in self.chat.interrupt(false).await.unwrap_or_default() {
                if withdrawn.text == whole {
                    all = true;
                } else if let Err(e) = self.chat.send_again(withdrawn) {
                    // Of somebody else.
                    eprintln!("a message that a call withdrew did not go out again: {}", e.message);
                }
            }
            self.turned(Turn::Stopped, None);
            // The state can come after the confirmed stop. The end of this turn would look like that of the
            // next.
            let end = Instant::now() + REST_WAIT;
            while self.works() && Instant::now() < end {
                sleep(Duration::from_millis(10)).await;
            }
        }
        if all && self.turn == 1 {
            self.first = true;
        }
        self.say(if all { both } else { text }, note);
    }

    fn pass_text(&mut self) {
        let (passed, mut new) = (&mut self.passed, BTreeMap::<u64, String>::new());
        self.chat.items(|items| {
            for item in items.filter(|item| item.kind == "agent") {
                let known = passed.get(&item.id).copied();
                let (length, turn) = known.unwrap_or((0, self.turn));
                let more = item.text.get(length..).unwrap_or_default();
                if more.is_empty() {
                    continue;
                }
                let new = new.entry(turn).or_default();
                if known.is_none() {
                    // A text of its own, not the rest of the last sentence.
                    new.push_str("\n\n");
                }
                new.push_str(more);
                passed.insert(item.id.clone(), (item.text.len(), turn));
            }
        });
        for (turn, text) in new {
            self.voice.tell(In::CallText { id: self.voice.id, turn, text });
        }
    }

    fn pass_state(&mut self) {
        if let Some((id, _)) = &self.last {
            let refused = self.chat.items(|items| {
                let mut found = items.filter(|item| item.id == *id && item.kind == "notice");
                found.next().map(|item| item.text.clone())
            });
            if refused.is_some() {
                self.last = None;
                return self.turned(Turn::Failed, refused);
            }
        }
        match self.chat.state().as_deref() {
            None => {}
            // A short turn can be over before we look.
            Some("idle") if self.state == Some(Turn::Working) || (self.state.is_none() && self.began()) => {
                let stopped = self.chat.turns().0 > self.before.0;
                self.turned(if stopped { Turn::Stopped } else { Turn::Done }, None);
            }
            Some("idle") => {}
            // Also a message of somebody else.
            Some(_) => self.turned(Turn::Working, None),
        }
    }

    fn works(&self) -> bool {
        self.chat.state().is_some_and(|state| state != "idle")
    }

    fn began(&self) -> bool {
        self.turn > 0 && self.chat.turns().1 > self.before.1
    }

    fn pass_questions(&mut self, open: Vec<String>) {
        let id = self.voice.id;
        for question in open.iter().filter(|q| !self.questions.contains(q)) {
            self.voice.tell(In::CallWaits { id, question: question.clone() });
        }
        for question in self.questions.iter().filter(|q| !open.contains(q)) {
            self.voice.tell(In::CallAnswered { id, question: question.clone() });
        }
        self.questions = open;
    }
}

impl Daemon {
    /// The addon that gives the agents of a project a voice, and its sentence about the sound. The last known
    /// state says if its page has to get something first, see `voice_missing`.
    pub fn voice_of(&self, project: ProjectId) -> Option<(String, Option<String>)> {
        let release = self.speech_release(project)?;
        let calls = release.manifest.dictation.as_ref()?.calls.clone()?;
        let missing = self.voice_missing(&release.digest).then(|| release.manifest.id.clone());
        Some((calls, missing))
    }

    pub async fn voice(
        self: &Arc<Self>,
        agent: AgentId,
        id: Uuid,
    ) -> Result<(Arc<Voice>, mpsc::UnboundedReceiver<Out>)> {
        let state = self.dictation(self.agent(agent)?.agent.project, false).await;
        let calls = state.as_ref().and_then(|state| state.calls.as_ref());
        if let Some(calls) = calls.filter(|calls| calls.state != DictationState::Ready) {
            return Err(Error::new(ErrorCode::NotReady, format!("calls are not ready: {}", calls.text)));
        }
        let (speech, outs) = {
            let mut now = self.messages.speech.lock().await;
            let (speech, _) = self.speech(&mut now, agent)?;
            let outs = speech.add_call(id);
            (speech, outs)
        };
        // Who works on the recordings also ends the program after its last use.
        self.queue_recording(agent, None);
        Ok((Arc::new(Voice { id, speech, relay: Mutex::default(), answer: Mutex::default() }), outs))
    }

    async fn start_relay(&self) -> Result<(Relay, Vec<SocketAddr>)> {
        // Short, because a socket's path has a limit.
        let name = format!("{}.call", &Uuid::new_v4().simple().to_string()[..8]);
        let file = self.home.0.join("run").join(name);
        let mut command = std::process::Command::new(std::env::current_exe().map_err(internal)?);
        command.args(["daemon", "relay"]).arg(&file).env("SW8SHOP_HOME", &self.home.0).current_dir("/");
        sw8_platform::no_window(&mut command);
        let mut command = Command::from(command);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true);
        let mut child = command.spawn().map_err(|e| Error::new(ErrorCode::SpawnFailed, e))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(internal("the relay has no pipes"));
        };
        let mut line = String::new();
        let mut stdout = BufReader::new(stdout);
        let read = timeout(RELAY_START, stdout.read_line(&mut line)).await;
        read.map_err(|_| internal("the relay of the call did not start in time"))?.map_err(internal)?;
        let failed = |_| internal("the relay of the call did not start, see the daemon's log");
        let addresses: Vec<SocketAddr> = serde_json::from_str(&line).map_err(failed)?;
        let local = *addresses.first().ok_or_else(|| internal("the relay has no address"))?;
        Ok((Relay { _stdin: stdin, _child: child, file, local }, addresses))
    }

    /// Until the call is over.
    pub async fn talk(
        self: Arc<Self>,
        agent: AgentId,
        chat: Arc<Chat>,
        voice: Arc<Voice>,
        mut outs: mpsc::UnboundedReceiver<Out>,
    ) {
        let mut changes = chat.changes();
        let mut talk = Talk::new(chat.clone(), voice.clone());
        let on = || chat.call(voice.id).is_some_and(|call| call.state == CallState::On);
        while on() {
            let out = tokio::select! {
                out = outs.recv() => match out {
                    Some(out) => Some(out),
                    None => {
                        chat.close_call(voice.id, Some("The voice stopped.".into()), false);
                        break;
                    }
                },
                _ = changes.changed() => None,
                () = sleep(LOOK_AGAIN) => None,
            };
            match out {
                Some(Out::CallAnswer { answer, problem, spoken, written, .. }) => {
                    // Not again after a new connection of the same call.
                    if talk.turn == 0 {
                        (talk.spoken, talk.written) = (spoken, written);
                    }
                    if let Some(waits) = voice.answer.lock().unwrap().take() {
                        let no_reason = || "the addon gave no answer to the call".into();
                        let _ = waits.send(answer.ok_or_else(|| problem.unwrap_or_else(no_reason)));
                    }
                }
                Some(Out::CallSaid { text, note, .. }) => talk.say(&text, note),
                Some(Out::CallMore { text, both, note, .. }) => talk.say_more(&text, &both, note).await,
                Some(Out::CallFailed { reason, .. }) => chat.close_call(voice.id, Some(reason), false),
                Some(Out::Done(_) | Out::Other) | None => {}
            }
            talk.pass_text();
            talk.pass_state();
            if talk.looked.is_none_or(|at| at.elapsed() >= LOOK_AGAIN) {
                talk.looked = Some(Instant::now());
                let open = self.agent_now(agent).map(|agent| agent.questions).unwrap_or_default();
                talk.pass_questions(open.into_iter().map(|question| question.id).collect());
            }
        }
        voice.end();
        if talk.turn > 0 {
            chat.before_next(talk.written);
        }
    }
}

/// See `Request::CallSound`. Until the client goes, or `goes_on` says no.
pub async fn carry(
    stream: &mut sw8_platform::Stream,
    relay: SocketAddr,
    goes_on: impl Fn() -> bool,
) -> io::Result<()> {
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    udp.connect(relay).await?;
    let (mut reader, mut writer) = stream.split();
    let (sound, new) = (Mutex::new(Sound::default()), Notify::new());
    // How many packets came, until the client knows it.
    let came = Mutex::new((0, false));
    let read = async {
        while let Some(frame) = read_frame(&mut reader).await? {
            match frame.kind {
                Kind::Bytes if frame.payload.is_empty() => continue,
                Kind::Bytes => {
                    // A lost packet is no error of the connection.
                    let _ = udp.send(&frame.payload).await;
                    let mut came = came.lock().unwrap();
                    *came = (came.0 + 1, true);
                }
                _ => match frame.parse::<Got>() {
                    Ok(got) => sound.lock().unwrap().got(got, std::time::Instant::now()),
                    // A newer client can say more.
                    Err(_) => continue,
                },
            }
            new.notify_one();
        }
        Ok(())
    };
    let receive = async {
        let mut packet = vec![0; 1 << 16];
        loop {
            match udp.recv(&mut packet).await {
                Ok(length) => sound.lock().unwrap().push(packet[..length].to_vec()),
                Err(_) => sleep(Duration::from_millis(1)).await,
            }
            new.notify_one();
        }
    };
    let write = async {
        loop {
            let got = {
                let mut came = came.lock().unwrap();
                std::mem::take(&mut came.1).then_some(Got { packets: came.0 })
            };
            if let Some(got) = got {
                writer.write_all(&Frame::json(&got).encode()).await?;
            }
            let packet = sound.lock().unwrap().next(std::time::Instant::now());
            match packet {
                Some(payload) => writer.write_all(&Frame { kind: Kind::Bytes, payload }.encode()).await?,
                None if got.is_none() => new.notified().await,
                None => {}
            }
        }
    };
    let over = async {
        while goes_on() {
            sleep(LOOK_AGAIN).await;
        }
    };
    tokio::select! {
        r = read => r,
        r = write => r,
        () = receive => Ok(()),
        () = over => Ok(()),
    }
}
