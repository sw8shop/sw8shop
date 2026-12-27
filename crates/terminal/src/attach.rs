//! The attach client: the user's terminal on one end, an attached stream on the other.
//!
//! The daemon answers the queries of the program, so `Filter` takes them out of the output. Some
//! answers come without a query, for example to an image. `Keys` drops these.

use crate::{
    AttachEnd,
    filter::Filter,
    screen::Screen,
    tty::{self, Signals, Tty},
};
use std::{
    fs::File,
    io::{self, Write},
    net::Shutdown,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use sw8_platform::UnixStream;
use sw8_protocol::{
    Size,
    client::{Action, AttachMode, Event, Rejection},
    frame::{self, Frame, Kind},
};

/// An escape sequence can arrive in pieces. After this time it was the Esc key alone.
const ESC_WAIT: Duration = Duration::from_millis(50);
/// The daemon always reads. If it does not for this long, it hangs.
const SEND_WAIT: Duration = Duration::from_secs(5);
/// Output goes out in pieces, so a detach does not wait for a large frame on a slow line.
const PIECE: usize = 4096;
/// How long a notice covers the last row.
const NOTICE: Duration = Duration::from_millis(1500);
/// How often the screen thread looks whether the attach ended. On Windows a read does not wake
/// when the socket is shut down, only when the daemon closes its end.
const TICK: Duration = Duration::from_millis(100);
/// More output than this ends the notice early. Output held for the notice stays in memory.
const HELD: usize = 1 << 20;

/// Ends everything that a program can have turned on, without a full reset: that would delete
/// the user's scrollback. CAN ends an unfinished sequence. Each screen has its own kitty keyboard
/// flags, so both are visited. At the end the cursor is somewhere on the primary screen.
pub(crate) const RESET: &[u8] =
    b"\x18\x1b[?2026l\x1b[?1049h\x1b[=0;1u\x1b[?1049l\x1b[?1047l\x1b[?47l\x1b[=0;1u\x1b[>4;0m\
\x1b[4l\x1b[20l\x1b[?1l\x1b[?5l\x1b[?6l\x1b[?9l\x1b[?45l\x1b[?66l\x1b[?69l\
\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1016l\
\x1b[?2004l\x1b[?2031l\x1b[?2048l\x1b[?5522l\x1b[?7h\x1b[?25h\x1b[r\x1b[0 q\
\x1b[0m\x1b[0\"q\x1b(B\x1b)B\x1b*B\x1b+B\x0f\x1b]8;;\x1b\\\
\x1b]104\x1b\\\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\";

pub(crate) enum Happened {
    Typed(Vec<u8>),
    /// The user's terminal is gone.
    NoInput,
    /// The user's terminal has a new size.
    Resized,
    /// A signal such as SIGTERM, or Ctrl+Break on Windows: the attach ends, and then the process.
    Stopped(tty::Signal),
    ControlLost,
    Ended(io::Result<AttachEnd>),
}

/// Connects this process's terminal to an attached stream and restores it at the end, also before
/// a signal such as SIGTERM, or Ctrl+Break on Windows, ends the process.
/// The caller already sent `Request::Attach` and read `Reply::Attached`, which has the `size`.
pub fn attach(stream: UnixStream, mode: AttachMode, size: Size) -> io::Result<AttachEnd> {
    match watch(stream, mode, size)? {
        End::Normal(end) => Ok(end),
        End::Signal(sig) => Err(tty::end_by(sig)),
    }
}

enum End {
    Normal(AttachEnd),
    Signal(tty::Signal),
}

fn watch(stream: UnixStream, mode: AttachMode, size: Size) -> io::Result<End> {
    let (tx, happened) = mpsc::channel();
    // Dropped after `tty`, so that a signal never finds the terminal raw and without a handler.
    let _signals = Signals::catch(tx.clone())?;
    let tty = Tty::raw()?;
    stream.set_write_timeout(Some(SEND_WAIT))?;
    let keys = tty.read_keys(tx.clone())?;

    let stop = Arc::new(AtomicBool::new(false));
    let mut show = Show {
        out: tty.output.try_clone()?,
        stop: stop.clone(),
        size,
        live: false,
        filter: Filter::default(),
        control: mode != AttachMode::Observe,
        refused: None,
        notice: None,
    };
    let mut incoming = stream.try_clone()?;
    let screen = thread::Builder::new().name("screen".into()).spawn(move || {
        let end = show.run(&mut incoming, &tx);
        let _ = tx.send(Happened::Ended(end));
    })?;

    let end = keyboard(&stream, &tty, mode != AttachMode::Observe, &happened);
    // A line typed after the attach belongs to whoever reads stdin then.
    drop(keys);
    // The thread must be quiet before the terminal gets its old state back.
    stop.store(true, Ordering::SeqCst);
    let _ = stream.shutdown(Shutdown::Both);
    let _ = screen.join();
    end
}

/// Sends keys and window sizes until something ends the attach.
fn keyboard(
    mut stream: &UnixStream,
    tty: &Tty,
    mut control: bool,
    happened: &mpsc::Receiver<Happened>,
) -> io::Result<End> {
    let mut send = |frame: Frame| frame::write(&mut stream, &frame).is_ok();
    let resize = |size| Frame::json(&Action::Resize { size });
    // The window can have changed since the request. The same size changes nothing.
    if control && let Some(size) = tty.size() {
        send(resize(size));
    }
    let mut keys = Keys::default();
    loop {
        let event = if keys.waiting() {
            happened.recv_timeout(ESC_WAIT)
        } else {
            happened.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        let typed = match event {
            Ok(Happened::Typed(data)) => keys.read(&data),
            Err(RecvTimeoutError::Timeout) => keys.give_up(),
            Ok(Happened::Resized) => {
                if control && let Some(size) = tty.size() {
                    send(resize(size));
                }
                continue;
            }
            Ok(Happened::Stopped(sig)) => return Ok(End::Signal(sig)),
            Ok(Happened::ControlLost) => {
                control = false;
                continue;
            }
            Ok(Happened::Ended(end)) => return end.map(End::Normal),
            Ok(Happened::NoInput) | Err(RecvTimeoutError::Disconnected) => {
                return Ok(End::Normal(AttachEnd::Detached));
            }
        };
        let sent =
            !control || typed.data.is_empty() || send(Frame { kind: Kind::Bytes, payload: typed.data });
        if typed.detach {
            return Ok(End::Normal(AttachEnd::Detached));
        }
        if !sent {
            // The reason can be an exit that is still on its way to this loop.
            while let Ok(event) = happened.recv_timeout(ESC_WAIT) {
                if let Happened::Ended(end) = event {
                    return end.map(End::Normal);
                }
            }
            return Ok(End::Normal(AttachEnd::Disconnected));
        }
    }
}

/// Everything that goes from the daemon to the user's terminal.
struct Show {
    out: File,
    stop: Arc<AtomicBool>,
    /// The size of the program's terminal. For an observer the window can be different.
    size: Size,
    live: bool,
    filter: Filter,
    control: bool,
    /// What to tell with the next `Resync`.
    refused: Option<&'static str>,
    notice: Option<Notice>,
}

/// One line of ours covers the last row. The output waits, because it could scroll this line into
/// the user's scrollback.
struct Notice {
    until: Instant,
    /// Paints the whole screen as it was.
    screen: Vec<u8>,
    held: Vec<u8>,
}

fn explain(reason: Rejection) -> &'static str {
    match reason {
        Rejection::Unconfirmed => " Input not sent: the conversation is not verified ",
        Rejection::Stopping => " Input not sent: the agent stops ",
        Rejection::NotRecorded => " Input not sent: the daemon could not record it ",
        _ => " Input not sent ",
    }
}

/// False: nothing came until then.
fn readable(stream: &UnixStream, until: Instant) -> io::Result<bool> {
    let left = until.saturating_duration_since(Instant::now());
    // Rounded up, or the last part of a millisecond would be a busy loop.
    Ok(!left.is_zero() && sw8_platform::readable(&[stream], left + Duration::from_millis(1))?.is_some())
}

impl Show {
    fn run(&mut self, stream: &mut UnixStream, events: &Sender<Happened>) -> io::Result<AttachEnd> {
        let end = self.frames(stream, events);
        self.uncover()?;
        end
    }

    fn frames(&mut self, stream: &mut UnixStream, events: &Sender<Happened>) -> io::Result<AttachEnd> {
        loop {
            let (until, tick) = (self.notice.as_ref().map(|notice| notice.until), Instant::now() + TICK);
            if !readable(stream, until.map_or(tick, |until| until.min(tick)))? {
                if self.stop.load(Ordering::SeqCst) {
                    return Ok(AttachEnd::Disconnected);
                }
                if until.is_some_and(|until| until <= Instant::now()) {
                    self.uncover()?;
                }
                continue;
            }
            let Ok(Some(f)) = frame::read(stream) else { return Ok(AttachEnd::Disconnected) };
            if let Some(notice) = &mut self.notice
                && f.kind == Kind::Bytes
            {
                notice.held.extend(&f.payload);
                if notice.held.len() > HELD {
                    self.uncover()?;
                }
                continue;
            }
            // Every other frame that paints needs the real screen.
            if f.kind != Kind::Json {
                self.uncover()?;
            }
            match f.kind {
                Kind::Bytes => self.write(&f.payload)?,
                // The whole history goes into the user's scrollback, under what was there.
                Kind::Snapshot if !self.live => {
                    self.live = true;
                    let room = "\n".repeat(self.size.rows.into());
                    self.write(
                        &[RESET, b"\x1b[999;1H", room.as_bytes(), b"\x1b[H\x1b[J", &f.payload].concat(),
                    )?;
                }
                Kind::Snapshot => {}
                // Only the screen, or every resize would add the history once more.
                Kind::Resync => {
                    self.live = true;
                    let mut screen = Screen::new(self.size)?;
                    screen.write(&f.payload);
                    let paint = [RESET, b"\x1b[H\x1b[J", &screen.paint_without_history()?].concat();
                    match (self.refused.take(), screen.unfinished()) {
                        (Some(text), Some(unfinished)) => self.cover(text, paint, unfinished)?,
                        _ => self.write(&paint)?,
                    }
                }
                Kind::Json => match f.parse::<Event>()? {
                    Event::Resized { size } => self.size = size,
                    Event::ControlLost => {
                        (self.control, self.refused) = (false, None);
                        self.uncover()?;
                        let _ = events.send(Happened::ControlLost);
                    }
                    Event::Exited { exit } => return Ok(AttachEnd::Exited(exit)),
                    // The daemon promises a `Resync`. Until then nothing can restore the screen.
                    Event::Rejected { reason, repaint: true }
                        if self.control && reason != Rejection::NotController =>
                    {
                        self.refused = Some(explain(reason));
                    }
                    Event::Status { .. }
                    | Event::Rejected { .. }
                    | Event::Submitted { .. }
                    | Event::Unknown => {}
                },
            }
        }
    }

    /// Paints the screen and then one line over its last row. `unfinished` bytes at the end of the
    /// paint wait, because the line can only follow a complete sequence.
    fn cover(&mut self, text: &str, screen: Vec<u8>, unfinished: usize) -> io::Result<()> {
        self.write(&screen[..screen.len() - unfinished])?;
        let Size { cols, rows } = self.size;
        // All of this also ends with the next paint: wrap, insert, margins, cursor and colors.
        let line = format!(
            "\x1b[?7l\x1b[4l\x1b[?6l\x1b[?69l\x1b[?25l\x1b]8;;\x1b\\\x1b(B\x0f\x1b[{rows};1H\x1b[0m\x1b[2K\x1b[7m{:.*}\x1b[0m",
            usize::from(cols),
            text
        );
        self.out.write_all(line.as_bytes())?;
        self.notice = Some(Notice { until: Instant::now() + NOTICE, screen, held: vec![] });
        Ok(())
    }

    /// Also when the attach ends, so the line does not stay in the user's terminal.
    fn uncover(&mut self) -> io::Result<()> {
        let Some(notice) = self.notice.take() else { return Ok(()) };
        let screen = self.filter.read(&notice.screen);
        self.out.write_all(&screen)?;
        self.write(&notice.held)
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        // Also a paint: it can end with the start of a query.
        for piece in self.filter.read(data).chunks(PIECE) {
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            self.out.write_all(piece)?;
        }
        Ok(())
    }
}

/// Splits what the user's terminal sends into keys, the detach key and answers to queries.
#[derive(Default)]
struct Keys {
    /// The start of a sequence whose end did not arrive yet.
    rest: Vec<u8>,
}

#[derive(Default, Debug, PartialEq)]
struct Typed {
    data: Vec<u8>,
    detach: bool,
}

impl Keys {
    fn waiting(&self) -> bool {
        !self.rest.is_empty()
    }

    /// Nothing followed, so these bytes are keys: Esc alone, or Alt with `[`.
    fn give_up(&mut self) -> Typed {
        Typed { data: std::mem::take(&mut self.rest), detach: false }
    }

    /// Keys after the detach key are lost on purpose.
    fn read(&mut self, data: &[u8]) -> Typed {
        self.rest.extend(data);
        let all = std::mem::take(&mut self.rest);
        let mut typed = Typed::default();
        let mut at = 0;
        while at < all.len() {
            let Some(len) = sequence(&all[at..]) else {
                self.rest = all[at..].to_vec();
                break;
            };
            let one = &all[at..at + len];
            if is_detach(one) {
                typed.detach = true;
                break;
            }
            if !is_answer(one) {
                typed.data.extend(one);
            }
            at += len;
        }
        typed
    }
}

/// The length of the first key or sequence. `None`: its end is missing.
fn sequence(b: &[u8]) -> Option<usize> {
    if b[0] != 0x1b {
        return Some(1);
    }
    match b.get(1)? {
        b'[' => b[2..].iter().position(|c| (0x40..=0x7e).contains(c)).map(|end| end + 3),
        b'O' => (b.len() > 2).then_some(3),
        // Strings end with BEL or ESC \.
        b']' | b'P' | b'_' => (2..b.len()).find_map(|i| match b[i] {
            0x07 => Some(i + 1),
            b'\\' if i > 2 && b[i - 1] == 0x1b => Some(i + 1),
            _ => None,
        }),
        0x1b => Some(1),
        _ => Some(2),
    }
}

/// Ctrl-] as a byte, as `CSI 93;5u` (kitty) or as `CSI 27;5;93~` (xterm).
fn is_detach(seq: &[u8]) -> bool {
    if seq == [0x1d] {
        return true;
    }
    let Some((params, last)) = csi(seq) else { return false };
    // Caps Lock and Num Lock can be on. Nothing else may be pressed together with Ctrl.
    let ctrl = |mods: &str| mods.parse::<u32>().is_ok_and(|m| m > 0 && (m - 1) & !(64 | 128) == 4);
    let fields: Vec<&str> = params.split(';').collect();
    match (last, &fields[..]) {
        (b'u', [key, mods, ..]) => {
            let (mods, event) = mods.split_once(':').unwrap_or((mods, "1"));
            // 3 is the release of the key.
            key.split(':').next() == Some("93") && ctrl(mods) && event != "3"
        }
        (b'~', ["27", mods, "93"]) => ctrl(mods),
        _ => false,
    }
}

/// An answer that the program gets from the daemon. The daemon cannot know the user's
/// clipboard, so that answer goes to the program.
fn is_answer(seq: &[u8]) -> bool {
    if let Some((params, last)) = csi(seq) {
        return match last {
            b'c' | b't' => true,
            b'n' => !params.starts_with("?997"),
            b'y' => params.ends_with('$'),
            b'u' => params.starts_with('?'),
            // `CSI 1;2R` is Shift-F3: nobody asked this terminal for its cursor.
            b'R' => match params.split_once(';') {
                Some(("1", mods)) => !mods.parse::<u32>().is_ok_and(|m| (2..=8).contains(&m)),
                other => other.is_some(),
            },
            _ => false,
        };
    }
    match seq {
        [0x1b, b'P' | b'_', _, ..] => true,
        [0x1b, b']', rest @ ..] => {
            [&b"4;"[..], b"10;", b"11;", b"12;", b"21;", b"7501;"].iter().any(|code| rest.starts_with(code))
        }
        _ => false,
    }
}

fn csi(seq: &[u8]) -> Option<(&str, u8)> {
    let (last, params) = seq.strip_prefix(b"\x1b[")?.split_last()?;
    Some((std::str::from_utf8(params).ok()?, *last))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(parts: &[&[u8]]) -> Typed {
        let mut keys = Keys::default();
        let mut all = Typed::default();
        for p in parts {
            let t = keys.read(p);
            all.data.extend(t.data);
            all.detach |= t.detach;
        }
        all
    }

    #[test]
    fn every_form_of_the_detach_key() {
        for key in [
            &b"\x1d"[..],
            b"\x1b[93;5u",
            b"\x1b[93;5:1u",
            b"\x1b[93::93;69u",
            b"\x1b[93;133:2u",
            b"\x1b[27;5;93~",
        ] {
            let input = [b"ab", key, b"cd"].concat();
            assert_eq!(read(&[&input]), Typed { data: b"ab".into(), detach: true }, "{key:?}");
            // One byte at a time, as a slow line delivers it.
            let bytes: Vec<&[u8]> = input.chunks(1).collect();
            assert!(read(&bytes).detach, "{key:?}");
        }
        for key in [&b"]"[..], b"\x1b[93u", b"\x1b[93;5:3u", b"\x1b[93;7u", b"\x1b[92;5u", b"\x1b[27;5;92~"] {
            assert_eq!(read(&[key]), Typed { data: key.into(), detach: false });
        }
    }

    #[test]
    fn answers_are_dropped_and_keys_are_kept() {
        for answer in [
            &b"\x1b[12;40R"[..],
            b"\x1b[1;1R",
            b"\x1b[?62;22c",
            b"\x1b[>1;10;0c",
            b"\x1b[0n",
            b"\x1b[?2026;2$y",
            b"\x1b[?0u",
            b"\x1b[8;24;80t",
            b"\x1bP>|ghostty 1.2\x1b\\",
            b"\x1b_Gi=31;OK\x1b\\",
            b"\x1b]4;1;rgb:00/00/00\x07",
            b"\x1b]11;rgb:0/0/0\x07",
            b"\x1b]7501;?:states=idle\x1b\\",
        ] {
            assert_eq!(read(&[b"a", answer, b"b"]).data, b"ab", "{answer:?}");
        }
        let keys = "şü\x1b[A\x1bOP\x1bx\x1b\x1b[B\x1b[1;2R\x1b[97;5u\x1b[<0;3;4M\x1b[I\x1b[200~p\x1b[201~\x1b]52;c;YQ==\x07";
        assert_eq!(read(&[keys.as_bytes()]).data, keys.as_bytes());
    }

    #[test]
    fn a_lone_escape_is_a_key_after_the_wait() {
        let mut keys = Keys::default();
        assert_eq!(keys.read(b"a\x1b").data, b"a");
        assert!(keys.waiting());
        assert_eq!(keys.give_up().data, b"\x1b");
        assert!(!keys.waiting());
    }
}
