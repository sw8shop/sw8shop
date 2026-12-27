use crate::{SshTarget, heartbeat, missing::missing, ssh::Ssh};
use std::{
    fs::{self, DirBuilder},
    io::{self, Read},
    net::Shutdown,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use sw8_platform::{Private, UnixStream, readable};
use sw8_protocol::{
    client::{Lacks, Missing},
    frame::{self, Frame},
    peer::{Answer, HEARTBEAT, Hello, PEER_PROTOCOL},
};
use uuid::Uuid;

/// All channels go through one login. The OpenSSH of Windows cannot do that, so each one logs in there.
const SHARES: bool = cfg!(unix);
/// To connect, log in and say hello.
const LOGIN: Duration = Duration::from_secs(12);
/// Between two tries. It doubles each time.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);
/// Between the starts at two addresses, so that the usual one mostly needs no other login.
const HEAD_START: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkState {
    Connecting,
    /// The instance there. It is the expected one, if there was one. `host`: the address that led to it,
    /// without a user and a port.
    Up {
        id: Uuid,
        host: String,
    },
    Down {
        error: String,
        /// What the user must set up, or that nobody answers.
        missing: Option<Missing>,
        /// It tries again by itself. Otherwise only `Link::retry` does.
        retrying: bool,
        /// No address led to a computer. `error` has the words of ssh, which say little to a user.
        unreachable: bool,
    },
}

/// One SSH connection to another computer, kept until this is dropped. It comes back by itself.
pub struct Link {
    connector: Connector,
    retry: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

/// Opens connections over a `Link`, from any thread.
#[derive(Clone)]
pub struct Connector(Arc<Shared>);

struct Shared {
    target: SshTarget,
    /// Where the same computer can be too.
    hosts: Mutex<Vec<String>>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The link was dropped.
    stopped: bool,
    /// A computer answered, so no other address is tried.
    found: bool,
    /// The first channels of all tries, then of the one that stands. Its end is the end of the SSH connection.
    first: Vec<(u32, UnixStream)>,
    up: Option<Up>,
}

#[derive(Clone)]
struct Up {
    id: Uuid,
    /// The socket of ssh.
    control: PathBuf,
    /// Those of its address.
    options: Vec<String>,
}

/// An address of the computer.
#[derive(Clone, Default, PartialEq)]
struct Way {
    /// `None`: the target itself.
    host: Option<String>,
    options: Vec<String>,
}

struct Dialed {
    id: Uuid,
    first: UnixStream,
    ssh: Ssh,
    /// It must live as long as ssh.
    folder: Folder,
    way: Way,
}

/// The private folder for the socket of ssh. In `/tmp`, because macOS limits its path to 103 bytes.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Failure {
    error: String,
    retrying: bool,
    unreachable: bool,
    lacks: Option<(Lacks, String)>,
    /// Another computer is at that address, or this one has another key now.
    wrong: bool,
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Failure {
        let error = e.to_string();
        Failure { error, retrying: true, unreachable: false, lacks: None, wrong: false }
    }
}

impl Link {
    /// Returns at once. With `expected`, another instance at this target is an error. `hosts`: names and
    /// addresses at which the same computer can be too, see `set_hosts`. `on_change` runs
    /// on the thread of the link and must not drop it. Nothing comes after the drop.
    pub fn open(
        target: SshTarget,
        hosts: Vec<String>,
        expected: Option<Uuid>,
        on_change: impl Fn(LinkState) + Send + 'static,
    ) -> Link {
        let shared = Arc::new(Shared { target, hosts: Mutex::new(hosts), state: Mutex::default() });
        let (retry, retries) = mpsc::channel();
        let of_thread = shared.clone();
        let thread = thread::spawn(move || of_thread.run(expected, &retries, &on_change));
        Link { connector: Connector(shared), retry: Some(retry), thread: Some(thread) }
    }

    /// Tries now if it is down.
    pub fn retry(&self) {
        if let Some(retry) = &self.retry {
            let _ = retry.send(());
        }
    }

    /// For the next time that it connects. The host key of the target is the proof at each of them.
    pub fn set_hosts(&self, hosts: Vec<String>) {
        *self.connector.0.hosts.lock().unwrap() = hosts;
    }

    pub fn connector(&self) -> Connector {
        self.connector.clone()
    }
}

impl Drop for Link {
    /// Ends the SSH connection. On the other computer everything goes on.
    fn drop(&mut self) {
        self.retry = None;
        {
            let mut state = self.connector.0.state.lock().unwrap();
            state.stopped = true;
            for (_, first) in &state.first {
                let _ = first.shutdown(Shutdown::Both);
            }
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Connector {
    /// A new connection to the daemon there, ready for the `Hello` of the client protocol. It fails at
    /// once while the link is down, and can wait for a slow network. If it ends, nobody knows if the last
    /// request arrived.
    pub fn connect(&self) -> io::Result<UnixStream> {
        let Up { id, control, mut options } = self.up()?;
        if SHARES {
            options.push("ControlMaster=no".into());
            options.push(format!("ControlPath={}", control.display()));
            // Without the link ssh would make a connection of its own.
            options.push("ProxyCommand=false".into());
        }
        self.channel(id, &options)
    }

    /// Like `connect`, but with a login of its own, for the sound of a call: what the other connections
    /// send never holds it up. The login takes a moment.
    pub fn connect_alone(&self) -> io::Result<UnixStream> {
        let Up { id, options: mut all, .. } = self.up()?;
        // The user's own ssh settings can share connections too.
        let options = [
            "ControlMaster=no",
            "ControlPath=none",
            "IPQoS=ef",
            "ServerAliveInterval=5",
            "ServerAliveCountMax=3",
        ];
        all.extend(options.map(String::from));
        self.channel(id, &all)
    }

    fn up(&self) -> io::Result<Up> {
        let up = self.0.state.lock().unwrap().up.clone();
        up.ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "that computer is not connected"))
    }

    fn channel(&self, id: Uuid, options: &[String]) -> io::Result<UnixStream> {
        // Two pairs: what the client writes goes through `pump`, and the rest directly from ssh to it.
        let (client, inner) = UnixStream::pair()?;
        let (to_ssh, stdin) = UnixStream::pair()?;
        let mut ssh = self.0.target.spawn(options, stdin, inner.try_clone()?)?;
        greet(&to_ssh, &client, Some(id)).map_err(|f| io::Error::other(ssh.explain(&f.error)))?;
        thread::Builder::new().name("ssh channel".into()).spawn(move || {
            let _ = pump(&inner, &to_ssh);
            // The client can have a copy of its end, so a closed one here is not enough.
            let _ = inner.shutdown(Shutdown::Both);
            drop(to_ssh);
            // Time for what is still on its way.
            ssh.ended();
        })?;
        Ok(client)
    }
}

/// ssh has the same socket as its output, and makes it one that does not wait. So a frame that is not there
/// as a whole needs a wait of ours.
struct Waiting<'a>(&'a UnixStream);

impl Read for Waiting<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            match (&mut self.0).read(buffer) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => drop(readable(&[self.0], HEARTBEAT)?),
                read => return read,
            }
        }
    }
}

/// Passes on the frames of the client and adds a heartbeat when there are none. Returns when the client
/// or ssh ended.
fn pump(client: &UnixStream, mut to_ssh: &UnixStream) -> io::Result<()> {
    loop {
        match readable(&[to_ssh, client], HEARTBEAT)? {
            None => heartbeat(&mut to_ssh)?,
            // ssh writes nothing there, so this is its end.
            Some(0) => return Ok(()),
            Some(_) => match frame::read(&mut Waiting(client))? {
                Some(frame) => frame::write(&mut to_ssh, &frame)?,
                None => return Ok(()),
            },
        }
    }
}

impl Shared {
    fn run(&self, mut expected: Option<Uuid>, retries: &Receiver<()>, on_change: &dyn Fn(LinkState)) {
        let tell = |state| {
            let stopped = self.state.lock().unwrap().stopped;
            if !stopped {
                on_change(state);
            }
            !stopped
        };
        let mut pause = FIRST_PAUSE;
        // The address that worked last.
        let mut last = None;
        while tell(LinkState::Connecting) {
            let start = Instant::now();
            let Failure { error, retrying, unreachable, lacks, .. } = match self.dial(expected, last.as_ref())
            {
                Err(failure) => failure,
                Ok(Dialed { id, first, mut ssh, folder: _folder, way }) => {
                    expected = Some(id);
                    let host = way.host.clone().unwrap_or_else(|| self.target.host().into());
                    last = Some(way.host);
                    tell(LinkState::Up { id, host });
                    while let Ok(None) = readable(&[&first], HEARTBEAT) {
                        if heartbeat(&mut &first).is_err() {
                            break;
                        }
                    }
                    let stopped = {
                        let mut state = self.state.lock().unwrap();
                        state.up = None;
                        state.stopped
                    };
                    if stopped {
                        return;
                    }
                    if start.elapsed() > LONGEST_PAUSE {
                        pause = FIRST_PAUSE;
                    }
                    io::Error::other(ssh.explain("The connection was lost")).into()
                }
            };
            // One that came during the try: something changed since its start, such as the network.
            let again = retries.try_iter().count() > 0;
            let missing = lacks.map(|(what, words)| missing(what, &self.target, words));
            if !tell(LinkState::Down { error, missing, retrying, unreachable }) {
                return;
            }
            let asked = match retrying {
                _ if again => Ok(()),
                true => retries.recv_timeout(pause),
                false => retries.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match asked {
                Ok(()) => pause = FIRST_PAUSE,
                Err(RecvTimeoutError::Timeout) => pause = (pause * 2).min(LONGEST_PAUSE),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Tries all addresses, each a moment after the one before. The first at which the right computer answers
    /// ends the others.
    fn dial(&self, expected: Option<Uuid>, last: Option<&Option<String>>) -> Result<Dialed, Failure> {
        let hosts = self.hosts.lock().unwrap().clone();
        let mut ways = vec![Way::default()];
        ways.extend(
            self.target
                .elsewhere(&hosts)
                .into_iter()
                .map(|(host, options)| Way { host: Some(host), options }),
        );
        ways.sort_by_key(|way| Some(&way.host) != last);
        {
            let mut state = self.state.lock().unwrap();
            state.found = false;
            state.first.clear();
        }
        let mut failures = vec![];
        let mut found = None;
        thread::scope(|scope| {
            let (tell, results) = mpsc::channel();
            let mut waiting = vec![];
            for (way, n) in ways.into_iter().zip(0..) {
                let (go_on, stop) = mpsc::channel::<()>();
                waiting.push(go_on);
                let tell = tell.clone();
                scope.spawn(move || {
                    if n == 0 || stop.recv_timeout(HEAD_START * n) == Err(RecvTimeoutError::Timeout) {
                        let _ = tell.send(self.dial_one(n, way, expected));
                    }
                });
            }
            drop(tell);
            for result in results {
                match result {
                    // Only one can be the first, see `State::found`.
                    Ok(dialed) => {
                        waiting.clear();
                        found = Some(dialed);
                    }
                    Err(failure) => failures.push(failure),
                }
            }
        });
        if let Some(dialed) = found {
            return Ok(dialed);
        }
        // What the computer itself said tells most.
        let silent = failures.iter().find(|f| f.unreachable).map(|f| f.lacks.clone());
        let most = failures.into_iter().min_by_key(|f| (f.unreachable, f.wrong, f.retrying));
        let mut failure = most.unwrap_or_else(|| io::Error::from(io::ErrorKind::NotConnected).into());
        // In another network a stranger's computer can have the address that this one has at home.
        if let Some(lacks) = silent.filter(|_| failure.wrong) {
            (failure.retrying, failure.unreachable) = (true, true);
            failure.lacks = lacks;
        }
        Err(failure)
    }

    /// Logs in. `number`: of this try among those of `dial`.
    fn dial_one(&self, number: u32, way: Way, expected: Option<Uuid>) -> Result<Dialed, Failure> {
        let name = Uuid::new_v4().simple().to_string();
        let parent: PathBuf = if SHARES { "/tmp".into() } else { std::env::temp_dir() };
        let folder = Folder(parent.join(format!("sw8-ssh-{}", &name[..12])));
        DirBuilder::new().private().create(&folder.0)?;
        let control = folder.0.join("c");
        let mut options = way.options.clone();
        options.extend(["ServerAliveInterval=5".into(), "ServerAliveCountMax=3".into()]);
        if SHARES {
            options.push("ControlMaster=yes".into());
            options.push(format!("ControlPath={}", control.display()));
            options.push("ControlPersist=no".into());
        }
        let (first, theirs) = UnixStream::pair()?;
        {
            let mut state = self.state.lock().unwrap();
            if state.stopped || state.found {
                return Err(io::Error::from(io::ErrorKind::NotConnected).into());
            }
            state.first.push((number, first.try_clone()?));
        }
        let mut ssh = self.target.spawn(&options, theirs.try_clone()?, theirs)?;
        let answer = greet(&first, &first, expected);
        let mut state = self.state.lock().unwrap();
        let over = state.stopped || state.found;
        match answer {
            Ok(id) if !over => {
                let own = first.try_clone()?;
                state.found = true;
                let others = std::mem::replace(&mut state.first, vec![(number, own)]);
                for (_, other) in others.into_iter().filter(|(n, _)| *n != number) {
                    let _ = other.shutdown(Shutdown::Both);
                }
                state.up = Some(Up { id, control, options: way.options.clone() });
                drop(state);
                Ok(Dialed { id, first, ssh, folder, way })
            }
            Ok(_) => Err(io::Error::from(io::ErrorKind::NotConnected).into()),
            Err(failure) if failure.retrying && !over => {
                drop(state);
                let error = ssh.explain(&failure.error);
                let unreachable = ssh.found_nobody();
                let lacks = ssh.lacks();
                let what = lacks.as_ref().map(|(what, _)| *what);
                let wrong = matches!(what, Some(Lacks::HostKey | Lacks::HostKeyChanged));
                // The rest waits for the user.
                let retrying = matches!(what, None | Some(Lacks::NoAnswer));
                Err(Failure { error, retrying, unreachable, lacks, wrong })
            }
            Err(failure) => Err(failure),
        }
    }
}

/// Connects once and gives the id of the sw8shop there. Waits for the network.
pub fn meet(target: SshTarget, expected: Option<Uuid>) -> Result<Uuid, (String, Option<Box<Missing>>)> {
    let (tell, states) = mpsc::channel();
    let _link = Link::open(target, vec![], expected, move |state| drop(tell.send(state)));
    loop {
        match states.recv() {
            Ok(LinkState::Connecting) => {}
            Ok(LinkState::Up { id, .. }) => return Ok(id),
            Ok(LinkState::Down { error, missing, .. }) => return Err((error, missing.map(Box::new))),
            Err(e) => return Err((e.to_string(), None)),
        }
    }
}

/// Says hello and gives the id of the instance there.
fn greet(
    mut to_ssh: &UnixStream,
    mut from_ssh: &UnixStream,
    expected: Option<Uuid>,
) -> Result<Uuid, Failure> {
    let last = |error: &str| Failure { retrying: false, ..io::Error::other(error).into() };
    let strange = || {
        last(
            "The other side does not speak the protocol of sw8shop. Its shell profile must not print text \
             for ssh commands",
        )
    };
    from_ssh.set_read_timeout(Some(LOGIN))?;
    frame::write(&mut to_ssh, &Frame::json(&Hello { protocol: PEER_PROTOCOL, to: expected }))?;
    let answer = match frame::read(&mut from_ssh) {
        Ok(Some(answer)) => answer.parse().map_err(|_| strange())?,
        Ok(None) => return Err(io::Error::other("The connection closed").into()),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => return Err(strange()),
        // The first on macOS, the second on Windows.
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
            return Err(io::Error::other("The computer did not answer in time").into());
        }
        Err(e) => return Err(e.into()),
    };
    from_ssh.set_read_timeout(None)?;
    match answer {
        Answer::Welcome { id } if expected.is_none_or(|expected| expected == id) => Ok(id),
        Answer::Welcome { .. } | Answer::WrongPeer => {
            let error = "Another computer answers at this address. Nothing was sent to it.";
            Err(Failure { wrong: true, ..last(error) })
        }
        Answer::Refused(error) => Err(last(&error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_frame_passes_a_socket_that_ssh_made_non_blocking() {
        let (mut client, inner) = UnixStream::pair().unwrap();
        let (to_ssh, mut ssh) = UnixStream::pair().unwrap();
        inner.set_nonblocking(true).unwrap();
        let pumped = thread::spawn(move || pump(&inner, &to_ssh));
        let large = Frame { kind: frame::Kind::Bytes, payload: vec![7; 3 << 20] };
        let sent = large.clone();
        let client = thread::spawn(move || frame::write(&mut client, &sent));
        assert!(frame::read(&mut ssh).unwrap() == Some(large));
        client.join().unwrap().unwrap();
        pumped.join().unwrap().unwrap();
    }
}
