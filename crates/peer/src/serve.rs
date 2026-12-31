use std::{
    io::{self, Read, Write},
    net::Shutdown,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, SystemTime},
};
use sw8_platform::{Source, UnixStream, readable};
use sw8_protocol::{
    Home,
    client::{self, Error, ErrorCode, Reply, Request},
    frame::{self, Frame, Kind},
    peer::{Answer, Hello, PEER_PROTOCOL, SILENCE},
};
use uuid::Uuid;

/// What another computer can ask for. Everything that a program or an addon would need on this
/// computer first stays with its own user.
fn passes(request: &Request) -> bool {
    match request {
        Request::DaemonStatus
        | Request::UpdateStatus
        | Request::UpdateCheck
        | Request::UpdateInstall { .. }
        | Request::UpdateCancel
        | Request::UpdateAuto { .. }
        | Request::Clis { .. }
        | Request::CliUpdate { .. }
        | Request::CliCancel { .. }
        | Request::ProjectCreate { .. }
        | Request::ProjectList
        | Request::ProjectsFolder { .. }
        | Request::Notifications { .. }
        | Request::Discovery { .. }
        | Request::StartAtLogin { .. }
        | Request::Notices { .. }
        | Request::NoticeImage { .. }
        | Request::ProjectOpen { .. }
        | Request::FolderList { .. }
        | Request::Planners
        | Request::Conversations { .. }
        | Request::Drafts
        | Request::DraftSave { .. }
        | Request::DraftRead { .. }
        | Request::DraftTitle { .. }
        | Request::DraftDelete { .. }
        | Request::DraftEdit { .. }
        | Request::DraftSuggestion { .. }
        | Request::DraftCreate { .. }
        | Request::ProjectRename { .. }
        | Request::ProjectContinue { .. }
        | Request::ProjectOff { .. }
        | Request::ProjectDelete { .. }
        | Request::ProjectOn { .. }
        | Request::AddonPackages
        | Request::AddonOfficial
        | Request::AddonDownload { .. }
        | Request::AddonUpdate
        | Request::AddonUninstall { .. }
        | Request::AddonUi { .. }
        | Request::AddonUse { .. }
        | Request::AddonSelections { .. }
        | Request::AddonSelect { .. }
        | Request::AddonRun { .. }
        | Request::AddonAdd { .. }
        | Request::AddonRemove { .. }
        | Request::AddonSetupOpen { .. }
        | Request::AddonSetupRead { .. }
        | Request::AddonSetupSend { .. }
        | Request::AddonSetupClose { .. }
        | Request::AgentAdd { .. }
        | Request::AgentList
        | Request::AgentStart { .. }
        | Request::AgentRestart { .. }
        | Request::AgentTake { .. }
        | Request::AgentRelease { .. }
        | Request::AgentStop { .. }
        | Request::AgentArchive { .. }
        | Request::AgentUnarchive { .. }
        | Request::AgentRename { .. }
        | Request::AgentFavorite { .. }
        | Request::AgentMove { .. }
        | Request::AgentFolder { .. }
        | Request::AgentRemove { .. }
        | Request::AgentAnswer { .. }
        | Request::AgentProviders { .. }
        | Request::AgentPrompt { .. }
        | Request::AgentKeys { .. }
        | Request::AgentRead { .. }
        | Request::AgentWait { .. }
        | Request::AgentControl { .. }
        | Request::ChatRead { .. }
        | Request::ChatHistory { .. }
        | Request::AgentSearch { .. }
        | Request::ChatFile { .. }
        | Request::ChatSend { .. }
        | Request::MessageSave { .. }
        | Request::FileAdd { .. }
        | Request::FileCopy { .. }
        | Request::FileRemove { .. }
        | Request::DictateReady { .. }
        | Request::Dictate { .. }
        | Request::DictateRetry { .. }
        | Request::DictateDiscard { .. }
        | Request::ChatInterrupt { .. }
        | Request::ChatSet { .. }
        | Request::AgentCompact { .. }
        | Request::AgentClear { .. }
        | Request::AgentClone { .. }
        | Request::Usage
        | Request::CallStart { .. }
        | Request::CallRead { .. }
        | Request::CallEnd { .. }
        | Request::CallSound { .. }
        | Request::Devices
        | Request::Reach
        | Request::Logins
        | Request::LoginLeave { .. }
        | Request::TerminalList
        | Request::TerminalKill { .. }
        | Request::Attach { .. } => true,
        Request::DaemonStop
        | Request::Notify { .. }
        | Request::AddonInstall { .. }
        | Request::DraftPropose { .. }
        | Request::DraftShow { .. }
        | Request::TerminalStart { .. }
        | Request::Peers
        | Request::MachineList
        | Request::MachineAdd { .. }
        | Request::MachineRename { .. }
        | Request::MachineReach { .. }
        | Request::MachineRemove { .. }
        | Request::MachineConnect { .. }
        | Request::LoginRemove { .. } => false,
    }
}

/// The other computer. Each read ends after `SILENCE`, also in the middle of a frame, and when a login was taken
/// away here since the start.
struct Caller {
    source: Source,
    removed: PathBuf,
    before: Option<SystemTime>,
}

fn changed(file: &Path) -> Option<SystemTime> {
    file.metadata().and_then(|info| info.modified()).ok()
}

impl Read for Caller {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let ready = readable(&[&self.source], SILENCE)?;
        if changed(&self.removed) != self.before {
            return Err(end_ssh());
        }
        match ready {
            Some(_) => self.source.read(buffer),
            None => Err(io::Error::new(io::ErrorKind::TimedOut, "the other computer is silent")),
        }
    }
}

/// The process of the SSH server that has this one, if there is one. On Windows a shell is between.
fn ssh_server() -> Option<u32> {
    let all = sw8_platform::processes().ok()?;
    let parent = |pid: u32| Some(all.iter().find(|p| p.pid == pid)?.ppid);
    let above = std::iter::successors(parent(std::process::id()), |pid| parent(*pid)).take(2);
    let mut above = above.filter_map(|pid| all.iter().find(|p| p.pid == pid));
    above.find(|p| p.command.contains("sshd")).map(|p| p.pid)
}

/// The caller could open more channels in the same SSH connection, so all of it ends.
fn end_ssh() -> io::Error {
    if let Some(server) = ssh_server() {
        let _ = sw8_platform::end(server);
    }
    io::Error::new(io::ErrorKind::PermissionDenied, "a login here was taken away")
}

/// The SSH connection can be older than the last removal of a login, and then its key may be gone. The second
/// is for the time between the check of the key and the start of the process.
fn may_be_gone(removed: Option<SystemTime>) -> bool {
    let (Some(removed), Some(server)) = (removed, ssh_server()) else { return false };
    !sw8_platform::started(server).is_ok_and(|start| start > removed + Duration::from_secs(1))
}

/// Serves one channel on stdin and stdout, for `sw8shop peer serve` at the other end of an SSH
/// connection. SSH has checked who calls.
pub fn serve(home: &Home, id: Uuid) -> io::Result<()> {
    // Not `Stdin`, because a wait for the descriptor does not see what is in its buffer.
    let (input, output) = sw8_platform::stdio()?;
    let removed = home.login_removed();
    let before = changed(&removed);
    if may_be_gone(before) {
        return Err(end_ssh());
    }
    let mut caller = Caller { source: input, before, removed };
    let output = Arc::new(Mutex::new(output));
    let send = |frame: &Frame| frame::write(&mut *output.lock().unwrap(), frame);

    let Some(hello) = frame::read(&mut caller)? else { return Ok(()) };
    let hello: Hello = hello.parse()?;
    if hello.protocol != PEER_PROTOCOL {
        let text = sw8_protocol::other_version(hello.protocol, PEER_PROTOCOL);
        return send(&Frame::json(&Answer::Refused(text.into())));
    }
    if hello.to.is_some_and(|to| to != id) {
        return send(&Frame::json(&Answer::WrongPeer));
    }
    send(&Frame::json(&Answer::Welcome { id }))?;

    // On the first channel of a link only heartbeats follow, and it keeps the connection open.
    let first = loop {
        match frame::read(&mut caller)? {
            None => return Ok(()),
            Some(frame) if is_heartbeat(&frame) => {}
            Some(frame) => break frame,
        }
    };
    let refuse = |code, message: String| send(&Frame::json(&Reply::Error(Error::new(code, message))));
    let mut daemon = match UnixStream::connect(home.daemon_socket()) {
        Ok(daemon) => daemon,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {
            return refuse(ErrorCode::NotRunning, "the daemon of that computer is not running".into());
        }
        Err(e) => return refuse(ErrorCode::Internal, format!("the daemon of that computer: {e}")),
    };
    let (mut answers, out) = (daemon.try_clone()?, output.clone());
    let back = thread::Builder::new().name("answers".into()).spawn(move || {
        let mut buffer = vec![0; 64 << 10];
        while let Ok(n @ 1..) = answers.read(&mut buffer) {
            if out.lock().unwrap().write_all(&buffer[..n]).is_err() {
                break;
            }
        }
        // The other thread waits for the caller and does not see this end.
        std::process::exit(0);
    })?;

    // The `Hello` of the client protocol. The daemon accepts nothing else here.
    frame::write(&mut daemon, &first)?;
    while let Some(frame) = frame::read(&mut caller)? {
        if is_heartbeat(&frame) {
            continue;
        }
        let passes = frame.kind == Kind::Bytes
            || match frame.parse::<Request>() {
                Ok(request) => passes(&request),
                Err(e) if frame.parse::<Method>().is_ok() => {
                    send(&Frame::json(&Reply::Error(client::not_understood(e))))?;
                    continue;
                }
                // On a stream, also one that a newer client has. The daemon ignores what it does not know.
                Err(_) => true,
            };
        if passes {
            frame::write(&mut daemon, &frame)?;
        } else {
            let message = "sw8shop on that computer does not allow this from another one";
            refuse(ErrorCode::InvalidRequest, message.into())?;
        }
    }
    // The daemon still answers what it has.
    daemon.shutdown(Shutdown::Write)?;
    let _ = back.join();
    Ok(())
}

/// What each `Request` has, and nothing else that a client sends.
#[derive(serde::Deserialize)]
struct Method {
    #[serde(rename = "method")]
    _method: String,
}

fn is_heartbeat(frame: &Frame) -> bool {
    frame.kind == Kind::Bytes && frame.payload.is_empty()
}
