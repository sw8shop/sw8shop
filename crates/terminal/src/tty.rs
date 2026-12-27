//! The user's terminal on macOS, for `attach`.

use crate::{
    attach::{Happened, RESET},
    terminal::start_thread,
};
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::{
        signal::{SaFlags, SigAction, SigHandler, SigSet, raise, sigaction},
        termios::{SetArg, Termios, cfmakeraw, tcgetattr, tcsetattr},
    },
};
use std::{
    fs::File,
    io::{self, IsTerminal, PipeWriter, Read, Write},
    os::fd::{AsFd, AsRawFd, IntoRawFd},
    sync::{
        atomic::{AtomicI32, Ordering},
        mpsc::Sender,
    },
    thread::{self, JoinHandle},
};
use sw8_protocol::Size;

pub use nix::sys::signal::Signal;

/// The user's terminal in raw mode. Drop restores it, also after an error or a panic.
pub struct Tty {
    input: File,
    pub output: File,
    saved: Termios,
}

impl Tty {
    pub fn raw() -> io::Result<Tty> {
        let (stdin, stdout) = (io::stdin(), io::stdout());
        if !stdin.is_terminal() || !stdout.is_terminal() {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "attach needs a terminal"));
        }
        let input = File::from(stdin.as_fd().try_clone_to_owned()?);
        let output = File::from(stdout.as_fd().try_clone_to_owned()?);
        let saved = tcgetattr(&input)?;
        let mut raw = saved.clone();
        cfmakeraw(&mut raw);
        let tty = Tty { input, output, saved };
        tcsetattr(&tty.input, SetArg::TCSAFLUSH, &raw)?;
        Ok(tty)
    }

    pub fn size(&self) -> Option<Size> {
        let mut ws: nix::libc::winsize = unsafe { std::mem::zeroed() };
        // Safety: the fd is open and the kernel fills `ws`.
        let rc = unsafe { nix::libc::ioctl(self.output.as_raw_fd(), nix::libc::TIOCGWINSZ as _, &mut ws) };
        (rc == 0 && ws.ws_col > 0 && ws.ws_row > 0).then_some(Size { cols: ws.ws_col, rows: ws.ws_row })
    }

    /// Sends what the user types until the result is dropped.
    pub fn read_keys(&self, events: Sender<Happened>) -> io::Result<KeyThread> {
        let (ended, end) = io::pipe()?;
        let mut input = self.input.try_clone()?;
        let thread = thread::Builder::new().name("keyboard".into()).spawn(move || {
            let mut buf = [0; 4096];
            loop {
                let mut fds = [
                    PollFd::new(input.as_fd(), PollFlags::POLLIN),
                    PollFd::new(ended.as_fd(), PollFlags::POLLIN),
                ];
                let ended = match poll(&mut fds, PollTimeout::NONE) {
                    Err(Errno::EINTR) => continue,
                    Ok(_) => fds[1].any() != Some(false),
                    Err(_) => true,
                };
                let event = match ended {
                    true => Happened::NoInput,
                    false => match input.read(&mut buf) {
                        Ok(n) if n > 0 => Happened::Typed(buf[..n].to_vec()),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        _ => Happened::NoInput,
                    },
                };
                let last = matches!(event, Happened::NoInput);
                if events.send(event).is_err() || last {
                    break;
                }
            }
        })?;
        Ok(KeyThread(Some((end, thread))))
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        // The program can have text below its cursor, so the next prompt starts under all of it.
        let _ = self.output.write_all(&[RESET, b"\x1b[999;1H\r\n"].concat());
        // Flush: late answers of the terminal must not become input of the shell.
        let _ = tcsetattr(&self.input, SetArg::TCSAFLUSH, &self.saved);
    }
}

/// Drop ends the thread, without reading more.
pub struct KeyThread(Option<(PipeWriter, JoinHandle<()>)>);

impl Drop for KeyThread {
    fn drop(&mut self) {
        if let Some((end, thread)) = self.0.take() {
            drop(end);
            let _ = thread.join();
        }
    }
}

/// SIGTERM and the others end the attach, SIGWINCH reports a new window size.
const SIGNALS: [Signal; 5] =
    [Signal::SIGWINCH, Signal::SIGTERM, Signal::SIGHUP, Signal::SIGINT, Signal::SIGQUIT];
static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(sig: nix::libc::c_int) {
    // Only async-signal-safe calls are allowed here.
    let sig = sig as u8;
    unsafe { nix::libc::write(SIGNAL_PIPE.load(Ordering::SeqCst), (&raw const sig).cast(), 1) };
}

fn handle_signals(handler: SigHandler) -> io::Result<()> {
    let action = SigAction::new(handler, SaFlags::SA_RESTART, SigSet::empty());
    for sig in SIGNALS {
        // Safety: the handler is `on_signal` or the default.
        unsafe { sigaction(sig, &action) }?;
    }
    Ok(())
}

/// Drop gives the signals their default action back.
pub struct Signals;

impl Signals {
    pub fn catch(events: Sender<Happened>) -> io::Result<Signals> {
        let (mut signals, pipe) = io::pipe()?;
        // Stays open until the process ends, because a handler can run at any time.
        SIGNAL_PIPE.store(pipe.into_raw_fd(), Ordering::SeqCst);
        start_thread("signals", move || {
            let mut sig = [0];
            while signals.read_exact(&mut sig).is_ok() {
                let event = match Signal::try_from(i32::from(sig[0])) {
                    Ok(Signal::SIGWINCH) => Happened::Resized,
                    Ok(sig) => Happened::Stopped(sig),
                    Err(_) => continue,
                };
                let _ = events.send(event);
            }
        })?;
        handle_signals(SigHandler::Handler(on_signal))?;
        Ok(Signals)
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        let _ = handle_signals(SigHandler::SigDfl);
    }
}

/// Ends the process the way the sender of the signal expects, once the terminal is restored.
pub fn end_by(sig: Signal) -> io::Error {
    match raise(sig) {
        Err(e) => e.into(),
        Ok(()) => io::Error::other(format!("ended by {sig}")),
    }
}
