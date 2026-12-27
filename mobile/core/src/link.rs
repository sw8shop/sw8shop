//! The SSH link of the phone to one computer, like the `Link` of `sw8-peer` but with russh: one session,
//! kept until the link is dropped, that comes back by itself. Each connection is a channel that runs
//! `sw8shop peer serve` there.

use crate::{Check, KEY_CHANGED, Missed, handshake, read, write};
use russh::{
    Disconnect,
    client::Handle,
    keys::{PrivateKey, PrivateKeyWithHashAlg, PublicKey},
};
use std::{
    collections::BTreeMap,
    io,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use sw8_client::{Dial, Line};
use sw8_peer::{LinkState, SshTarget};
use sw8_protocol::{
    frame::{Frame, Kind},
    peer::{Answer, HEARTBEAT, Hello, PEER_PROTOCOL, over_ssh},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    runtime,
    sync::mpsc,
    task::{AbortHandle, JoinSet},
    time::{sleep, timeout},
};
use uuid::Uuid;

/// To log in and say hello.
const LOGIN: Duration = Duration::from_secs(12);
/// Between two tries. It doubles each time.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);
/// Between the starts at two addresses, so that the usual one mostly needs no other login.
const HEAD_START: Duration = Duration::from_millis(300);
/// OpenSSH allows 10 sessions in one login, and a chat asks for all its pictures at the same time. How long one waits
/// for its place.
const SESSION_WAIT: Duration = Duration::from_secs(15);

/// A paired computer.
#[derive(Clone)]
struct Computer {
    host: String,
    port: u16,
    user: String,
    host_key: PublicKey,
}

struct Link {
    shared: Arc<Shared>,
    computer: Result<Computer, String>,
    key: Arc<PrivateKey>,
    retry: mpsc::UnboundedSender<()>,
    task: AbortHandle,
}

type OnChange = Box<dyn Fn(LinkState) + Send>;

struct Shared {
    runtime: runtime::Handle,
    /// Where the same computer can be too.
    hosts: Mutex<Vec<String>>,
    up: Mutex<Option<Up>>,
    /// `None` after the drop. Held while it runs, so that nothing comes after the drop: it must not drop the link.
    on_change: Mutex<Option<OnChange>>,
}

#[derive(Clone)]
struct Up {
    id: Uuid,
    session: Arc<Handle<Check>>,
    /// The address that led there.
    host: String,
}

struct Failure {
    error: String,
    /// It tries again by itself. Otherwise only `Line::retry` does.
    retrying: bool,
    /// No computer answered.
    unreachable: bool,
    /// Another computer is at that address, or this one has another key now.
    wrong: bool,
}

fn again(error: impl Into<String>) -> Failure {
    Failure { error: error.into(), retrying: true, unreachable: false, wrong: false }
}

fn last(error: impl Into<String>) -> Failure {
    Failure { error: error.into(), retrying: false, unreachable: false, wrong: false }
}

impl Drop for Link {
    /// Ends the SSH session. On the computer everything goes on.
    fn drop(&mut self) {
        self.shared.on_change.lock().unwrap().take();
        self.task.abort();
        if let Some(Up { session, .. }) = self.shared.up.lock().unwrap().take() {
            self.shared.runtime.spawn(async move {
                let _ = session.disconnect(Disconnect::ByApplication, "", "").await;
            });
        }
    }
}

impl Line for Link {
    /// Not on a thread of the runtime.
    fn connector(&self) -> Arc<dyn Fn() -> io::Result<UnixStream> + Send + Sync> {
        let shared = self.shared.clone();
        Arc::new(move || shared.connect())
    }

    /// Not on a thread of the runtime.
    fn alone(&self) -> Arc<dyn Fn() -> io::Result<UnixStream> + Send + Sync> {
        let (shared, computer, key) = (self.shared.clone(), self.computer.clone(), self.key.clone());
        Arc::new(move || {
            shared.connect_alone(computer.as_ref().map_err(|e| io::Error::other(e.clone()))?, &key)
        })
    }

    fn retry(&self) {
        let _ = self.retry.send(());
    }

    fn set_hosts(&self, hosts: Vec<String>) {
        *self.shared.hosts.lock().unwrap() = hosts;
    }
}

/// Links to the computers that this phone added, by their target `ssh://user@host:port`.
pub struct Phone {
    pub runtime: runtime::Handle,
    pub key: Arc<PrivateKey>,
    pub dir: PathBuf,
    pub retries: Retries,
}

/// The way to try each link now, for example when the app comes back: iOS ended its connections.
#[derive(Clone, Default)]
pub struct Retries(Arc<Mutex<Vec<mpsc::UnboundedSender<()>>>>);

impl Retries {
    pub fn all(&self) {
        // A closed one belongs to a dropped link.
        self.0.lock().unwrap().retain(|retry| retry.send(()).is_ok());
    }
}

impl Dial for Phone {
    fn open(
        &self,
        target: &SshTarget,
        hosts: &[String],
        expected: Option<Uuid>,
        on_change: OnChange,
    ) -> Box<dyn Line> {
        let computer = pins(&self.dir).and_then(|pins| computer(target.as_str(), &pins));
        let shared = Arc::new(Shared {
            runtime: self.runtime.clone(),
            hosts: Mutex::new(hosts.to_vec()),
            up: Mutex::default(),
            on_change: Mutex::new(Some(on_change)),
        });
        let (retry, retries) = mpsc::unbounded_channel();
        self.retries.0.lock().unwrap().push(retry.clone());
        let run = shared.clone().run(computer.clone(), self.key.clone(), expected, retries);
        let task = self.runtime.spawn(run).abort_handle();
        Box::new(Link { shared, computer, key: self.key.clone(), retry, task })
    }
}

pub fn target(user: &str, host: &str, port: u16) -> String {
    format!("ssh://{user}@{host}:{port}")
}

fn computer(target: &str, pins: &BTreeMap<String, String>) -> Result<Computer, String> {
    let address = target.strip_prefix("ssh://").and_then(|rest| rest.split_once('@'));
    let port = address.and_then(|(_, at)| at.rsplit_once(':')).and_then(|(h, p)| Some((h, p.parse().ok()?)));
    let (Some((user, _)), Some((host, port))) = (address, port) else {
        return Err(format!("{target} is not a computer of this phone. Add it with Add a remote sw8shop."));
    };
    let pinned = pins.get(target).ok_or("This phone has no host key for that computer. Add it again.")?;
    let host_key = PublicKey::from_openssh(pinned).map_err(|e| e.to_string())?;
    Ok(Computer { host: host.into(), port, user: user.into(), host_key })
}

/// The host key of each computer by its target, in `hosts.json`, confirmed by the user when the computer was added.
/// A damaged file counts as empty: the user adds the computers again. One that cannot be read now is an error, so
/// that `pin` does not write over it.
fn pins(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    match std::fs::read(dir.join("hosts.json")) {
        Ok(text) => Ok(serde_json::from_slice(&text).unwrap_or_default()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(format!("The host keys of this phone cannot be read: {e}")),
    }
}

/// Writes a new file and renames it, so that an end in between leaves the old one.
pub fn pin(dir: &Path, target: &str, host_key: &PublicKey) -> Result<(), String> {
    let mut pins = pins(dir)?;
    pins.insert(target.into(), host_key.to_openssh().map_err(|e| e.to_string())?);
    let new = dir.join("hosts.json.new");
    std::fs::write(&new, serde_json::to_vec_pretty(&pins).expect("strings serialize"))
        .and_then(|()| std::fs::rename(&new, dir.join("hosts.json")))
        .map_err(|e| format!("The host key cannot be saved: {e}"))
}

/// Passes the frames of the client to the channel with a heartbeat when there are none, and the channel
/// to the client. Returns when one side ended, and closes the other.
async fn pump(client: tokio::net::UnixStream, channel: impl AsyncRead + AsyncWrite + Unpin + Send) {
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_computer, mut to_computer) = tokio::io::split(channel);
    // A read of a frame cannot wait with a timeout: it would lose half a frame.
    let (frames, mut received) = mpsc::channel(16);
    let reader = async move {
        while let Ok(frame) = read(&mut from_client).await {
            if frames.send(frame).await.is_err() {
                return;
            }
        }
    };
    let writer = async {
        loop {
            let frame = match timeout(HEARTBEAT, received.recv()).await {
                Ok(Some(frame)) => frame,
                Ok(None) => return,
                Err(_) => Frame { kind: Kind::Bytes, payload: vec![] },
            };
            if write(&mut to_computer, &frame).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        _ = async { tokio::join!(reader, writer) } => {}
        _ = tokio::io::copy(&mut from_computer, &mut to_client) => {}
    }
    let _ = to_computer.shutdown().await;
}

/// The end of the client, and ours. On the runtime.
fn pair() -> io::Result<(UnixStream, tokio::net::UnixStream)> {
    let (client, inner) = UnixStream::pair()?;
    inner.set_nonblocking(true)?;
    Ok((client, tokio::net::UnixStream::from_std(inner)?))
}

impl Shared {
    /// A new connection to the daemon there, ready for the `Hello` of the client protocol. It fails at
    /// once while the link is down.
    fn connect(&self) -> io::Result<UnixStream> {
        let Up { id, session, .. } = self.up()?;
        self.runtime.block_on(async {
            let until = Instant::now() + SESSION_WAIT;
            let channel = loop {
                match session.channel_open_session().await {
                    Err(russh::Error::ChannelOpenFailure(_)) if Instant::now() < until => {
                        sleep(Duration::from_millis(100)).await;
                    }
                    opened => break opened.map_err(io::Error::other)?,
                }
            };
            channel.exec(true, over_ssh("peer serve")).await.map_err(io::Error::other)?;
            let mut stream = channel.into_stream();
            greet(&mut stream, Some(id)).await.map_err(|f| io::Error::other(f.error))?;
            let (client, inner) = pair()?;
            tokio::spawn(pump(inner, stream));
            Ok(client)
        })
    }

    /// As `connect`, in a session of its own that ends with the connection.
    fn connect_alone(&self, computer: &Computer, key: &Arc<PrivateKey>) -> io::Result<UnixStream> {
        let Up { id, host, .. } = self.up()?;
        self.runtime.block_on(async {
            let (_, session, stream) =
                dial(computer, &host, key, Some(id)).await.map_err(|f| io::Error::other(f.error))?;
            let (client, inner) = pair()?;
            tokio::spawn(async move {
                pump(inner, stream).await;
                let _ = session.disconnect(Disconnect::ByApplication, "", "").await;
            });
            Ok(client)
        })
    }

    fn up(&self) -> io::Result<Up> {
        let up = self.up.lock().unwrap().clone();
        up.ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "that computer is not connected"))
    }

    async fn run(
        self: Arc<Self>,
        computer: Result<Computer, String>,
        key: Arc<PrivateKey>,
        mut expected: Option<Uuid>,
        mut retries: mpsc::UnboundedReceiver<()>,
    ) {
        let tell = |state| match &*self.on_change.lock().unwrap() {
            Some(on_change) => {
                on_change(state);
                true
            }
            None => false,
        };
        let computer = match computer {
            Ok(computer) => computer,
            Err(error) => {
                tell(LinkState::Down { error, missing: None, retrying: false, unreachable: false });
                return;
            }
        };
        let mut pause = FIRST_PAUSE;
        // The address that worked last.
        let mut found = computer.host.clone();
        while tell(LinkState::Connecting) {
            // They were for an earlier failure. One that comes from now on starts the next try at once: the phone can
            // change its network while this one still waits for an address of the old one.
            while retries.try_recv().is_ok() {}
            let start = Instant::now();
            let mut hosts = vec![computer.host.clone()];
            hosts.extend(self.hosts.lock().unwrap().clone());
            hosts.sort_by_key(|host| *host != found);
            let Failure { error, retrying, unreachable, .. } =
                match race(&computer, hosts, &key, expected).await {
                    Err(failure) => failure,
                    Ok((host, (id, session, first))) => {
                        (expected, found) = (Some(id), host.clone());
                        let up = Up { id, session: Arc::new(session), host: host.clone() };
                        *self.up.lock().unwrap() = Some(up);
                        tell(LinkState::Up { id, host });
                        hold(first).await;
                        self.up.lock().unwrap().take();
                        if start.elapsed() > LONGEST_PAUSE {
                            pause = FIRST_PAUSE;
                        }
                        again("The connection was lost.")
                    }
                };
            if !tell(LinkState::Down { error, missing: None, retrying, unreachable }) {
                return;
            }
            let asked = match retrying {
                true => timeout(pause, retries.recv()).await,
                false => Ok(retries.recv().await),
            };
            match asked {
                Ok(Some(())) => pause = FIRST_PAUSE,
                Err(_) => pause = (pause * 2).min(LONGEST_PAUSE),
                Ok(None) => return,
            }
        }
    }
}

type Dialed<S> = (Uuid, Handle<Check>, S);

/// Tries all addresses, each a moment after the one before. The first at which the right computer answers
/// ends the others.
async fn race(
    computer: &Computer,
    mut hosts: Vec<String>,
    key: &Arc<PrivateKey>,
    expected: Option<Uuid>,
) -> Result<(String, Dialed<impl AsyncRead + AsyncWrite + Unpin + Send + use<>>), Failure> {
    let mut seen = vec![];
    hosts.retain(|host| {
        let host = host.to_lowercase();
        let new = !seen.contains(&host);
        seen.push(host);
        new
    });
    let mut tries = JoinSet::new();
    for (host, n) in hosts.into_iter().zip(0..) {
        let (computer, key) = (computer.clone(), key.clone());
        tries.spawn(async move {
            sleep(HEAD_START * n).await;
            dial(&computer, &host, &key, expected).await.map(|dialed| (host, dialed))
        });
    }
    let mut failures = vec![];
    while let Some(ended) = tries.join_next().await {
        match ended.map_err(|e| again(e.to_string())).flatten() {
            // The drop of the others closes their connections.
            Ok(dialed) => return Ok(dialed),
            Err(failure) => failures.push(failure),
        }
    }
    // What the computer itself said tells most.
    let silent = failures.iter().any(|f| f.unreachable);
    let most = failures.into_iter().min_by_key(|f| (f.unreachable, f.wrong, f.retrying));
    let mut failure = most.expect("there is always the address of the user");
    // In another network a stranger's computer can have the address that this one has at home.
    if failure.wrong && silent {
        (failure.retrying, failure.unreachable) = (true, true);
    }
    Err(failure)
}

/// Logs in with the key of the phone and says hello on the first channel. Its end is the end of the
/// session.
async fn dial(
    computer: &Computer,
    host: &str,
    key: &Arc<PrivateKey>,
    expected: Option<Uuid>,
) -> Result<Dialed<impl AsyncRead + AsyncWrite + Unpin + Send + use<>>, Failure> {
    let pinned = Some(computer.host_key.clone());
    let (mut session, _) = handshake(host, computer.port, pinned).await.map_err(|missed| match missed {
        Missed::Silent(why) => Failure { unreachable: true, ..again(why) },
        Missed::WrongKey => Failure { wrong: true, ..last(KEY_CHANGED) },
        Missed::Other(why) => again(why),
    })?;
    let login = PrivateKeyWithHashAlg::new(key.clone(), None);
    let auth = timeout(LOGIN, session.authenticate_publickey(&computer.user, login))
        .await
        .map_err(|_| again("The computer did not answer in time."))?
        .map_err(|e| again(e.to_string()))?;
    if !auth.success() {
        return Err(last(format!(
            "{} on this computer does not let this phone in. Add it again.",
            computer.user
        )));
    }
    let channel = session.channel_open_session().await.map_err(|e| again(e.to_string()))?;
    channel.exec(true, over_ssh("peer serve")).await.map_err(|e| again(e.to_string()))?;
    let mut first = channel.into_stream();
    let id = greet(&mut first, expected).await?;
    Ok((id, session, first))
}

/// Says hello and gives the id of the instance there.
async fn greet(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    expected: Option<Uuid>,
) -> Result<Uuid, Failure> {
    let strange = || {
        last(
            "The computer does not speak the protocol of sw8shop. Its shell profile must not print text for ssh commands.",
        )
    };
    write(stream, &Frame::json(&Hello { protocol: PEER_PROTOCOL, to: expected })).await.map_err(again)?;
    let answer = timeout(LOGIN, read(stream))
        .await
        .map_err(|_| again("The computer did not answer in time."))?
        .map_err(|_| again("The connection closed. Is sw8shop installed on that computer?"))?;
    match answer.parse::<Answer>().map_err(|_| strange())? {
        Answer::Welcome { id } if expected.is_none_or(|expected| expected == id) => Ok(id),
        Answer::Welcome { .. } | Answer::WrongPeer => {
            let why = "Another computer answers at this address. Nothing was sent to it.";
            Err(Failure { wrong: true, ..last(why) })
        }
        Answer::Refused(error) => Err(last(error)),
    }
}

/// Keeps the first channel with heartbeats until it ends.
async fn hold(mut first: impl AsyncRead + AsyncWrite + Unpin) {
    let mut byte = [0];
    loop {
        tokio::select! {
            _ = first.read(&mut byte) => return,
            () = sleep(HEARTBEAT) => {
                if write(&mut first, &Frame { kind: Kind::Bytes, payload: vec![] }).await.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, Permissions},
        os::unix::fs::PermissionsExt,
    };

    #[test]
    fn a_new_computer_never_costs_the_others_their_keys() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let file = dir.join("hosts.json");
        let key = crate::key([7; 32]).public_key().clone();
        pin(&dir, "first", &key).unwrap();

        fs::set_permissions(&file, Permissions::from_mode(0o000)).unwrap();
        assert!(pin(&dir, "second", &key).is_err());
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        pin(&dir, "second", &key).unwrap();
        assert!(fs::read_to_string(&file).unwrap().contains("first"));

        // Nobody can read a damaged one, and the user can add the computers again.
        fs::write(&file, "{").unwrap();
        pin(&dir, "first", &key).unwrap();
        assert!(fs::read_to_string(&file).unwrap().contains("first"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
