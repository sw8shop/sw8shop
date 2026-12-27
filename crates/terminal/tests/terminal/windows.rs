use super::{
    Test,
    common::{SIZE, until},
    folder, own_program, spec,
};
use std::{
    collections::BTreeMap,
    env, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::mpsc,
    time::{Duration, Instant},
};
use sw8_platform::{UnixListener, UnixStream};
use sw8_protocol::{
    Exit, ProgramStatus, Size,
    client::{Action, AttachMode, Rejection},
    frame::{self, Frame, Kind},
};
use sw8_terminal::{Order, Output};
use windows_sys::Win32::{
    Foundation::WAIT_TIMEOUT,
    System::{
        Console::{
            CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent, GetConsoleMode, GetConsoleOutputCP,
            SetConsoleCtrlHandler,
        },
        Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    },
};

pub fn environment() -> BTreeMap<String, String> {
    let root = env::var("SystemRoot").unwrap();
    BTreeMap::from([
        ("Path".into(), format!(r"{root}\System32;{root}\System32\WindowsPowerShell\v1.0")),
        ("SystemRoot".into(), root),
        ("ONLY".into(), "this".into()),
    ])
}

pub fn alive(pid: i32) -> bool {
    // SAFETY: plain calls, and the handle is open while it is used.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid as u32);
        if process.is_null() {
            return false;
        }
        WaitForSingleObject(OwnedHandle::from_raw_handle(process).as_raw_handle(), 0) == WAIT_TIMEOUT
    }
}

impl Test {
    /// `E` is the escape character in it.
    fn ps(script: &str) -> Test {
        Test::run(&["powershell", "-NoProfile", "-Command", &format!("$E = [char]27; {script}")])
    }
    /// The pid that the program printed after `name=`.
    fn pid(&self, name: &str) -> i32 {
        self.text().split_once(name).unwrap().1.split_once('.').unwrap().0.parse().unwrap()
    }
}

#[test]
fn a_terminal_from_spawn_to_drop() {
    let mut t = Test::ps(
        "echo \"env=$env:ONLY,$env:USERNAME.\"; echo \"size=$([Console]::WindowWidth)x$([Console]::WindowHeight)\"; \
         [Console]::InputEncoding = [Console]::OutputEncoding = [Text.Encoding]::UTF8; \
         echo \"got=$([Console]::ReadLine())\"; [void][Console]::ReadLine(); \
         echo \"now=$([Console]::WindowWidth)x$([Console]::WindowHeight)\"; echo last; exit 7",
    );
    t.expect("size=80x24");
    assert!(t.text().contains("env=this,."), "{}", t.text());
    t.input("şık\r".as_bytes());
    t.expect("got=şık");
    let size = Size { cols: 100, rows: 30 };
    t.order(Order::Resize(size));
    assert_eq!(t.message(), Output::Resized(size));
    t.input(b"\r");
    assert_eq!(t.exit(), Exit { code: Some(7), signal: None });
    assert!(t.text().contains("now=100x30") && t.text().contains("last"), "{}", t.text());

    // Until the drop, the last screen stays.
    t.input(b"\r");
    t.order(Order::Resize(SIZE));
    assert_eq!(t.submit("LOST"), Some(Rejection::Ended));
    assert!(String::from_utf8(t.snapshot()).unwrap().contains("last"));
    t.drop_terminal();
}

#[test]
fn a_program_that_cannot_start_is_an_error() {
    let dir = folder();
    for (argv, cwd, text) in [
        (&["no-such-program"][..], None, "no-such-program"),
        (&["cmd"], Some(r"C:\no\such\folder"), r"C:\no\such\folder"),
        (&[], None, "empty"),
        (&["cmd", "/c", "a\0b"], None, "zero"),
    ] {
        let mut spec = spec(&dir, argv);
        spec.cwd = cwd.map_or(spec.cwd, Into::into);
        let Err(e) = sw8_terminal::spawn(spec, |_| {}) else { panic!("it started") };
        let e = e.to_string();
        assert!(e.starts_with("cannot start") && e.contains(text), "{e}");
    }
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn all_output_arrives_before_the_exit() {
    let mut t = Test::ps("[Console]::Write((1..20000) -join \"`r`n\"); exit 3");
    assert_eq!(t.exit().code, Some(3));
    let text = t.text();
    assert!(text.contains("\r\n10000\r\n") && text.contains("\r\n20000"), "{}", text.len());
}

/// The console of Windows would lose the status.
#[test]
fn status_and_title_pass_the_console() {
    let mut t = Test::ps(
        "[Console]::Write(\"hello $E]7501;state=blocked:kind=question$E\\$E]2;name$E\\\"); [void][Console]::ReadLine(); \
         [Console]::Write(\"$E]7501;state=idle$E\\\"); [void][Console]::ReadLine()",
    );
    let status = |state: &str, kind: Option<&str>| {
        Output::Status(Some(ProgramStatus { state: state.into(), kind: kind.map(Into::into) }))
    };
    assert_eq!(t.message(), status("blocked", Some("question")));
    until("the title", || t.title().as_deref() == Some("name"));
    t.input(b"\r");
    assert_eq!(t.message(), status("idle", None));
    t.input(b"\r");
    t.exit();
}

#[test]
fn ctrl_c_ends_a_program() {
    let mut t = Test::run(&["ping", "-n", "1000", "127.0.0.1"]);
    t.expect("TTL");
    t.input(b"\x03");
    // STATUS_CONTROL_C_EXIT
    assert_eq!(t.exit().code, Some(0xC000_013A_u32 as i32));
}

/// Its own console hears nothing when the one of the terminal closes.
const STUBBORN: &str = "$p = Start-Process ping '-n 1000 127.0.0.1' -WindowStyle Hidden -PassThru; echo \"job=$($p.Id).\"; echo ready;";

#[test]
fn terminate_leaves_nothing_behind() {
    let mut t = Test::ps(&format!("{STUBBORN} Start-Sleep 1000"));
    t.expect("ready");
    let job = t.pid("job=");
    assert!(alive(job) && alive(t.pid));
    let start = Instant::now();
    t.order(Order::Terminate { grace: Duration::from_millis(600) });
    t.exit();
    let took = start.elapsed().as_millis();
    assert!((600..3000).contains(&took), "the end comes after the grace time: {took} ms");
    assert!(!alive(job));
    t.drop_terminal();
}

#[test]
fn a_program_that_obeys_ends_before_the_grace_time() {
    let mut t = Test::ps("echo ready; Start-Sleep 1000");
    t.expect("ready");
    let start = Instant::now();
    t.order(Order::Terminate { grace: Duration::from_secs(60) });
    t.exit();
    assert!(start.elapsed().as_secs() < 8, "{:?}", start.elapsed());
}

/// The owner closes the console while the reader waits for the owner, and the console for the reader.
#[test]
fn a_flood_does_not_hold_up_the_end() {
    let dir = folder();
    let flood = "while (1) { [Console]::Write('x' * 8000) }";
    let (tx, outputs) = mpsc::channel();
    let terminal =
        sw8_terminal::spawn(spec(&dir, &["powershell", "-NoProfile", "-Command", flood]), move |o| {
            if let Output::Bytes(_) = o {
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = tx.send(o);
        })
        .unwrap();
    // More than the reads that may wait, so all of them wait and the pipe is full.
    for _ in 0..100 {
        outputs.recv_timeout(Duration::from_secs(30)).unwrap();
    }
    let start = Instant::now();
    terminal.order(Order::Terminate { grace: Duration::from_secs(60) });
    while !matches!(outputs.recv_timeout(Duration::from_secs(30)).unwrap(), Output::Exited(_)) {}
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    drop(terminal);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Background jobs survive a normal exit, as in any terminal, but not a termination after it.
#[test]
fn terminate_after_the_exit_covers_the_jobs() {
    let mut t = Test::ps(&format!("{STUBBORN} exit 0"));
    assert_eq!(t.exit().code, Some(0));
    let job = t.pid("job=");
    assert!(alive(job));
    t.order(Order::Terminate { grace: Duration::from_millis(100) });
    t.drop_terminal();
    until("the job to end", || !alive(job));
}

#[test]
#[ignore = "the program of the test below"]
fn wait_for_the_end() {
    let ending = sw8_platform::Ending::watch().unwrap();
    println!("ready");
    ending.wait();
    std::thread::sleep(Duration::from_millis(500));
    std::fs::write("closed", "").unwrap();
    std::process::exit(0);
}

/// Not on macOS: there no other thread may run before `watch`, and the test harness has one.
#[test]
fn a_program_can_do_something_when_its_terminal_ends() {
    let own = own_program("windows::wait_for_the_end");
    let mut t = Test::run(&own.split(' ').collect::<Vec<_>>());
    t.expect("ready");
    t.order(Order::Terminate { grace: Duration::from_secs(4) });
    t.exit();
    assert!(t.dir.join("closed").exists());
}

#[test]
#[ignore = "a program of the test below"]
fn pass_over_ctrl_c() {
    // SAFETY: a plain call.
    unsafe { SetConsoleCtrlHandler(None, 1) };
    println!("ready");
    std::thread::sleep(Duration::from_secs(2));
    std::process::exit(7);
}

#[test]
#[ignore = "the program of the test below"]
fn become_another() {
    let own = own_program("windows::pass_over_ctrl_c");
    let mut own = own.split(' ');
    panic!("{}", sw8_platform::become_program(std::process::Command::new(own.next().unwrap()).args(own)));
}

#[test]
fn ctrl_c_is_for_the_program_that_another_one_became() {
    let own = own_program("windows::become_another");
    let mut t = Test::run(&own.split(' ').collect::<Vec<_>>());
    t.expect("ready");
    t.input(b"\x03");
    assert_eq!(t.exit().code, Some(7), "{}", t.text());
}

#[test]
#[ignore = "the program of the tests below"]
fn attached_process() {
    if env::var_os("SW8_TEST_BREAK").is_some() {
        std::thread::spawn(|| {
            until("the order to break", || std::path::Path::new("break").exists());
            // SAFETY: a plain call. Every process of this console gets the event.
            unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, 0) };
        });
    }
    println!("BEFORE {}.", modes());
    let socket = env::var("SW8_TEST_ATTACH").unwrap();
    let end = sw8_terminal::attach(UnixStream::connect(socket).unwrap(), AttachMode::Control, SIZE);
    println!("END {end:?} AFTER {}.", modes());
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    println!("NEXT {}.", line.trim_end());
}

/// The modes of the console's input and output, and the code page of its output.
fn modes() -> String {
    let mode = |handle| {
        let mut mode = 0;
        // SAFETY: the handle is open.
        unsafe { GetConsoleMode(handle, &mut mode) };
        mode
    };
    // SAFETY: a plain call.
    let page = unsafe { GetConsoleOutputCP() };
    format!("{:x} {:x} {page}", mode(io::stdin().as_raw_handle()), mode(io::stdout().as_raw_handle()))
}

/// The test is the daemon. The console of the terminal is the user's.
fn attach_in_a_console(more: &[(&str, &str)]) -> (Test, UnixStream) {
    let dir = folder();
    let socket = dir.join("s");
    let listener = UnixListener::bind(&socket).unwrap();
    let own = own_program("windows::attached_process");
    let mut spec = spec(&dir, &own.split(' ').collect::<Vec<_>>());
    spec.env.insert("SW8_TEST_ATTACH".into(), socket.display().to_string());
    spec.env.extend(more.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    let t = Test::start(spec);
    let (mut daemon, _) = listener.accept().unwrap();
    daemon.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    // The console can report the same size again, and the daemon ignores it.
    gets_size(&mut daemon, SIZE);
    frame::write(&mut daemon, &Frame { kind: Kind::Snapshot, payload: WILD.into() }).unwrap();
    (t, daemon)
}

/// The next keys. `None`: the connection ended.
fn gets(daemon: &mut UnixStream) -> Option<Vec<u8>> {
    loop {
        let frame = frame::read(daemon).unwrap()?;
        if frame.kind == Kind::Bytes {
            return Some(frame.payload);
        }
    }
}

fn gets_size(daemon: &mut UnixStream, size: Size) {
    let frame = frame::read(daemon).unwrap().unwrap();
    assert_eq!(frame.parse::<Action>().unwrap(), Action::Resize { size });
}

const WILD: &[u8] = b"history\r\n\x1b[?1049h\x1b[?1;1003;1006;2004h\x1b[31mWILD";

impl Test {
    /// The screen and the history, as text.
    fn screen(&mut self) -> String {
        self.ids += 1;
        self.order(Order::Read { id: self.ids, lines: 100 });
        loop {
            if let Output::Text { id, text } = self.next()
                && id == self.ids
            {
                return text;
            }
        }
    }
}

#[test]
fn attach_takes_keys_and_sizes_and_gives_the_console_back() {
    let (mut t, mut daemon) = attach_in_a_console(&[]);
    t.expect("WILD");
    let keys = "şık😀\x1b[A";
    t.input(keys.as_bytes());
    let mut typed = vec![];
    while typed.len() < keys.len() {
        typed.extend(gets(&mut daemon).unwrap());
    }
    assert_eq!(String::from_utf8_lossy(&typed), keys);

    let size = Size { cols: 100, rows: 30 };
    t.order(Order::Resize(size));
    loop {
        let frame = frame::read(&mut daemon).unwrap().unwrap();
        if frame.parse::<Action>().unwrap() == (Action::Resize { size }) {
            break;
        }
    }

    t.input(b"x\x1d");
    assert_eq!(gets(&mut daemon).unwrap(), b"x");
    assert_eq!(gets(&mut daemon), None, "detach closes the connection");
    t.expect("Ok(Detached)");
    // The next line is for whoever reads it after the attach.
    t.input(b"next\r");
    assert_eq!(t.exit().code, Some(0));
    let text = t.screen();
    let modes = |name: &str| text.split_once(name).unwrap().1.split_once('.').unwrap().0.to_owned();
    assert_eq!(modes("BEFORE "), modes("AFTER "), "{text}");
    assert!(text.contains("NEXT next."), "{text}");
}

#[test]
fn ctrl_break_ends_the_attach_and_then_the_process() {
    let (mut t, _daemon) = attach_in_a_console(&[("SW8_TEST_BREAK", "1")]);
    t.expect("WILD");
    std::fs::write(t.dir.join("break"), "").unwrap();
    // STATUS_CONTROL_C_EXIT
    assert_eq!(t.exit().code, Some(0xC000_013A_u32 as i32));
    let text = t.screen();
    assert!(text.contains("history") && !text.contains("WILD") && !text.contains("AFTER"), "{text}");
}
