//! One PTY of macOS and the program in it. `conpty.rs` has the same names for Windows.

use crate::terminal::Spawn;
use nix::{
    libc,
    pty::{Winsize, openpty},
    sys::{
        signal::Signal,
        termios::{InputFlags, SetArg, tcgetattr, tcsetattr},
    },
};
use std::{
    fs::File,
    io,
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Command, Stdio},
};
use sw8_protocol::{Exit, Size};

pub struct Pty {
    master: File,
    /// Also the session id. The child stays a zombie until the owner thread ends, so the system
    /// cannot reuse this pid before.
    pub pid: i32,
    /// The living processes of the terminal at the last look.
    family: Vec<Process>,
}

fn winsize(size: Size) -> Winsize {
    Winsize { ws_row: size.rows, ws_col: size.cols, ws_xpixel: 0, ws_ypixel: 0 }
}

/// The error number alone does not show which call failed.
fn named(call: &str, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{call}: {e}"))
}

impl Pty {
    pub fn spawn(spec: &Spawn, size: Size) -> io::Result<Pty> {
        let pty = openpty(&winsize(size), None).map_err(|e| named("openpty", e.into()))?;
        for fd in [&pty.master, &pty.slave] {
            if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                return Err(named("fcntl", io::Error::last_os_error()));
            }
        }
        // Backspace in line mode must remove a whole UTF-8 character.
        let mut mode = tcgetattr(&pty.slave).map_err(|e| named("tcgetattr", e.into()))?;
        mode.input_flags.insert(InputFlags::IUTF8);
        tcsetattr(&pty.slave, SetArg::TCSANOW, &mode).map_err(|e| named("tcsetattr", e.into()))?;
        // The limit can be "unlimited", and the loop below makes one call for each descriptor.
        // Descriptors above this number are not realistic.
        let max_fd = match unsafe { libc::sysconf(libc::_SC_OPEN_MAX) } {
            n if n > 0 => n.min(65536) as i32,
            _ => 65536,
        };

        let mut cmd = Command::new(&spec.argv[0]);
        cmd.args(&spec.argv[1..])
            .env_clear()
            .envs(&spec.env)
            .current_dir(&spec.cwd)
            .stdin(Stdio::from(pty.slave.try_clone()?))
            .stdout(Stdio::from(pty.slave.try_clone()?))
            .stderr(Stdio::from(pty.slave));
        // Safety: only async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                // Ignored signals survive exec. A daemon started with `&` ignores SIGINT, and
                // then Ctrl-C would not work in the agent.
                for sig in 1..32 {
                    libc::signal(sig, libc::SIG_DFL);
                }
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                // macOS cannot accept a socket and set close-on-exec in one step, so a descriptor
                // of the daemon can be open without it for a moment.
                for fd in 3..max_fd {
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
                Ok(())
            });
        }
        let child = cmd.spawn()?;
        Ok(Pty { master: File::from(pty.master), pid: child.id() as i32, family: vec![] })
    }

    pub fn reader(&self) -> io::Result<File> {
        self.master.try_clone()
    }

    pub fn writer(&self) -> io::Result<File> {
        self.master.try_clone()
    }

    pub fn waiter(&self) -> io::Result<Waiter> {
        Ok(Waiter(self.pid))
    }

    pub fn resize(&self, size: Size) -> io::Result<()> {
        let ws = winsize(size);
        // Safety: the fd is open and `ws` outlives the call.
        match unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &ws) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// The pids of the terminal's processes that still live.
    pub fn alive(&mut self) -> Vec<i32> {
        family(self.pid, &mut self.family);
        self.family.iter().map(|p| p.0).collect()
    }

    /// Asks all processes of the terminal to end.
    pub fn soften(&mut self) {
        self.alive();
        // SIGCONT: a stopped process could not react to the others.
        for sig in [Signal::SIGHUP, Signal::SIGTERM, Signal::SIGCONT] {
            signal(&self.family, sig as i32);
        }
    }

    /// Ends all processes of the terminal.
    pub fn kill(&mut self) {
        self.alive();
        signal(&self.family, Signal::SIGKILL as i32);
    }
}

/// Waits for the program of a `Pty` on another thread.
pub struct Waiter(i32);

impl Waiter {
    /// Blocks until the child ends. Leaves the zombie for `reap`, see `Pty::pid`.
    pub fn wait(&self) -> io::Result<Exit> {
        loop {
            // Safety: `info` is plain data that waitid fills.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let options = libc::WEXITED | libc::WNOWAIT;
            let rc = unsafe { libc::waitid(libc::P_PID, self.0 as _, &mut info, options) };
            if rc == 0 {
                let status = unsafe { info.si_status() };
                return Ok(match info.si_code {
                    libc::CLD_EXITED => Exit { code: Some(status), signal: None },
                    _ => Exit { code: None, signal: Some(status) },
                });
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    pub fn reap(self) {
        // Safety: no memory is involved.
        unsafe { libc::waitpid(self.0, std::ptr::null_mut(), 0) };
    }
}

/// A pid and the start time of its process. Together they are safe against a reused pid.
type Process = (i32, u64);

/// Updates `known` to the living processes of a terminal: its session, and every descendant.
/// Codex, for example, gives each command its own session. Call this before the first signal:
/// when a parent is gone, nothing connects its child to the terminal any more.
fn family(sid: i32, known: &mut Vec<Process>) {
    // Pid 0 would mean the daemon itself.
    let pids = all_pids().into_iter().filter(|pid| *pid > 0);
    let all: Vec<(Process, i32)> = pids
        .map(|pid| {
            let (parent, start) = origin(pid).unwrap_or((0, 0));
            ((pid, start), parent)
        })
        .collect();
    known.retain(|k| all.iter().any(|(p, _)| p == k));
    loop {
        let more: Vec<Process> = all
            .iter()
            .filter(|(p, parent)| {
                // Safety: getsid only reads.
                let ours = unsafe { libc::getsid(p.0) } == sid || known.iter().any(|k| k.0 == *parent);
                ours && !known.contains(p)
            })
            .map(|(p, _)| *p)
            .collect();
        if more.is_empty() {
            return;
        }
        known.extend(more);
    }
}

fn signal(processes: &[Process], sig: i32) {
    for (pid, _) in processes {
        // Safety: no memory is involved. The process can be gone already, and that is fine.
        unsafe { libc::kill(*pid, sig) };
    }
}

fn all_pids() -> Vec<i32> {
    // Safety: without a buffer the call returns the number of processes.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) }.max(0) as usize;
    let mut pids = vec![0i32; count + 256];
    let bytes = (pids.len() * size_of::<i32>()) as i32;
    // Safety: the buffer has `bytes` bytes.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    pids.truncate(count.max(0) as usize);
    pids
}

/// The parent and the start time. `None` for a process of another user.
fn origin(pid: i32) -> Option<(i32, u64)> {
    // Safety: `info` is plain data, and the kernel fills at most `size` bytes of it.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (n == size).then(|| (info.pbi_ppid as i32, info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec))
}
