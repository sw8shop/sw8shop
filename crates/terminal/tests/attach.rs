//! Runs `attach` in a real PTY. This test is the daemon and the user's terminal.
//! The attached process is this test binary again, with only the test `attached_process`.

#![cfg(unix)]

mod common;

use common::{SIZE, until};
use libghostty_vt::{
    Terminal,
    fmt::Formatter,
    mode::{Kind as ModeKind, Mode},
    screen::Screen,
};
use nix::{
    libc,
    pty::{Winsize, openpty},
    sys::{
        signal::{Signal, kill},
        termios::{LocalFlags, Termios, tcgetattr},
    },
    unistd::Pid,
};
use std::{
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{net::UnixListener, net::UnixStream, process::CommandExt},
    },
    process::{Child, Command},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use sw8_protocol::{
    Exit, Size,
    client::{Action, AttachMode, Event, Rejection},
    frame::{self, Frame, Kind},
};

#[test]
fn attached_process() {
    let Ok(socket) = std::env::var("SW8_TEST_ATTACH") else { return };
    let mode = match std::env::var("SW8_TEST_OBSERVE") {
        Ok(_) => AttachMode::Observe,
        Err(_) => AttachMode::Control,
    };
    println!("PID {}.", std::process::id());
    let end = sw8_terminal::attach(UnixStream::connect(socket).unwrap(), mode, SIZE);
    println!("END {end:?}");
}

struct User {
    dir: std::path::PathBuf,
    child: Child,
    master: File,
    slave: OwnedFd,
    before: Termios,
    seen: Arc<Mutex<Vec<u8>>>,
    daemon: UnixStream,
}

impl User {
    fn start(name: &str, observe: bool) -> User {
        let dir = std::path::PathBuf::from(format!("/tmp/sw8-a{}-{name}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let listener = UnixListener::bind(dir.join("s")).unwrap();
        let ws = Winsize { ws_row: SIZE.rows, ws_col: SIZE.cols, ws_xpixel: 0, ws_ypixel: 0 };
        let pty = openpty(&ws, None).unwrap();
        let before = tcgetattr(&pty.slave).unwrap();
        let io = || pty.slave.try_clone().unwrap();
        // The shell owns the session and stays: macOS closes the PTY when its owner ends.
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "\"$0\" attached_process --exact --nocapture; echo STATUS $?.; read wait"])
            .arg(std::env::current_exe().unwrap())
            .env("SW8_TEST_ATTACH", dir.join("s"))
            .stdin(io())
            .stdout(io())
            .stderr(io());
        if observe {
            cmd.env("SW8_TEST_OBSERVE", "1");
        }
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = cmd.spawn().unwrap();
        let (daemon, _) = listener.accept().unwrap();
        daemon.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let master = File::from(pty.master);
        let (mut reader, seen) = (master.try_clone().unwrap(), Arc::new(Mutex::new(vec![])));
        let all = seen.clone();
        thread::spawn(move || {
            let mut buf = [0; 65536];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                all.lock().unwrap().extend(&buf[..n]);
            }
        });
        let user = User { dir, child, master, slave: pty.slave, before, seen, daemon };
        until("raw mode", || !user.mode().local_flags.contains(LocalFlags::ICANON));
        user
    }
    fn mode(&self) -> Termios {
        tcgetattr(&self.slave).unwrap()
    }
    fn types(&mut self, keys: &[u8]) {
        self.master.write_all(keys).unwrap();
    }
    fn sends(&mut self, kind: Kind, payload: &[u8]) {
        frame::write(&mut self.daemon, &Frame { kind, payload: payload.to_vec() }).unwrap();
    }
    fn event(&mut self, event: Event) {
        frame::write(&mut self.daemon, &Frame::json(&event)).unwrap();
    }
    fn gets(&mut self) -> Option<Frame> {
        frame::read(&mut self.daemon).unwrap()
    }
    fn gets_size(&mut self, size: Size) {
        assert_eq!(self.gets().unwrap().parse::<Action>().unwrap(), Action::Resize { size });
    }
    fn sees(&self, text: &str) {
        until(text, || String::from_utf8_lossy(&self.seen.lock().unwrap()).contains(text));
    }
    /// The user's terminal, after everything that was printed.
    fn screen(&self) -> (Terminal<'static>, String) {
        let mut t = Terminal::new(SIZE.cols, SIZE.rows).unwrap();
        t.set_scrollback_max_bytes(Some(10_000_000)).unwrap();
        t.vt_write(&self.seen.lock().unwrap());
        let text = Formatter::new(&t).unwrap().format_alloc(None).unwrap().to_vec();
        (t, String::from_utf8(text).unwrap())
    }
    /// The process ended and the terminal is as before, whatever the program did with it.
    fn restored(self, end: &str) -> String {
        self.sees(end);
        self.sees("STATUS");
        let now = self.mode();
        assert_eq!(now.local_flags, self.before.local_flags);
        assert_eq!(now.input_flags, self.before.input_flags);
        assert_eq!(now.output_flags, self.before.output_flags);
        let (t, text) = self.screen();
        assert_eq!(t.active_screen().unwrap(), Screen::Primary);
        assert_eq!(t.kitty_keyboard_flags().unwrap().bits(), 0);
        for (mode, normal) in
            [(1, false), (6, false), (7, true), (25, true), (1003, false), (1006, false), (2004, false)]
        {
            assert_eq!(t.mode(Mode::new(mode, ModeKind::Dec)).unwrap(), normal, "mode {mode}");
        }
        assert!(t.cursor_style().unwrap().is_default());
        text
    }
}

impl Drop for User {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A full-screen program that changed every mode the test looks at, and did not finish a sequence.
const WILD: &[u8] = b"history\r\n\x1b[?1049h\x1b[>31u\x1b[?1;6;1003;1006;2004h\x1b[?7l\x1b[?25l\x1b[2;9r\x1b[31;1mWILD \x1b]2;open";

#[test]
fn keys_sizes_and_detach() {
    let mut u = User::start("keys", false);
    u.gets_size(SIZE);
    u.sends(Kind::Snapshot, WILD);
    u.sees("WILD");
    u.types("şık\x1b[5;5R\x1b[A".as_bytes());
    let mut typed = vec![];
    while typed.len() < "şık\x1b[A".len() {
        typed.extend(u.gets().unwrap().payload);
    }
    assert_eq!(typed, "şık\x1b[A".as_bytes(), "the cursor report is not for the program");

    let ws = Winsize { ws_row: 40, ws_col: 100, ws_xpixel: 0, ws_ypixel: 0 };
    assert_eq!(unsafe { libc::ioctl(u.master.as_raw_fd(), libc::TIOCSWINSZ as _, &ws) }, 0);
    u.gets_size(Size { cols: 100, rows: 40 });

    u.types(b"x\x1b[93;5u");
    assert_eq!(u.gets().unwrap().payload, b"x");
    assert_eq!(u.gets(), None, "detach closes the connection");
    let text = u.restored("END Ok(Detached)");
    assert!(text.contains("history") && !text.contains("WILD"), "{text}");
}

#[test]
fn the_end_of_the_program_and_of_the_daemon() {
    let mut u = User::start("exit", false);
    u.sends(Kind::Snapshot, WILD);
    u.sends(Kind::Bytes, b"\x07last");
    u.event(Event::Exited { exit: Exit { code: Some(3), signal: None } });
    u.restored("END Ok(Exited(Exit { code: Some(3), signal: None }))");

    let mut u = User::start("gone", false);
    u.sends(Kind::Snapshot, WILD);
    u.sees("WILD");
    u.daemon.shutdown(std::net::Shutdown::Both).unwrap();
    u.restored("END Ok(Disconnected)");
}

#[test]
fn signals_restore_the_terminal_first() {
    for (name, sig) in [("term", Signal::SIGTERM), ("hup", Signal::SIGHUP), ("int", Signal::SIGINT)] {
        let mut u = User::start(name, false);
        u.sends(Kind::Snapshot, WILD);
        u.sees("WILD");
        let seen = String::from_utf8_lossy(&u.seen.lock().unwrap()).into_owned();
        let pid = seen.split_once("PID ").unwrap().1.split_once('.').unwrap().0.parse().unwrap();
        kill(Pid::from_raw(pid), sig).unwrap();
        // This is how a shell reports the signal.
        u.restored(&format!("STATUS {}.", 128 + sig as i32));
    }
}

#[test]
fn an_observer_sends_nothing_and_a_lost_controller_stops() {
    let mut u = User::start("observe", true);
    u.types(b"abc\x1d");
    assert_eq!(u.gets(), None);
    u.restored("END Ok(Detached)");

    let mut u = User::start("lost", false);
    u.gets_size(SIZE);
    u.event(Event::ControlLost);
    u.sends(Kind::Bytes, b"still visible");
    u.sees("still visible");
    u.types(b"abc\x1d");
    assert_eq!(u.gets(), None);
    u.restored("END Ok(Detached)");
}

/// A query can be cut anywhere, also between a paint and the next output.
#[test]
fn the_users_terminal_sees_no_query() {
    for observe in [false, true] {
        let mut u = User::start(if observe { "ask-o" } else { "ask-c" }, observe);
        u.sends(Kind::Snapshot, b"one\x1b[1;2H\x1b[6");
        u.sends(Kind::Bytes, b"n[a");
        for byte in b"\x1b[6n\x1b]4;1;?\x1b\\b" {
            u.sends(Kind::Bytes, &[*byte]);
        }
        u.sends(Kind::Resync, b"two\x1b[");
        u.sends(Kind::Bytes, b"6nend]");
        u.sees("end]");
        let seen = u.seen.lock().unwrap().escape_ascii().to_string();
        assert!(!seen.contains("6n") && !seen.contains("4;1;?"), "{seen}");
        if !observe {
            u.gets_size(SIZE);
            u.types(b"\x1b[1;2R");
            assert_eq!(u.gets().unwrap().payload, b"\x1b[1;2R", "Shift-F3");
        }
        u.types(b"\x1d");
        u.restored("END Ok(Detached)");
    }
}

/// The user keeps their own scrollback and gets the history of the program once.
#[test]
fn snapshots_and_resyncs_on_the_users_screen() {
    let mut u = User::start("paint", false);
    let history: String = (0..50).map(|n| format!("line {n}.\r\n")).collect();
    u.sends(Kind::Snapshot, history.as_bytes());
    u.sends(Kind::Snapshot, b"for another client");
    u.sends(Kind::Bytes, b"live");
    u.sees("live");
    let (_, text) = u.screen();
    assert!(text.contains("running 1 test"), "what was there before stays: {text}");
    assert!(text.ends_with("line 49.\nlive"), "{text}");

    u.sends(Kind::Resync, [history.as_bytes(), b"again"].concat().as_slice());
    u.sees("again");
    let (_, text) = u.screen();
    assert!(text.ends_with("line 49.\nagain") && !text.contains("another"), "{text}");
    assert_eq!(text.matches("line 5.").count(), 1, "{text}");
    u.types(b"\x1d");
    u.restored("END Ok(Detached)");
}

const NOTICE: &str = "Input not sent: the conversation is not verified";

fn rejected(reason: Rejection, repaint: bool) -> Event {
    Event::Rejected { reason, repaint }
}

/// What the user can notice.
fn look(seen: &[u8]) -> String {
    let mut t = Terminal::new(SIZE.cols, SIZE.rows).unwrap();
    t.set_scrollback_max_bytes(Some(10_000_000)).unwrap();
    t.vt_write(seen);
    let modes = [1, 6, 7, 25, 69, 1003, 1006, 2004].map(|m| t.mode(Mode::new(m, ModeKind::Dec)).unwrap());
    let text = Formatter::new(&t).unwrap().format_alloc(None).unwrap().to_vec();
    format!(
        "{:?} cursor {:?} history {} modes {modes:?} insert {} keys {:?} style {:?} title {:?}\n{}",
        t.active_screen().unwrap(),
        (t.cursor_x().unwrap(), t.cursor_y().unwrap()),
        t.scrollback_rows().unwrap(),
        t.mode(Mode::INSERT).unwrap(),
        t.kitty_keyboard_flags().unwrap(),
        t.cursor_style().unwrap(),
        String::from_utf8_lossy(t.title().unwrap()),
        String::from_utf8(text).unwrap()
    )
}

/// The line is there for a moment. Then the screen is as if it had never been there.
#[test]
fn a_notice_leaves_no_trace() {
    let full = format!("{}\x1b[{};1H{}", "row\r\n".repeat(60), SIZE.rows, "x".repeat(SIZE.cols.into()));
    let wild = [WILD, b"\x07\x1b[4h\x1b[1;31"].concat();
    // The output is cut inside a sequence, a character and a title, and where the next one scrolls.
    // The last part is what the client itself keeps until the sequence is complete.
    std::thread::scope(|scope| {
        for (i, (screen, more, kept)) in [
            (&b"one\r\ntwo \x1b[3"[..], &b"1mred."[..], &b"\x1b[3"[..]),
            (b"one\r\n\xe4\xb8", b"\x8a more.", b""),
            (b"one\x1b]2;a ti", b"tle\x07more.", b""),
            (full.as_bytes(), b"wrapped\r\nmore.", b""),
            (&wild, b"mmore.", b"\x1b[1;31"),
        ]
        .into_iter()
        .enumerate()
        {
            // Each case waits for the whole notice, so they run at the same time.
            scope.spawn(move || {
                let mut u = User::start(&format!("notice{i}"), false);
                u.sends(Kind::Snapshot, b"before");
                u.sends(Kind::Resync, screen);
                let start = std::time::Instant::now();
                u.event(rejected(Rejection::Unconfirmed, true));
                u.sends(Kind::Resync, screen);
                u.sees(NOTICE);
                u.sends(Kind::Bytes, more);
                // The rest of the burst does not make it longer, or this would never end.
                until("the end of the notice", || {
                    u.event(rejected(Rejection::Unconfirmed, false));
                    let end = if i == 0 { "red." } else { "more." };
                    String::from_utf8_lossy(&u.seen.lock().unwrap()).contains(end)
                });
                assert!(start.elapsed() >= Duration::from_millis(1500), "{i}");
                let after = u.seen.lock().unwrap().clone();

                // Each paint starts with CAN: the snapshot, the resync, the one under the notice, the last one.
                // So this does not depend on how fast the computer is.
                let paints: Vec<usize> = (0..after.len()).filter(|at| after[*at] == 0x18).collect();
                assert_eq!(paints.len(), 4, "{i}");
                let before = &after[..paints[2]];
                let now = look(&after[..paints[3]]);
                assert!(now.trim_end().ends_with(NOTICE), "{i}: {now}");
                assert!(!now.contains("more.") && !now.contains("red."), "{i}: the output waits");
                let history =
                    |look: &str| look.split("history ").nth(1).unwrap().split(' ').next().unwrap().to_owned();
                assert_eq!(history(&now), history(&look(before)), "{i}");
                assert_eq!(look(&after), look(&[before, kept, more].concat()), "{i}");
                assert_eq!(String::from_utf8_lossy(&after).matches(NOTICE).count(), 1);
                u.types(b"\x1d");
                u.restored("END Ok(Detached)");
            });
        }
    });
}

#[test]
fn a_notice_ends_with_the_control_and_with_the_attach() {
    let mut u = User::start("taken", false);
    u.sends(Kind::Snapshot, b"");
    u.event(rejected(Rejection::Unconfirmed, true));
    u.sends(Kind::Resync, b"the screen");
    u.sees(NOTICE);
    let start = std::time::Instant::now();
    u.event(Event::ControlLost);
    u.sends(Kind::Bytes, b" goes on.");
    u.sees("goes on.");
    assert!(start.elapsed() < Duration::from_secs(1));
    let text = u.screen().1;
    assert!(text.contains("the screen goes on.") && !text.contains(NOTICE), "{text}");
    u.types(b"\x1d");
    u.restored("END Ok(Detached)");

    for (i, end) in ["END Ok(Detached)", "END Ok(Disconnected)"].into_iter().enumerate() {
        let mut u = User::start(&format!("away{i}"), false);
        u.sends(Kind::Snapshot, b"");
        u.event(rejected(Rejection::Unconfirmed, true));
        u.sends(Kind::Resync, b"the screen");
        u.sees(NOTICE);
        match i {
            0 => u.types(b"\x1d"),
            _ => u.daemon.shutdown(std::net::Shutdown::Both).unwrap(),
        }
        let text = u.restored(end);
        assert!(!text.contains(NOTICE), "{text}");
    }
}

/// Nobody gets a line that is not for them or that nobody would remove.
#[test]
fn no_notice_without_control_or_repaint() {
    let cases = [
        ("observer", true, vec![rejected(Rejection::Unconfirmed, true)]),
        ("other", false, vec![rejected(Rejection::NotController, true)]),
        ("old", false, vec![rejected(Rejection::Unconfirmed, false)]),
        ("late", false, vec![rejected(Rejection::Unconfirmed, true), Event::ControlLost]),
    ];
    for (name, observe, events) in cases {
        let mut u = User::start(name, observe);
        u.sends(Kind::Snapshot, b"");
        events.into_iter().for_each(|e| u.event(e));
        u.sends(Kind::Bytes, b"no repaint yet.");
        u.sees("no repaint yet.");
        u.sends(Kind::Resync, b"the screen");
        u.sends(Kind::Bytes, b" goes on.");
        u.sees("goes on.");
        assert!(!String::from_utf8_lossy(&u.seen.lock().unwrap()).contains("not sent"), "{name}");
        u.types(b"\x1d");
        u.restored("END Ok(Detached)");
    }
}
