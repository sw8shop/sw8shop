//! Half of these tests play the daemon. The others use a real daemon and program from
//! `SW8SHOP_BIN` or `target/debug` of the workspace, in a home of their own.

use super::*;
use std::sync::atomic::AtomicU32;
use sw8_platform::UnixListener;
use sw8_protocol::{Home, client};

const SIZE: Size = Size { cols: 40, rows: 8 };
const OTHER: Size = Size { cols: 50, rows: 10 };

/// A home in a short folder: macOS limits the path of a socket.
struct Dir(Home);

impl Dir {
    fn new() -> Dir {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let short = if cfg!(windows) { std::env::temp_dir() } else { "/tmp".into() };
        let dir = short.join(format!("sw8-s{}-{n:03}", std::process::id()));
        std::fs::create_dir_all(dir.join("run")).unwrap();
        Dir(Home(dir))
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0.0);
    }
}

/// The window: it keeps the rows and takes only after a wake.
struct Window {
    session: Session,
    wakes: Receiver<()>,
    rows: BTreeMap<u16, Vec<Run>>,
    last: Changes,
    notices: Vec<String>,
    results: Vec<Submitted>,
}

impl Window {
    fn open(home: &Home, terminal: TerminalId, control: bool) -> Window {
        let mode = if control { AttachMode::Control } else { AttachMode::Observe };
        Window::open_as(home, terminal, mode)
    }
    fn open_as(home: &Home, terminal: TerminalId, mode: AttachMode) -> Window {
        let (tx, wakes) = mpsc::channel();
        let socket = home.daemon_socket();
        let connect = move || UnixStream::connect(socket);
        let session = Session::open(connect, terminal, mode, SIZE, move || {
            let _ = tx.send(());
        })
        .unwrap();
        let last = session.take();
        Window { session, wakes, rows: BTreeMap::new(), last, notices: vec![], results: vec![] }
    }
    fn update(&mut self, wait: Duration) -> bool {
        if self.wakes.recv_timeout(wait).is_err() {
            return false;
        }
        assert!(self.wakes.try_recv().is_err(), "one wake for each take");
        let mut c = self.session.take();
        if c.full {
            self.rows.clear();
        }
        self.rows.extend(std::mem::take(&mut c.lines));
        self.notices.extend(c.notice.take());
        self.results.extend(c.submitted.take());
        self.last = c;
        true
    }
    fn until(&mut self, what: &str, ok: impl Fn(&Window) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !ok(self) {
            let left = end.saturating_duration_since(Instant::now());
            assert!(self.update(left), "timeout: {what}\n{}\n{:?}", self.text(), self.last);
        }
    }
    fn sees(&mut self, text: &str) {
        self.until(text, |w| w.text().contains(text));
    }
    fn text(&self) -> String {
        let row = |runs: &Vec<Run>| {
            let mut line = String::new();
            let mut x = 0;
            for r in runs {
                line += &" ".repeat((r.x - x) as usize);
                line += &r.text;
                x = r.x + r.width;
            }
            line
        };
        self.rows.values().map(row).collect::<Vec<_>>().join("\n")
    }
    #[cfg(unix)]
    fn type_text(&self, text: &str) {
        self.session.text(text);
        self.session.key(press("Enter", "Enter"));
    }
}

fn press(code: &str, text: &str) -> Key {
    Key { code: code.into(), text: text.into(), shift: false, ctrl: false, alt: false, meta: false }
}

/// The daemon side of one attached session.
struct Daemon {
    _dir: Dir,
    stream: UnixStream,
}

impl Daemon {
    fn attached() -> (Daemon, Window) {
        let dir = Dir::new();
        let listener = UnixListener::bind(dir.0.daemon_socket()).unwrap();
        let mut window = Window::open(&dir.0, TerminalId::nil(), true);
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut d = Daemon { _dir: dir, stream };
        d.reads().parse::<Hello>().unwrap();
        d.sends(&Reply::Daemon(client::Daemon {
            own_project: None,
            notifications: true,
            discovery: true,
            start_at_login: None,
            protocol: sw8_protocol::CLIENT_PROTOCOL,
            version: "test".into(),
            pid: 1,
            generation: 1,
            projects: "/p".into(),
        }));
        let attach = d.reads().parse::<Request>().unwrap();
        assert_eq!(
            attach,
            Request::Attach { terminal: TerminalId::nil(), mode: AttachMode::Control, size: SIZE }
        );
        d.sends(&Reply::Attached(client::Terminal {
            id: TerminalId::nil(),
            project: TerminalId::nil(),
            argv: vec![],
            size: SIZE,
            child_pid: 1,
            status: None,
            controlled: true,
            observers: 0,
        }));
        d.paints(Kind::Snapshot, b"ready");
        window.sees("ready");
        (d, window)
    }
    fn reads(&mut self) -> Frame {
        frame::read(&mut self.stream).unwrap().expect("the session closed")
    }
    fn sends(&mut self, msg: &impl Serialize) {
        frame::write(&mut self.stream, &Frame::json(msg)).unwrap();
    }
    fn paints(&mut self, kind: Kind, bytes: &[u8]) {
        frame::write(&mut self.stream, &Frame { kind, payload: bytes.into() }).unwrap();
    }
    /// Nothing more comes from the session.
    fn hears_nothing(&mut self) {
        self.stream.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let e = frame::read(&mut self.stream).unwrap_err();
        assert!(matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut), "{e}");
        self.stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    }
}

#[test]
fn rows_styles_and_the_cursor() {
    let (mut d, mut w) = Daemon::attached();
    let text =
        "\x1b[H\x1b[2Jab\x1b[1;31mred\x1b[0m 上ş\r\n\x1b[48;2;1;2;3m  \x1b[0m  x\x1b[7m \x1b[0m   \x1b[6 q";
    d.paints(Kind::Bytes, text.as_bytes());
    w.until("the bar", |w| matches!(w.last.cursor, Some((_, _, Shape::Bar))));
    let run = |x, width, text: &str| Run { x, width, text: text.into(), ..Run::default() };
    let red = w.rows[&0][1].fg;
    assert!(red.is_some());
    assert_eq!(
        w.rows[&0],
        [
            run(0, 2, "ab"),
            Run { bold: true, fg: red, ..run(2, 3, "red") },
            run(5, 1, " "),
            run(6, 2, "上"),
            run(8, 1, "ş"),
        ]
    );
    let blue = Run { bg: Some([1, 2, 3]), ..run(0, 2, "  ") };
    assert_eq!(w.rows[&1], [blue, run(2, 3, "  x"), Run { inverse: true, ..run(5, 1, " ") }]);
    assert_eq!(w.last.cursor, Some((9, 1, Shape::Bar)));

    // Only what changed, and a repaint replaces everything.
    d.paints(Kind::Bytes, b"\x1b[5;1Hnew\x1b[?25l");
    assert!(w.wakes.recv_timeout(Duration::from_secs(5)).is_ok());
    let c = w.session.take();
    assert!(!c.full && c.cursor.is_none());
    assert_eq!(c.lines, [(4, vec![run(0, 3, "new")])]);
    d.sends(&Event::Resized { size: OTHER });
    d.paints(Kind::Resync, b"\x1b[?1049h\x1b[?2004hother");
    w.sees("other");
    assert_eq!((w.text().trim(), w.last.size, w.rows.len()), ("other", OTHER, 10));
    assert!(w.last.bracketed_paste);
}

#[test]
fn a_message_goes_out_once_and_gets_one_result() {
    let (mut d, mut w) = Daemon::attached();
    for (text, why) in [
        ("", "no text"),
        (" \n", "no text"),
        ("a\x1b[201~", "control"),
        ("a\rb", "control"),
        ("a\nb", "lines"),
    ] {
        let e = w.session.submit(text).unwrap_err();
        assert!(e.contains(why), "{text:?}: {e}");
    }
    assert!(w.session.submit(&"x".repeat(MOST_SUBMITTED)).unwrap_err().contains("limit"));

    assert_eq!(w.session.submit("hello ş"), Ok(1));
    assert!(w.session.submit("again").is_err(), "the first one is open");
    let got = d.reads().parse::<Action>().unwrap();
    assert_eq!(got, Action::Submit { seq: 1, text: "hello ş\r".into() });
    d.sends(&Event::Submitted { seq: 1, refused: None });
    w.until("accepted", |w| !w.results.is_empty());
    assert_eq!(w.results, [Submitted { id: 1, state: Outcome::Accepted, reason: None }]);

    d.paints(Kind::Bytes, b"\x1b[?2004h");
    w.until("paste mode", |w| w.last.bracketed_paste);
    assert_eq!(w.session.submit("a\r\n\tb"), Ok(2));
    let got = d.reads().parse::<Action>().unwrap();
    assert_eq!(got, Action::Submit { seq: 2, text: "\x1b[200~a\n\tb\x1b[201~\r".into() });
    d.sends(&Event::Submitted { seq: 2, refused: Some(Rejection::Unconfirmed) });
    w.until("refused", |w| w.results.len() == 2);
    assert_eq!(w.results[1].state, Outcome::Refused);
    assert!(w.results[1].reason.as_ref().unwrap().contains("confirmed"));

    // The connection ends without an answer.
    assert_eq!(w.session.submit("last"), Ok(3));
    d.reads();
    d.hears_nothing();
    d.stream.shutdown(Shutdown::Both).unwrap();
    w.until("the end", |w| w.last.offline.is_some() && w.results.len() == 3);
    assert_eq!(w.results[2].state, Outcome::Unknown);
    assert!(w.session.submit("after").is_err());
    w.session.text("after");
    w.until("a notice", |w| !w.notices.is_empty());
    assert!(w.text().contains("ready"), "the last screen stays");
}

#[test]
fn keys_follow_the_modes_of_the_program() {
    let (mut d, mut w) = Daemon::attached();
    let ctrl = |code, text| Key { ctrl: true, ..press(code, text) };
    let shift = |code, text| Key { shift: true, ..press(code, text) };
    let mut check = |w: &Window, key: Key, bytes: &[u8]| {
        w.session.key(key.clone());
        let got = d.reads().payload;
        assert_eq!(got.escape_ascii().to_string(), bytes.escape_ascii().to_string(), "{key:?}");
    };
    for (key, bytes) in [
        (press("KeyA", "a"), &b"a"[..]),
        (shift("KeyA", "A"), b"A"),
        (press("Semicolon", "ş"), "ş".as_bytes()),
        (shift("Digit1", "!"), b"!"),
        (press("Space", " "), b" "),
        (press("Enter", "Enter"), b"\r"),
        (press("Backspace", "Backspace"), b"\x7f"),
        (press("Tab", "Tab"), b"\t"),
        (shift("Tab", "Tab"), b"\x1b[Z"),
        (press("Escape", "Escape"), b"\x1b"),
        (press("ArrowUp", "ArrowUp"), b"\x1b[A"),
        (press("PageDown", "PageDown"), b"\x1b[6~"),
        (press("Delete", "Delete"), b"\x1b[3~"),
        (press("F5", "F5"), b"\x1b[15~"),
        (ctrl("KeyC", "c"), b"\x03"),
        (ctrl("KeyD", "d"), b"\x04"),
        (ctrl("ArrowLeft", "ArrowLeft"), b"\x1b[1;5D"),
    ] {
        check(&w, key, bytes);
    }
    // Nothing for a key that makes none, or for the window.
    w.session.key(shift("ShiftLeft", "Shift"));
    w.session.key(press("Quote", "Dead"));
    w.session.key(Key { meta: true, ..press("KeyC", "c") });
    w.session.text("é");
    check(&w, press("KeyB", "b"), "é".as_bytes());
    assert_eq!(d.reads().payload, b"b");

    d.paints(Kind::Bytes, b"\x1b[?1h\x1b[>1u\x1b[3 q");
    w.until("the modes", |w| matches!(w.last.cursor, Some((_, _, Shape::Underline))));
    let mut check = |key: Key, bytes: &[u8]| {
        w.session.key(key.clone());
        let got = d.reads().payload;
        assert_eq!(got.escape_ascii().to_string(), bytes.escape_ascii().to_string(), "{key:?}");
    };
    check(ctrl("KeyC", "c"), b"\x1b[99;5u");
    check(press("Escape", "Escape"), b"\x1b[27u");
    check(press("Enter", "Enter"), b"\r");
}

#[test]
fn silence_costs_nothing_and_a_flood_stays_small() {
    let (mut d, mut w) = Daemon::attached();
    while w.update(Duration::from_millis(300)) {}
    assert!(!w.update(Duration::from_secs(1)), "no wake without a change");

    // The window does not take. The session still reads everything and keeps one picture.
    for n in 0..20_000 {
        d.paints(Kind::Bytes, format!("line {n}\r\n").as_bytes());
    }
    d.paints(Kind::Bytes, b"end");
    w.sees("end");
    assert!(w.rows.len() <= SIZE.rows as usize);
    assert!(w.text().contains("line 19999"));
    w.session.scroll(-10, [0, 0]);
    w.sees("line 19985");
    assert_eq!(w.last.cursor, None);
    w.session.text("x");
    w.sees("end");
}

/// A wheel goes where the program asked, as in a terminal. Otherwise it moves the history.
#[test]
fn a_wheel_goes_where_the_program_asked() {
    let (mut d, mut w) = Daemon::attached();
    // A full screen with mouse reports, as the fullscreen renderer of Claude Code.
    d.paints(Kind::Bytes, b"\x1b[?1049h\x1b[?1000h\x1b[?1006hmouse");
    w.sees("mouse");
    w.session.scroll(-2, [4, 3]);
    assert_eq!(d.reads().payload, b"\x1b[<64;5;4M\x1b[<64;5;4M");
    w.session.scroll(1, [500, 500]);
    assert_eq!(d.reads().payload, format!("\x1b[<65;{};{}M", SIZE.cols, SIZE.rows).as_bytes());

    // A full screen without them that asked for arrow keys.
    d.paints(Kind::Bytes, b"\x1b[?1000l\x1b[?1007h\x1b[Harrows");
    w.sees("arrows");
    w.session.scroll(2, [0, 0]);
    assert_eq!(d.reads().payload, b"\x1b[B\x1b[B");

    // An observer sends nothing.
    d.paints(Kind::Bytes, b"\x1b[?1000h");
    d.sends(&Event::ControlLost);
    w.until("lost", |w| w.last.control == Control::Lost);
    w.session.scroll(-1, [0, 0]);
    d.hears_nothing();
}

/// A program that draws in one go shows no half picture, but it cannot freeze the window.
#[test]
fn a_drawing_is_shown_when_it_is_complete() {
    let (mut d, mut w) = Daemon::attached();
    while w.update(Duration::from_millis(100)) {}
    let sent = Instant::now();
    d.paints(Kind::Bytes, b"\x1b[?2026h\x1b[2J\x1b[Hhalf");
    // Only the limit shows the half one. A slow computer can only make the wait longer.
    while w.update(Duration::from_millis(100)) {
        assert!(!w.text().contains("half") || sent.elapsed() >= DRAWING, "{}", w.text());
    }
    d.paints(Kind::Bytes, b" whole\x1b[?2026l");
    w.sees("half whole");
    d.paints(Kind::Bytes, b"\x1b[?2026h forgotten");
    w.sees("forgotten");
}

#[test]
fn a_drop_never_waits() {
    let dir = Dir::new();
    // It accepts and never answers.
    let _listener = UnixListener::bind(dir.0.daemon_socket()).unwrap();
    for wait in [0, 100] {
        let w = Window::open(&dir.0, TerminalId::nil(), true);
        w.session.text("too early");
        thread::sleep(Duration::from_millis(wait));
        let at = Instant::now();
        let Window { session, wakes, .. } = w;
        drop(session);
        assert!(at.elapsed() < Duration::from_secs(1));
        while wakes.try_recv().is_ok() {}
    }
    let gone = Dir::new();
    let mut w = Window::open(&gone.0, TerminalId::nil(), true);
    w.until("no daemon", |w| w.last.offline.is_some());

    let (mut d, w) = Daemon::attached();
    drop(w.session);
    assert_eq!(frame::read(&mut d.stream).unwrap(), None, "detached");
}

/// On macOS only: their programs are a shell and what macOS has beside it.
#[cfg(unix)]
mod with_real_programs {
    use super::*;
    use std::{
        path::{Path, PathBuf},
        process::Command,
    };

    /// The built one. `fake-agent` is next to it.
    fn sw8shop() -> PathBuf {
        let bin = std::env::var_os("SW8SHOP_BIN").map_or_else(
            || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/sw8shop"),
            PathBuf::from,
        );
        // The daemon starts `fake-agent` in the project folder.
        std::path::absolute(bin).unwrap()
    }

    /// A real daemon with one program.
    struct Real {
        dir: Dir,
        bin: PathBuf,
        terminal: TerminalId,
    }

    impl Real {
        fn start(argv: &[&str]) -> Real {
            let mut real = Real { dir: Dir::new(), bin: sw8shop(), terminal: TerminalId::nil() };
            // Each daemon looks for an update, and a test must not ask the public source.
            std::fs::create_dir(real.dir.0.0.join("update")).unwrap();
            std::fs::write(real.dir.0.0.join("update/url"), "file:///no-source").unwrap();
            let root = real.dir.0.0.join("project");
            std::fs::create_dir(&root).unwrap();
            real.cli(&["project", "create", "demo", "--path", root.to_str().unwrap()]);
            real.cli(&["project", "on", "demo"]);
            let started = real.cli(&[&["terminal", "start", "--project", "demo", "--"], argv].concat());
            real.terminal = serde_json::from_str::<client::Terminal>(&started).unwrap().id;
            real
        }
        fn cli(&self, args: &[&str]) -> String {
            let out = Command::new(&self.bin)
                .arg("--json")
                .args(args)
                .env("SW8SHOP_HOME", &self.dir.0.0)
                .env_remove("SW8SHOP_TERMINAL")
                .output();
            let out = out.expect("build sw8shop first");
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap()
        }
        fn open(&self, control: bool) -> Window {
            Window::open(&self.dir.0, self.terminal, control)
        }
    }

    impl Drop for Real {
        fn drop(&mut self) {
            let _ =
                Command::new(&self.bin).args(["daemon", "stop"]).env("SW8SHOP_HOME", &self.dir.0.0).output();
        }
    }

    #[test]
    fn a_real_shell() {
        let real = Real::start(&[
            "/bin/sh",
            "-c",
            "echo before; while read -r l; do stty size; echo \"got <$l>\"; [ \"$l\" = end ] && exit 3; done",
        ]);
        let mut w = real.open(true);
        w.sees("before");
        assert_eq!(w.last.control, Control::Control);
        w.type_text("şık");
        w.sees("got <şık>");
        w.sees("8 40");
        w.session.resize(OTHER);
        w.until("the new size", |w| w.last.size == OTHER);
        assert!(w.session.submit("two\nlines").is_err());
        assert_eq!(w.session.submit("a message"), Ok(1));
        w.sees("got <a message>");
        w.sees("10 50");
        w.until("the answer", |w| !w.results.is_empty());
        assert_eq!(w.results[0].state, Outcome::Accepted);
        assert_eq!(w.text().matches("got <a message>").count(), 1);

        // Leaving keeps the program, and the next one gets the whole screen.
        drop(w);
        let mut w = real.open(true);
        w.sees("got <a message>");
        w.type_text("end");
        w.until("the end", |w| w.last.ended.is_some());
        assert_eq!(w.last.ended.as_deref(), Some("The program ended with code 3."));
        assert_eq!(w.last.offline, None);
        let mut w = real.open(true);
        w.until("nothing to open", |w| w.last.ended.is_some());
    }

    #[test]
    fn an_observer_only_watches_and_a_take_moves_the_control() {
        let real = Real::start(&["/bin/cat"]);
        let mut first = real.open(true);
        first.until("control", |w| w.last.control == Control::Control);
        let mut second = real.open(false);
        second.until("only a look", |w| w.last.control == Control::Observer);
        second.session.key(press("KeyX", "x"));
        second.until("a notice", |w| !w.notices.is_empty());
        assert!(second.session.submit("x").is_err() && second.session.paste("x").is_err());
        first.type_text("mine");
        second.sees("mine\nmine");
        assert_eq!(second.text().trim(), "mine\nmine");

        // Somebody else takes it.
        let mut taker = Window::open_as(&real.dir.0, real.terminal, AttachMode::Take);
        taker.until("control", |w| w.last.control == Control::Control);
        first.until("control is lost", |w| w.last.control == Control::Lost);
        first.session.text("x");
        first.until("a notice", |w| !w.notices.is_empty());
    }

    /// The fake agent prints every byte that it received.
    #[test]
    fn several_lines_arrive_as_one_paste() {
        let agent = sw8shop().with_file_name("fake-agent");
        let real = Real::start(&[agent.to_str().unwrap(), "--tick-ms", "1000000"]);
        let mut w = real.open(true);
        w.sees("READY");
        // It turns on bracketed paste and then listens.
        w.type_text("ask 1b5b3f3230303468");
        w.until("paste mode", |w| w.last.bracketed_paste);
        w.sees("ASKED");
        assert_eq!(w.session.submit("a\nb"), Ok(1));
        w.sees("GOT");
        let got = w.text().replace('\n', "");
        assert!(got.contains("GOT 1b5b3230307e610a621b5b3230317e0d"), "{got}");
    }
}
