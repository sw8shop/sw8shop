//! The core of the iOS app. It runs the client of `sw8-client` with the page of the desktop window,
//! over the SSH links of the phone (`link.rs`), and lets the phone in on a computer. Swift shows the page and
//! the panels in WKWebViews and calls the C functions at the end. Their `core` comes from `sw8_start`, and
//! their strings are UTF-8 with a NUL at the end and live during the call.
//!
//! SSH proves both sides: the phone has its own key, and the user confirms the host key of each computer
//! when it is added. A computer that is away has no effect on the others. Each one connects again by itself.

mod link;

use link::{Phone, Retries, pin, target};
use russh::{
    ChannelMsg, MethodKind,
    client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse},
    keys::{
        PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate,
        ssh_key::private::Ed25519Keypair,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_void},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use sw8_client::{
    Area, Client, Command, Done, Event, Found, OtherAddress, PanelId, Part, Platform, Proxy, Surface,
    SystemCall, SystemNotice, Told,
};
use sw8_protocol::{
    Home,
    client::Device,
    frame::{self, Frame},
    peer::over_ssh,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};
use uuid::Uuid;

/// A computer that takes the connection and then stays silent would hold it forever.
const ANSWER: Duration = Duration::from_secs(10);

struct Check {
    pinned: Option<PublicKey>,
    seen: Arc<Mutex<Option<PublicKey>>>,
}

impl client::Handler for Check {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else { return Ok(false) };
        *self.seen.lock().unwrap() = Some(key.clone());
        Ok(self.pinned.as_ref().is_none_or(|pinned| pinned.key_data() == key.key_data()))
    }
}

async fn read(r: &mut (impl AsyncRead + Unpin)) -> Result<Frame, String> {
    let closed = |_| "The connection closed.".to_string();
    let mut header = [0; frame::HEADER];
    r.read_exact(&mut header).await.map_err(closed)?;
    let (kind, len) = frame::parse_header(header).map_err(|e| e.to_string())?;
    let mut payload = vec![0; len];
    r.read_exact(&mut payload).await.map_err(closed)?;
    Ok(Frame { kind, payload })
}

async fn write(w: &mut (impl AsyncWrite + Unpin), frame: &Frame) -> Result<(), String> {
    w.write_all(&frame.encode()).await.map_err(|_| "The connection closed.".to_string())
}

const KEY_CHANGED: &str =
    "The host key of this computer changed. Forget it and add it again only if you trust the change.";

/// Connects without logging in. Gives the host key that the computer showed.
async fn handshake(
    host: &str,
    port: u16,
    pinned: Option<PublicKey>,
) -> Result<(Handle<Check>, Option<PublicKey>), Missed> {
    let seen = Arc::new(Mutex::new(None));
    // When the phone changes its network, the old connection gets no error. Without keepalives it
    // would stay open, and the computer would not connect again.
    let config = client::Config {
        keepalive_interval: Some(Duration::from_secs(5)),
        keepalive_max: 2,
        // The sound of a call is many small packets.
        nodelay: true,
        ..Default::default()
    };
    let check = Check { pinned, seen: seen.clone() };
    let connecting = client::connect(Arc::new(config), (host, port), check);
    let handle = match timeout(ANSWER, connecting).await {
        Err(_) => return Err(Missed::Silent("The computer did not answer in time.".into())),
        Ok(Err(russh::Error::IO(e))) if e.kind() == ErrorKind::ConnectionRefused => {
            return Err(Missed::Other("This computer takes no SSH. On a Mac, turn on System Settings > General > Sharing > \
                        Remote Login. On Windows, add OpenSSH Server in Settings > System > Optional features, then set \
                        the service OpenSSH SSH Server to Automatic in Services and start it."
                .into()));
        }
        Ok(Err(russh::Error::UnknownKey)) => return Err(Missed::WrongKey),
        Ok(Err(russh::Error::IO(e))) => return Err(Missed::Silent(e.to_string())),
        Ok(Err(e)) => return Err(Missed::Other(e.to_string())),
        Ok(Ok(handle)) => handle,
    };
    let shown = seen.lock().unwrap().take();
    Ok((handle, shown))
}

/// Why there is no session with a computer.
enum Missed {
    /// No such name, no route or no answer.
    Silent(String),
    WrongKey,
    Other(String),
}

/// Why pairing failed.
enum Unpaired {
    /// The user has not confirmed this host key yet.
    Unconfirmed(Box<PublicKey>),
    /// The computer does not know the phone's key, and takes a password.
    Password,
    /// It takes no password either, so its user must run `allow` there.
    Command,
    Failed(String),
}

impl From<Missed> for Unpaired {
    fn from(missed: Missed) -> Self {
        Unpaired::Failed(match missed {
            Missed::Silent(why) | Missed::Other(why) => why,
            Missed::WrongKey => KEY_CHANGED.into(),
        })
    }
}

impl From<String> for Unpaired {
    fn from(why: String) -> Self {
        Unpaired::Failed(why)
    }
}

/// What sw8shop on a computer runs to let this phone in. The name marks its line in `authorized_keys`.
fn allow(key: &PublicKey) -> String {
    format!("peer allow iPhone {}", key.to_openssh().expect("an ed25519 key encodes"))
}

/// Lets this phone in on a computer and gives its host key to pin. With the phone's key, if `allow` ran
/// there before, else once with the password: then `allow` runs there. The password is not kept. An empty one
/// only finds out if the computer takes one.
async fn pair(
    host: &str,
    port: u16,
    user: &str,
    password: &str,
    confirmed: Option<PublicKey>,
    key: &Arc<PrivateKey>,
) -> Result<PublicKey, Unpaired> {
    let (mut handle, shown) = handshake(host, port, confirmed.clone()).await?;
    // Bonjour and DNS can name another computer, which would get the password.
    let Some(host_key) = confirmed else {
        return Err(Unpaired::Unconfirmed(Box::new(
            shown.ok_or("The computer showed no host key.".to_string())?,
        )));
    };
    let login = PrivateKeyWithHashAlg::new(key.clone(), None);
    let methods = match handle.authenticate_publickey(user, login).await.map_err(|e| e.to_string())? {
        AuthResult::Success => return Ok(host_key),
        // russh gives no methods when the connection closed.
        AuthResult::Failure { remaining_methods, .. } if remaining_methods.is_empty() => {
            return Err(Unpaired::Failed("The connection to the computer closed.".into()));
        }
        AuthResult::Failure { remaining_methods, .. } => remaining_methods,
    };
    let by_password = methods.contains(&MethodKind::Password);
    // With PAM, OpenSSH can ask for the password through keyboard-interactive only.
    let by_keyboard = methods.contains(&MethodKind::KeyboardInteractive);
    if password.is_empty() {
        let takes = by_password || by_keyboard && asks(&mut handle, user).await.map_err(|e| e.to_string())?;
        return Err(if takes { Unpaired::Password } else { Unpaired::Command });
    }
    if !by_password && !by_keyboard {
        return Err(Unpaired::Command);
    }
    let mut inside = by_password
        && handle.authenticate_password(user, password).await.map_err(|e| e.to_string())?.success();
    if !inside && by_keyboard {
        match keyboard(&mut handle, user, password).await.map_err(|e| e.to_string())? {
            Some(good) => inside = good,
            None if by_password => {}
            None => return Err(Unpaired::Command),
        }
    }
    if !inside {
        return Err(Unpaired::Failed("Wrong user name or password.".into()));
    }
    let mut channel = handle.channel_open_session().await.map_err(|e| e.to_string())?;
    channel.exec(true, over_ssh(&allow(key.public_key()))).await.map_err(|e| e.to_string())?;
    let (mut status, mut said) = (None, Vec::new());
    let ended = timeout(ANSWER, async {
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::ExtendedData { data, .. } => said.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                _ => {}
            }
        }
    });
    ended.await.map_err(|_| "sw8shop on the computer did not answer in time.".to_string())?;
    match status {
        Some(0) => {}
        Some(127) => {
            return Err(Unpaired::Failed(format!("sw8shop is not installed for {user} on this computer.")));
        }
        _ => {
            let said = String::from_utf8_lossy(&said).trim().to_string();
            return Err(Unpaired::Failed(if said.is_empty() {
                "sw8shop there did not let this phone in.".into()
            } else {
                said
            }));
        }
    }
    // sshd there can read its keys from another file than the one `allow` wrote.
    let (mut again, _) = handshake(host, port, Some(host_key.clone())).await?;
    let login = PrivateKeyWithHashAlg::new(key.clone(), None);
    if again.authenticate_publickey(user, login).await.map_err(|e| e.to_string())?.success() {
        Ok(host_key)
    } else {
        Err(Unpaired::Failed(format!(
            "sw8shop let this phone in for {user}, but ssh there does not take its key."
        )))
    }
}

/// The server has a question. The one of Windows offers this way also when it takes no passwords, and asks nothing.
async fn asks(handle: &mut Handle<Check>, user: &str) -> Result<bool, russh::Error> {
    let reply = handle.authenticate_keyboard_interactive_start(user, None).await?;
    Ok(matches!(reply, KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } if !prompts.is_empty()))
}

/// Answers each question of the server with the password. `None`: it asked none, see `asks`.
async fn keyboard(
    handle: &mut Handle<Check>,
    user: &str,
    password: &str,
) -> Result<Option<bool>, russh::Error> {
    let mut reply = handle.authenticate_keyboard_interactive_start(user, None).await?;
    let mut asked = false;
    // A server may ask without end. Three rounds hold a password question and an empty last one.
    for _ in 0..3 {
        let KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } = reply else { break };
        asked |= !prompts.is_empty();
        let answers = prompts.iter().map(|_| password.to_string()).collect();
        reply = handle.authenticate_keyboard_interactive_respond(answers).await?;
    }
    let inside = matches!(reply, KeyboardInteractiveAuthResponse::Success);
    Ok((asked || inside).then_some(inside))
}

/// A Swift callback and its context. Swift keeps the context alive as long as the core.
#[derive(Clone, Copy)]
struct Sink {
    call: extern "C" fn(*mut c_void, *const u8, usize),
    context: *mut c_void,
}

// Swift runs the callback on any thread.
unsafe impl Send for Sink {}
unsafe impl Sync for Sink {}

/// The scripts whose result Swift gives back with `sw8_done`, by their number.
#[derive(Default)]
struct Waiting {
    last: u64,
    done: HashMap<u64, Done>,
}

/// The views of the page in Swift. Each call is one JSON message to the sink.
struct Views {
    sink: Sink,
    waiting: Arc<Mutex<Waiting>>,
    /// The `main.js` of each open panel, for `sw8_panel_file`.
    sources: Arc<Mutex<HashMap<PanelId, Vec<u8>>>>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "do")]
enum ToSwift<'a> {
    /// `panel`: `None` for the host page. `done`: give the result back with `sw8_done`.
    Script {
        panel: Option<PanelId>,
        script: &'a str,
        done: Option<u64>,
    },
    PanelOpen {
        panel: PanelId,
        area: Option<Place>,
    },
    PanelPlace {
        panel: PanelId,
        area: Option<Place>,
    },
    PanelClose {
        panel: PanelId,
    },
    OpenLink {
        url: &'a str,
    },
    AddComputer {
        #[serde(flatten)]
        other: Option<OtherAddress>,
    },
    Privacy,
    /// For the open sheet that adds a computer.
    Devices {
        devices: &'a [Device],
        found: Found,
    },
    /// The answer is `sw8_notices_allowed`.
    AllowNotices,
    /// `image`: a file that Swift may move. A tap gives `id` to `sw8_notice_opened`.
    Notify {
        id: u64,
        title: &'a str,
        text: &'a str,
        image: Option<&'a Path>,
    },
    /// The answers are `sw8_call`, first an offer. iOS shows `name`, also in Recents, and a tap
    /// there brings `handle` back in `sw8_call_again`.
    CallStart {
        id: Uuid,
        handle: String,
        name: &'a str,
    },
    CallOffer {
        id: Uuid,
    },
    CallAnswer {
        id: Uuid,
        answer: &'a str,
    },
    CallMute {
        id: Uuid,
        on: bool,
    },
    CallHold {
        id: Uuid,
        on: bool,
    },
    CallOutput,
    Save {
        path: &'a Path,
        done: u64,
    },
    CallEnd {
        id: Uuid,
        reason: Option<&'a str>,
    },
}

#[derive(Serialize)]
struct Place {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl From<Area> for Place {
    fn from(a: Area) -> Place {
        Place { x: a.x, y: a.y, width: a.width, height: a.height }
    }
}

impl Views {
    fn send(&self, message: &ToSwift) {
        let json = serde_json::to_vec(message).expect("messages serialize");
        (self.sink.call)(self.sink.context, json.as_ptr(), json.len());
    }

    /// Keeps `done` until Swift answers the message with this number.
    fn wait(&self, done: Done) -> u64 {
        let mut waiting = self.waiting.lock().unwrap();
        waiting.last += 1;
        let id = waiting.last;
        waiting.done.insert(id, done);
        id
    }

    fn script(&self, panel: Option<PanelId>, script: &str, done: Option<Done>) {
        let done = done.map(|done| self.wait(done));
        self.send(&ToSwift::Script { panel, script, done });
    }
}

impl Surface for Views {
    fn host(&self, script: &str, done: Option<Done>) -> anyhow::Result<()> {
        self.script(None, script, done);
        Ok(())
    }

    fn panel_open(&self, panel: PanelId, source: Vec<u8>, area: Option<Area>) -> anyhow::Result<()> {
        self.sources.lock().unwrap().insert(panel, source);
        self.send(&ToSwift::PanelOpen { panel, area: area.map(Place::from) });
        Ok(())
    }

    fn panel_script(&self, panel: PanelId, script: &str, done: Option<Done>) -> anyhow::Result<()> {
        self.script(Some(panel), script, done);
        Ok(())
    }

    fn panel_place(&self, panel: PanelId, area: Option<Area>) -> anyhow::Result<()> {
        self.send(&ToSwift::PanelPlace { panel, area: area.map(Place::from) });
        Ok(())
    }

    fn panel_close(&self, panel: PanelId) {
        self.sources.lock().unwrap().remove(&panel);
        self.send(&ToSwift::PanelClose { panel });
    }

    /// The phone has no files of a computer: the user types paths.
    fn pick(&self, _: bool, _: Box<dyn Fn(Vec<PathBuf>) + Send>) -> anyhow::Result<()> {
        Ok(())
    }

    fn saves(&self) -> bool {
        true
    }

    fn save(&self, path: PathBuf, done: Box<dyn FnOnce() + Send>) {
        let done = Mutex::new(Some(done));
        let done = self.wait(Box::new(move |_| {
            if let Some(done) = done.lock().unwrap().take() {
                done();
            }
        }));
        self.send(&ToSwift::Save { path: &path, done });
    }

    /// iOS ends the app by itself.
    fn hide(&self) {}

    fn open_link(&self, url: &str) -> anyhow::Result<()> {
        self.send(&ToSwift::OpenLink { url });
        Ok(())
    }

    fn add_computer(&self, other: Option<OtherAddress>) {
        self.send(&ToSwift::AddComputer { other });
    }

    fn privacy(&self) {
        self.send(&ToSwift::Privacy);
    }

    fn devices(&self, devices: Vec<Device>, found: Found) {
        self.send(&ToSwift::Devices { devices: &devices, found });
    }

    fn allow_notices(&self) {
        self.send(&ToSwift::AllowNotices);
    }

    fn notify(&self, SystemNotice { id, title, text, image }: SystemNotice) -> anyhow::Result<()> {
        self.send(&ToSwift::Notify { id, title: &title, text: &text, image: image.as_deref() });
        Ok(())
    }

    fn calls(&self) -> bool {
        true
    }

    fn call_start(&self, SystemCall { id, computer, agent, name }: SystemCall) {
        let computer = computer.unwrap_or_default();
        self.send(&ToSwift::CallStart { id, handle: format!("{computer}/{agent}"), name: &name });
    }

    fn call_offer(&self, id: Uuid) {
        self.send(&ToSwift::CallOffer { id });
    }

    fn call_answer(&self, id: Uuid, answer: &str) {
        self.send(&ToSwift::CallAnswer { id, answer });
    }

    fn call_mute(&self, id: Uuid, on: bool) {
        self.send(&ToSwift::CallMute { id, on });
    }

    fn call_hold(&self, id: Uuid, on: bool) {
        self.send(&ToSwift::CallHold { id, on });
    }

    fn call_output(&self, _: Uuid) {
        self.send(&ToSwift::CallOutput);
    }

    fn call_end(&self, id: Uuid, reason: Option<&str>) {
        self.send(&ToSwift::CallEnd { id, reason });
    }
}

/// What the loop of the client gets.
enum In {
    Event(Box<Event>),
    Focus(bool),
}

pub struct Core {
    runtime: tokio::runtime::Runtime,
    key: Arc<PrivateKey>,
    dir: PathBuf,
    events: mpsc::Sender<In>,
    waiting: Arc<Mutex<Waiting>>,
    sources: Arc<Mutex<HashMap<PanelId, Vec<u8>>>>,
    retries: Retries,
}

/// Lets this phone in on a computer. Without `host_key` it only answers with `{"host_key": "...",
/// "fingerprint": "..."}`: the user confirms that fingerprint, and the next call gives that `host_key`.
/// Then it answers with `{"target": "..."}` and the page connects it, or with `{"error": "..."}`. When the
/// phone's key does not open the computer yet, it asks for more: `{"needs": "password"}`, or
/// `{"needs": "command"}` for what `sw8_allow` gives.
#[derive(Deserialize)]
struct Pair {
    host: String,
    port: u16,
    user: String,
    password: String,
    host_key: Option<String>,
}

impl Core {
    fn send(&self, event: Event) {
        let _ = self.events.send(In::Event(Box::new(event)));
    }

    fn pair(&self, Pair { host, port, user, password, host_key }: Pair) -> serde_json::Value {
        let (host, user) = (host.trim().to_string(), user.trim().to_string());
        let paired = match host_key.as_deref().map(PublicKey::from_openssh).transpose() {
            // Without them there is nothing to connect to.
            _ if host.is_empty() || user.is_empty() => {
                Err(Unpaired::Failed("A computer needs a host and a user.".into()))
            }
            Err(e) => Err(Unpaired::Failed(e.to_string())),
            Ok(confirmed) => self.runtime.block_on(pair(&host, port, &user, &password, confirmed, &self.key)),
        };
        match paired {
            Err(Unpaired::Unconfirmed(shown)) => json!({
                "host_key": shown.to_openssh().expect("a host key encodes"),
                "fingerprint": shown.fingerprint(Default::default()).to_string(),
            }),
            Err(Unpaired::Password) => json!({ "needs": "password" }),
            Err(Unpaired::Command) => json!({ "needs": "command" }),
            Err(Unpaired::Failed(why)) => json!({ "error": why }),
            Ok(host_key) => {
                let target = target(&user, &host, port);
                match pin(&self.dir, &target, &host_key) {
                    Ok(()) => {
                        self.send(Event::Host(Command::Connect { computer: None, target: target.clone() }));
                        json!({ "target": target })
                    }
                    Err(why) => json!({ "error": why }),
                }
            }
        }
    }
}

fn text(s: *const c_char) -> String {
    if s.is_null() {
        return String::new();
    }
    // SAFETY: Swift keeps to what the top of this file says.
    unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
}

fn key(seed: [u8; 32]) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&seed))
}

/// Starts the core. `dir` keeps the computers. `seed` is the 32 bytes of the phone's Ed25519 key. `views`
/// gets one JSON message for the views at each call, on any thread.
///
/// # Safety
/// `seed` points to 32 bytes. `context` stays valid as long as the core.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sw8_start(
    dir: *const c_char,
    seed: *const u8,
    views: extern "C" fn(*mut c_void, *const u8, usize),
    context: *mut c_void,
) -> *mut Core {
    // SAFETY: see above.
    let seed: [u8; 32] = unsafe { std::slice::from_raw_parts(seed, 32) }.try_into().expect("32 bytes");
    let key = Arc::new(key(seed));
    let dir = PathBuf::from(text(dir));
    // A download that iOS ended with the app: nobody else removes it, and it can fill the phone.
    for left in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        if left.file_name().to_string_lossy().starts_with("sw8-download-") {
            let _ = std::fs::remove_dir_all(left.path());
        }
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    let (events, received) = mpsc::channel();
    let core = Core {
        key: key.clone(),
        dir: dir.clone(),
        events: events.clone(),
        waiting: Arc::default(),
        sources: Arc::default(),
        retries: Retries::default(),
        runtime,
    };
    let surface = Views {
        sink: Sink { call: views, context },
        waiting: core.waiting.clone(),
        sources: core.sources.clone(),
    };
    let public = key.public_key().to_openssh().expect("an ed25519 key encodes");
    let dial = Phone {
        runtime: core.runtime.handle().clone(),
        key,
        dir: dir.clone(),
        retries: core.retries.clone(),
    };
    let proxy = Proxy::new(move |event| events.send(In::Event(Box::new(event))).is_ok());
    thread::Builder::new()
        .name("client".into())
        .spawn(move || {
            // The phone adds computers with its own sheet.
            let platform = Platform {
                home: Home(dir),
                cli: None,
                adds_computers: true,
                key: public.strip_prefix("ssh-ed25519 ").map(str::to_owned),
                surface: Box::new(surface),
                dial: Box::new(dial),
                proxy,
            };
            let mut client = Client::new(platform);
            for message in received {
                match message {
                    In::Event(event) => {
                        if let Err(e) = client.handle(*event) {
                            eprintln!("sw8-mobile: {e:#}");
                        }
                    }
                    In::Focus(has) => client.focus(has),
                }
            }
        })
        .expect("a thread");
    Box::into_raw(Box::new(core))
}

/// A message of the host page, as it gave it to `window.ipc.postMessage`.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_host(core: &Core, json: *const c_char) {
    match serde_json::from_str(&text(json)) {
        Ok(command) => core.send(Event::Host(command)),
        Err(e) => eprintln!("host page: {e}"),
    }
}

/// A message of a panel, as it gave it to `window.ipc.postMessage`.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_panel(core: &Core, panel: u64, json: *const c_char) {
    core.send(Event::PanelMessage { panel, body: text(json) });
}

/// The result of a script that asked for it, as JSON.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_done(core: &Core, done: u64, json: *const c_char) {
    let done = core.waiting.lock().unwrap().done.remove(&done);
    if let Some(done) = done {
        done(text(json));
    }
}

/// iOS shows the notices of the app, or the user refused them.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_notices_allowed(core: &Core, allowed: bool) {
    core.send(Event::NoticesAllowed(allowed));
}

/// The user tapped a notice.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_notice_opened(core: &Core, id: u64) {
    core.send(Event::NoticeOpened(id));
}

/// What Swift says about the call with this id: a `Told` as JSON.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_call(core: &Core, id: *const c_char, told: *const c_char) {
    if let (Ok(id), Ok(told)) = (text(id).parse(), serde_json::from_str::<Told>(&text(told))) {
        core.send(Event::Call { id, told });
    }
}

/// The user calls again from Recents, and iOS shows the call `id` already. Gives false for a handle that is
/// not ours.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_call_again(core: &Core, id: *const c_char, handle: *const c_char) -> bool {
    let handle = text(handle);
    let Some((computer, agent)) = handle.split_once('/') else { return false };
    let (Ok(id), Ok(computer), Ok(agent)) = (text(id).parse(), computer.parse(), agent.parse()) else {
        return false;
    };
    core.send(Event::CallAgain { id, computer: Some(computer), agent });
    true
}

/// The app is in front, or not any more. In front, each computer that is down connects now.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_focus(core: &Core, has: bool) {
    if has {
        core.retries.all();
    }
    let _ = core.events.send(In::Focus(has));
}

/// The phone has another network now, so a computer that was out of reach can be there.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_network(core: &Core) {
    core.retries.all();
}

/// A file of a panel at `addon://panel/`: its type, a NUL and its bytes, in `len` bytes. `NULL` for no such
/// file. Free it with `sw8_free_bytes`.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_panel_file(core: &Core, panel: u64, path: *const c_char, len: &mut usize) -> *mut u8 {
    let sources = core.sources.lock().unwrap();
    let Some(source) = sources.get(&panel) else { return std::ptr::null_mut() };
    let Some((mime, bytes)) = sw8_client::panel_file(&text(path), source) else {
        return std::ptr::null_mut();
    };
    let file = [mime.as_bytes(), &[0], bytes].concat().into_boxed_slice();
    *len = file.len();
    Box::into_raw(file).cast()
}

/// A file of a project for a panel, at a path of `addon://panel/` that starts with `/part/`. `range` is the
/// Range header, or `NULL`. `done` gets `part`, then `{"status": 200, "headers": {...}}` and the bytes, once
/// and on any thread. A panel that closes first gets no answer.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_panel_part(
    core: &Core,
    panel: u64,
    path: *const c_char,
    range: *const c_char,
    part: u64,
    done: extern "C" fn(u64, *const u8, usize, *const u8, usize),
) {
    let range = (!range.is_null()).then(|| text(range));
    let done = Box::new(move |Part { status, headers, body }: Part| {
        let headers: HashMap<_, _> = headers.into_iter().collect();
        let head = json!({ "status": status, "headers": headers }).to_string();
        done(part, head.as_ptr(), head.len(), body.as_ptr(), body.len());
    });
    core.send(Event::PanelPart { panel, path: text(path), range, done });
}

/// The content policy of each file of a panel: it loads nothing from the network.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_panel_policy() -> *const c_char {
    static POLICY: std::sync::LazyLock<CString> =
        std::sync::LazyLock::new(|| CString::new(sw8_client::PANEL_POLICY).expect("no NUL"));
    POLICY.as_ptr()
}

/// # Safety
/// `bytes` and `len` come from `sw8_panel_file`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sw8_free_bytes(bytes: *mut u8, len: usize) {
    // SAFETY: see above.
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(bytes, len)) });
}

/// The page of the window, for the host WKWebView. Free it with `sw8_free`.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_page() -> *mut c_char {
    CString::new(sw8_client::page()).expect("the page has no NUL").into_raw()
}

/// Lets this phone in on a computer, see `Pair`. Free the answer with `sw8_free`.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_pair(core: &Core, pair: *const c_char) -> *mut c_char {
    let answer = match serde_json::from_str(&text(pair)) {
        Ok(pair) => core.pair(pair),
        Err(e) => json!({ "error": e.to_string() }),
    };
    CString::new(answer.to_string()).expect("JSON has no NUL").into_raw()
}

/// What the user of a computer runs there to let this phone in without a password. Free it with `sw8_free`.
#[unsafe(no_mangle)]
pub extern "C" fn sw8_allow(core: &Core) -> *mut c_char {
    CString::new(format!("sw8shop {}", allow(core.key.public_key()))).expect("a key has no NUL").into_raw()
}

/// # Safety
/// `s` comes from `sw8_pair`, `sw8_allow` or `sw8_page`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sw8_free(s: *mut c_char) {
    // SAFETY: see above.
    drop(unsafe { CString::from_raw(s) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_gets_only_the_key() {
        // `sw8shop peer allow` takes no comment after the key.
        let command = allow(key([7; 32]).public_key());
        assert!(command.starts_with("peer allow iPhone ssh-ed25519 ") && command.split(' ').count() == 5);
    }
}
