//! The way to another computer: the OpenSSH of the system and the user's own settings for it.

use std::{
    collections::HashMap,
    io::{self, Read},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, channel},
    },
    thread,
    time::{Duration, Instant},
};
use sw8_platform::{Group, UnixStream, spawn_between};
use sw8_protocol::{
    client::{Lacks, is_host},
    peer::over_ssh,
};

/// For the last words of ssh after its connection ended.
const LAST_WORDS: Duration = Duration::from_millis(500);
/// The program on the other computer also writes there, without end. Only the start is shown.
const MOST_WORDS: usize = 4 << 10;

/// Nothing can ask the user, and nothing accepts a new host key. Options of the command line win over the
/// user's settings.
const UNATTENDED: [&str; 2] = ["BatchMode=yes", "StrictHostKeyChecking=yes"];
/// Nothing but our one command goes through the connection.
const ONLY_OURS: [&str; 6] = [
    "UpdateHostKeys=no",
    "ClearAllForwardings=yes",
    "PermitLocalCommand=no",
    "RemoteCommand=none",
    "ConnectTimeout=10",
    "LogLevel=ERROR",
];

/// Where the user connects with `ssh`. It must come from the user and never from the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshTarget {
    target: String,
    program: PathBuf,
}

impl SshTarget {
    /// An alias of the user's ssh settings, `user@host` or `ssh://user@host:port`. An IPv6 address
    /// goes without brackets and port, such as `me@fe80::1%en0`, because ssh takes no other form.
    pub fn new(target: &str) -> Result<SshTarget, String> {
        let target = target.trim();
        // ssh refuses other characters itself, but only when it connects, and the link would then
        // retry a target that can never work.
        let fits = |c: char| c.is_ascii_alphanumeric() || "._-@:/%".contains(c);
        // A user or host with a dash in front could become an option of a program that ssh starts.
        let option = target.split(['@', '/']).any(|part| part.starts_with('-'));
        if target.is_empty() || option || !target.chars().all(fits) {
            return Err(format!("{target:?} is not an ssh target, use for example me@studio.local"));
        }
        Ok(SshTarget { target: target.into(), program: "ssh".into() })
    }

    /// Another program instead of `ssh`, for tests without a network.
    #[doc(hidden)]
    pub fn with_program(self, program: PathBuf) -> SshTarget {
        SshTarget { program, ..self }
    }

    pub fn as_str(&self) -> &str {
        &self.target
    }

    /// Without a user and a port.
    pub fn host(&self) -> &str {
        let url = self.target.strip_prefix("ssh://");
        let at = url.unwrap_or(&self.target);
        let host = at.rsplit_once('@').map_or(at, |(_, host)| host);
        match url {
            Some(_) => host.split([':', '/']).next().unwrap_or(host),
            None => host,
        }
    }

    /// The user's settings for this target, by the names of `ssh -G`.
    fn settings(&self) -> HashMap<String, String> {
        let mut command = Command::new(&self.program);
        command.args(["-G", "--", &self.target]).stdin(Stdio::null()).stderr(Stdio::null());
        let out = sw8_platform::no_window(&mut command).output().map(|out| out.stdout).unwrap_or_default();
        let mut settings = HashMap::new();
        for line in String::from_utf8_lossy(&out).lines() {
            if let Some((key, value)) = line.split_once(' ')
                && value.trim() != "none"
            {
                settings.entry(key.into()).or_insert_with(|| value.trim().into());
            }
        }
        settings
    }

    /// The name under which `known_hosts` has the key of this target. Asks `ssh`.
    pub fn known_as(&self) -> Option<String> {
        known_as(&self.settings())
    }

    /// For each host the options with which `ssh` finds the same computer there: the user, the port and the
    /// host key stay those of the target. Empty when the user's settings go through a proxy, which only knows
    /// its own way. A host comes from the other computer, so one that is more than a name is left out.
    pub(crate) fn elsewhere(&self, hosts: &[String]) -> Vec<(String, Vec<String>)> {
        if hosts.is_empty() {
            return vec![];
        }
        let settings = self.settings();
        let (Some(own), Some(key)) = (settings.get("hostname"), known_as(&settings)) else { return vec![] };
        if settings.contains_key("proxycommand") || settings.contains_key("proxyjump") {
            return vec![];
        }
        let others = hosts.iter().filter(|host| is_host(host) && !host.eq_ignore_ascii_case(own));
        others
            .map(|host| (host.clone(), vec![format!("HostName={host}"), format!("HostKeyAlias={key}")]))
            .collect()
    }

    /// Runs `sw8shop peer serve` there, unattended.
    pub(crate) fn spawn(&self, options: &[String], stdin: UnixStream, stdout: UnixStream) -> io::Result<Ssh> {
        let mut command = Command::new(&self.program);
        // No terminal and no X11, and the agent of this computer helps only with the login.
        command.args(["-T", "-a", "-x"]);
        // The first value of an option counts.
        let ours = UNATTENDED.into_iter().chain(options.iter().map(String::as_str)).chain(ONLY_OURS);
        command.args(ours.flat_map(|option| ["-o", option]));
        command.args(["--", &self.target, &over_ssh("peer serve")]);
        command.stderr(Stdio::piped());
        // Its own group, so that a ProxyCommand ends with it.
        let mut child = spawn_between(&mut command, stdin, stdout)?;
        // It has `stdin` and `stdout`. With them we would never see the end of ssh.
        drop(command);

        let words = Arc::new(Mutex::new(vec![]));
        let (done, ended) = channel();
        let stderr = child.stderr.take();
        // Before the thread: from here on a drop ends the child.
        let ssh = Ssh { group: Group::of(child.id())?, child, words: words.clone(), ended, status: None };
        if let Some(mut stderr) = stderr {
            thread::Builder::new().name("ssh errors".into()).spawn(move || {
                let mut buffer = [0; 1024];
                while let Ok(n @ 1..) = stderr.read(&mut buffer) {
                    let mut words = words.lock().unwrap();
                    // It can talk on, but only the start counts.
                    let room = MOST_WORDS.saturating_sub(words.len());
                    words.extend(&buffer[..n.min(room)]);
                }
                let _ = done.send(());
            })?;
        }
        Ok(ssh)
    }
}

fn plain(words: &[u8]) -> String {
    String::from_utf8_lossy(words).trim().chars().filter(|c| *c == '\n' || !c.is_control()).collect()
}

fn known_as(settings: &HashMap<String, String>) -> Option<String> {
    let own = settings.get("hostname")?;
    Some(match (settings.get("hostkeyalias"), settings.get("port")) {
        (Some(alias), _) => alias.clone(),
        (None, Some(port)) if port != "22" => format!("[{own}]:{port}"),
        _ => own.clone(),
    })
}

/// A running `ssh`. The drop ends it and everything that it started here.
pub(crate) struct Ssh {
    child: Child,
    group: Group,
    words: Arc<Mutex<Vec<u8>>>,
    ended: Receiver<()>,
    status: Option<ExitStatus>,
}

impl Ssh {
    /// ssh found no computer. Only after `explain` or `ended`.
    pub fn found_nobody(&self) -> bool {
        const WORDS: [&str; 6] = [
            "Could not resolve hostname",
            "timed out",
            "No route to host",
            "Network is unreachable",
            "Host is down",
            "Can't assign requested address",
        ];
        let words = self.words.lock().unwrap();
        let words = String::from_utf8_lossy(&words);
        self.status.and_then(|status| status.code()) == Some(255) && WORDS.iter().any(|w| words.contains(w))
    }

    /// `why` with what ssh said.
    pub fn explain(&mut self, why: &str) -> String {
        self.ended();
        match plain(&self.words.lock().unwrap()) {
            words if words.is_empty() => why.into(),
            words => format!("{why}: {words}"),
        }
    }

    /// What the user must set up, with what ssh said. Only after `explain`.
    pub fn lacks(&self) -> Option<(Lacks, String)> {
        let words = plain(&self.words.lock().unwrap());
        let nobody = ["ssh: connect to host", "ssh: Could not resolve hostname"];
        let lacks = match self.status?.code()? {
            127 => Lacks::NotInstalled,
            255 if words.contains("IDENTIFICATION HAS CHANGED") => Lacks::HostKeyChanged,
            255 if words.contains("Host key verification failed") => Lacks::HostKey,
            255 if words.contains("Permission denied") => Lacks::Login,
            255 if self.found_nobody() || nobody.iter().any(|start| words.contains(start)) => Lacks::NoAnswer,
            // On Windows ssh does not say at LogLevel=ERROR that the port is closed.
            255 if words.is_empty() => Lacks::NoAnswer,
            _ => return None,
        };
        Some((lacks, words))
    }

    /// Waits a moment for the end of ssh. `None`: it still runs, or a signal ended it.
    pub fn ended(&mut self) -> Option<i32> {
        let end = Instant::now() + LAST_WORDS;
        let _ = self.ended.recv_timeout(LAST_WORDS);
        while self.status.is_none() && Instant::now() < end {
            self.status = self.child.try_wait().ok().flatten();
            thread::sleep(Duration::from_millis(5));
        }
        self.status?.code()
    }
}

impl Drop for Ssh {
    fn drop(&mut self) {
        if self.status.is_some() {
            // It ended by itself, and its pid can already belong to somebody else.
            return;
        }
        self.group.kill();
        let _ = self.child.wait();
    }
}
