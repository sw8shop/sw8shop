//! Questions to a daemon: the one of this computer, or of another one through SSH.

use serde::Serialize;
use std::{
    io::{self, IsTerminal},
    net::Shutdown,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use sw8_platform::UnixStream;
use sw8_protocol::{
    Home,
    client::{self, ErrorCode, Hello, OLDER_THERE, Reply, Request},
    frame::{self, Frame},
};

/// Opens a new connection to one daemon, before the `Hello`. It can wait for a slow network.
pub type Connect = Arc<dyn Fn() -> io::Result<UnixStream> + Send + Sync>;

pub fn local(home: &Home) -> Connect {
    let socket = home.daemon_socket();
    Arc::new(move || UnixStream::connect(&socket))
}

/// A read has its answer at once.
const READ: Duration = Duration::from_secs(10);
/// The start of an agent waits for its CLI, and a change can wait for a running action.
const CHANGE: Duration = Duration::from_secs(120);
/// Bytes in a second of a network that is slow and still works.
const SLOWEST: usize = 16_000;
/// The startup files of a shell can be slow, and one can wait for input that never comes.
const SHELL: Duration = Duration::from_secs(20);

/// One connection for many reads. After a failure the next one is new.
pub struct Reader {
    connect: Connect,
    open: Option<UnixStream>,
}

impl Reader {
    pub fn new(connect: Connect) -> Reader {
        Reader { connect, open: None }
    }

    /// Only for a request that changes nothing: it asks again if the old connection is gone.
    pub fn ask(&mut self, request: &Request) -> Result<Reply, String> {
        self.try_ask(request)?.map_err(|e| e.message)
    }

    /// Tells a refusal from no answer.
    pub fn try_ask(&mut self, request: &Request) -> Result<Result<Reply, client::Error>, String> {
        if let Some(stream) = &mut self.open {
            match call(stream, request) {
                Err(_) => self.open = None,
                Ok(reply) => return Ok(split(reply)),
            }
        }
        let mut stream = open(&self.connect)?;
        let reply = call(&mut stream, request).map_err(away)?;
        self.open = Some(stream);
        Ok(split(reply))
    }
}

/// Sends a change once. Without an answer nobody knows if it happened, and nobody repeats it.
pub fn change(connect: &Connect, request: &Request) -> Result<Reply, String> {
    try_change(connect, request)?.map_err(|e| e.message)
}

/// Tells a refusal, which is certain, from no answer.
pub fn try_change(connect: &Connect, request: &Request) -> Result<Result<Reply, client::Error>, String> {
    answer(open(connect)?, request)
}

/// Ends the connection of one request from another thread.
#[derive(Clone, Default)]
pub struct Stop(Arc<Mutex<(bool, Option<UnixStream>)>>);

impl Stop {
    pub fn stop(&self) {
        let mut at = self.0.lock().unwrap();
        at.0 = true;
        if let Some(stream) = at.1.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub fn stopped(&self) -> bool {
        self.0.lock().unwrap().0
    }
}

/// As `change`, for a request that the daemon ends when its connection closes.
pub fn change_until(connect: &Connect, request: &Request, stop: &Stop) -> Result<Reply, String> {
    answer(open_until(connect, stop)?, request)?.map_err(|e| e.message)
}

/// For a request that makes a stream of its connection.
pub fn stream_until(connect: &Connect, request: &Request, stop: &Stop) -> Result<UnixStream, String> {
    stream(open_until(connect, stop)?, request)
}

/// The second half of `stream_until`, for one that opens early and asks later.
pub fn stream(mut stream: UnixStream, request: &Request) -> Result<UnixStream, String> {
    split(call(&mut stream, request).map_err(away)?).map_err(|e| e.message)?;
    stream.set_read_timeout(None).map_err(away)?;
    Ok(stream)
}

pub fn open_until(connect: &Connect, stop: &Stop) -> Result<UnixStream, String> {
    let stream = open(connect)?;
    let mut at = stop.0.lock().unwrap();
    if at.0 {
        return Err("It was stopped.".into());
    }
    at.1 = Some(stream.try_clone().map_err(away)?);
    Ok(stream)
}

/// As `try_change`, for a request of so many bytes, which a slow network carries for minutes.
pub fn try_large(
    connect: &Connect,
    request: &Request,
    bytes: usize,
) -> Result<Result<Reply, client::Error>, String> {
    answer_in(open(connect)?, request, CHANGE + Duration::from_secs((bytes / SLOWEST) as u64))
}

fn answer(stream: UnixStream, request: &Request) -> Result<Result<Reply, client::Error>, String> {
    answer_in(stream, request, CHANGE)
}

fn answer_in(
    mut stream: UnixStream,
    request: &Request,
    time: Duration,
) -> Result<Result<Reply, client::Error>, String> {
    // These two answer when the agent's turn has ended, however long that takes.
    let waits = matches!(request, Request::AgentCompact { .. } | Request::AgentClear { .. });
    stream.set_read_timeout((!waits).then_some(time)).map_err(away)?;
    stream.set_write_timeout(Some(time)).map_err(away)?;
    let unknown = |e| format!("No answer came, so it is not certain if this happened: {e}");
    Ok(split(call(&mut stream, request).map_err(unknown)?))
}

fn open(connect: &Connect) -> Result<UnixStream, String> {
    let mut stream = connect().map_err(away)?;
    stream.set_read_timeout(Some(READ)).map_err(away)?;
    stream.set_write_timeout(Some(READ)).map_err(away)?;
    split(call(&mut stream, &Hello::default()).map_err(away)?).map_err(|e| e.message)?;
    Ok(stream)
}

fn call(stream: &mut UnixStream, message: &impl Serialize) -> io::Result<Reply> {
    frame::write(stream, &Frame::json(message))?;
    frame::read(stream)?.ok_or_else(|| io::Error::other("the connection ended"))?.parse()
}

fn split(reply: Reply) -> Result<Reply, client::Error> {
    match reply {
        // sw8shop 0.1.22 refuses a request that it does not know with one of these.
        Reply::Error(e)
            if e.code == ErrorCode::InvalidRequest
                && ["unknown variant", "does not allow this from another one"]
                    .iter()
                    .any(|text| e.message.contains(text)) =>
        {
            Err(client::Error::new(ErrorCode::UnsupportedProtocol, OLDER_THERE))
        }
        Reply::Error(e) => Err(e),
        reply => Ok(reply),
    }
}

fn away(e: io::Error) -> String {
    match e.kind() {
        // Windows says NetworkDown when the folder of the socket is missing.
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused | io::ErrorKind::NetworkDown => {
            "sw8shop does not run.".into()
        }
        _ => format!("sw8shop does not answer: {e}"),
    }
}

/// Starts the daemon of this computer if none answers.
pub fn start(home: &Home, cli: &Path) -> Result<(), String> {
    if UnixStream::connect(home.daemon_socket()).is_ok() {
        return Ok(());
    }
    // Finder gives a short PATH, and every agent gets the one of the daemon. The user's own shell
    // knows where the CLIs are. In a terminal the PATH is right already.
    let shell = std::env::var_os("SHELL").filter(|_| !io::stdin().is_terminal());
    if let Some(shell) = shell {
        let mut command = Command::new(shell);
        command.args(["-ilc", r#"exec "$SW8SHOP_START" project ls"#]).env("SW8SHOP_START", cli);
        if run(command).is_ok() || UnixStream::connect(home.daemon_socket()).is_ok() {
            return Ok(());
        }
    }
    let mut command = Command::new(cli);
    command.args(["project", "ls"]);
    match run(command) {
        Err(_) if UnixStream::connect(home.daemon_socket()).is_ok() => Ok(()),
        result => result.map_err(|e| format!("cannot start {}: {e}", cli.display())),
    }
}

fn run(mut command: Command) -> Result<(), String> {
    let quiet = sw8_platform::no_window(&mut command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = quiet.spawn().map_err(|e| e.to_string())?;
    let deadline = Instant::now() + SHELL;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(status.to_string()),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("no answer in time".into());
            }
        }
    }
}
