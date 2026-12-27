use super::{
    Test,
    common::{SIZE, until},
    folder, spec,
};
use libghostty_vt::{Terminal as Emulator, fmt::Formatter, screen::Screen};
use nix::libc;
use std::{
    collections::BTreeMap,
    os::fd::AsRawFd,
    time::{Duration, Instant},
};
use sw8_protocol::{Exit, ProgramStatus, Size, client::Rejection};
use sw8_terminal::{Order, Output};

pub fn environment() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into()),
        ("TERM".into(), "xterm-256color".into()),
        ("ONLY".into(), "this".into()),
    ])
}

pub fn alive(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

impl Test {
    fn sh(script: &str) -> Test {
        Test::run(&["/bin/sh", "-c", script])
    }
}

#[test]
fn a_terminal_from_spawn_to_drop() {
    let mut t = Test::sh(
        "echo env=$ONLY,$HOME. tty=$(tty); stty size; read line; echo got=$line; trap 'stty size' WINCH; \
         echo ready; while ! read line; do :; done; echo last; exit 7",
    );
    t.expect("24 80");
    assert!(t.text().contains("env=this,. tty=/dev/"), "{}", t.text());
    t.input("şık\r".as_bytes());
    t.expect("got=şık");
    t.expect("ready");

    let size = Size { cols: 100, rows: 30 };
    t.order(Order::Resize(size));
    assert_eq!(t.message(), Output::Resized(size));
    t.expect("30 100");
    t.input(b"\r");
    assert_eq!(t.exit(), Exit { code: Some(7), signal: None });
    assert!(t.text().ends_with("last\r\n"), "output comes before the exit: {}", t.text());

    // Until the drop, the last screen stays.
    t.input(b"\r");
    t.order(Order::Resize(SIZE));
    assert_eq!(t.submit("LOST"), Some(Rejection::Ended));
    assert!(String::from_utf8(t.snapshot()).unwrap().contains("last"));
    assert!(alive(t.pid), "a zombie keeps the pid");
    t.drop_terminal();
}

#[test]
fn a_program_that_cannot_start_is_an_error() {
    let dir = folder();
    for (argv, cwd, text) in [
        (&["/no/such/program"][..], None, "/no/such/program"),
        (&["sh"], Some("/no/such/folder"), "/no/such/folder"),
        (&[], None, "empty"),
    ] {
        let mut spec = spec(&dir, argv);
        spec.cwd = cwd.map_or(spec.cwd, Into::into);
        let Err(e) = sw8_terminal::spawn(spec, |_| {}) else { panic!("it started") };
        let e = e.to_string();
        assert!(e.starts_with("cannot start") && e.contains(text), "{e}");
    }
    std::fs::remove_dir(dir).unwrap();
}

/// `accept` on macOS leaves a socket without close-on-exec for a moment.
#[test]
fn the_program_gets_no_descriptor_of_the_daemon() {
    let file = std::fs::File::open("/dev/null").unwrap();
    // Safety: a plain copy of an open descriptor, without close-on-exec.
    let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 200) };
    assert!(fd >= 200);
    let mut t = Test::sh(&format!("[ -e /dev/fd/{fd} ] && echo open || echo closed"));
    t.exit();
    unsafe { libc::close(fd) };
    assert!(t.text().contains("closed"), "{}", t.text());
}

#[test]
fn signals_are_reported_and_all_output_arrives_first() {
    let mut t = Test::sh("seq 1 200000; kill -9 $$");
    assert_eq!(t.exit(), Exit { code: None, signal: Some(9) });
    let text = t.text();
    assert!(text.starts_with("1\r\n2\r\n") && text.ends_with("\r\n200000\r\n"));
    assert_eq!(text.lines().count(), 200_000);
}

/// Much input for a program that does not read must not delay other orders.
#[test]
fn a_program_that_does_not_read_never_blocks_the_terminal() {
    let mut t = Test::sh("stty raw -echo; echo ready; sleep 2; exit 3");
    t.expect("ready");
    for _ in 0..100 {
        t.input(&[b'a'; 60_000]);
    }
    let size = Size { cols: SIZE.cols + 1, ..SIZE };
    t.order(Order::Resize(size));
    assert_eq!(t.message(), Output::Resized(size), "before the program ended");
    assert_eq!(t.exit().code, Some(3));
}

#[test]
fn a_submission_is_taken_once_or_refused() {
    // It reads nothing until the file exists, then prints all input except the dots that fill it.
    let file = std::env::temp_dir().join(format!("sw8-go-{}", std::process::id()));
    let script = format!(
        "stty raw -echo; echo ready; head -c 3; until [ -e {0} ]; do sleep 0.05; done; rm {0}; \
         head -c 4194304 | tr -d .; echo empty; head -c 3; exit 4",
        file.display()
    );
    let mut t = Test::sh(&script);
    t.expect("ready");
    assert_eq!(t.submit("one"), None);
    t.expect("one");

    // Typed input fills the same queue. A block counts until the program has all of it.
    for _ in 0..4 {
        t.input(&[b'.'; 1 << 20]);
    }
    assert_eq!(t.submit("LOST"), Some(Rejection::NotReading));
    assert_eq!(t.submit("L"), Some(Rejection::NotReading), "not one byte fits");
    std::fs::write(&file, "").unwrap();
    t.expect("empty");
    assert_eq!(t.submit("two"), None);
    t.expect("two");
    assert_eq!(t.exit().code, Some(4));
    assert!(!t.text().contains('L') && t.text().matches("one").count() == 1, "{}", t.text());
}

/// What a client shows after a paint and the bytes that follow it.
fn shown(bytes: &[u8], size: Size) -> (Emulator<'static>, String) {
    let mut t = Emulator::new(size.cols, size.rows).unwrap();
    t.set_scrollback_max_bytes(Some(10_000_000)).unwrap();
    t.vt_write(bytes);
    let text = Formatter::new(&t).unwrap().format_alloc(None).unwrap().to_vec();
    (t, String::from_utf8(text).unwrap())
}

/// Nobody asks for the screen while the program asks its questions and changes it.
#[test]
fn a_snapshot_and_the_bytes_after_it_give_the_screen() {
    let script = r"
        stty raw -echo; read -r go; printf 'primary text\r\n\033]7501;state=working\033\\\033]7501;?\033\\'
        printf '\033[6n'; dd bs=1 count=6 2>/dev/null | od -An -c | tr -d ' \n' > answer
        printf '\033[?1049h\033[5;5Hfull screen\033[31'; touch painted
        read -r go; printf 'mred\033[0m'; read -r go; printf '\033[?1049lafter'; read -r go";
    let mut t = Test::sh(script);
    t.input(b"\n");
    until("the program", || t.dir.join("painted").exists());
    t.expect("full screen");
    assert_eq!(t.status, Some(ProgramStatus { state: "working".into(), kind: None }));
    let mut screen = t.snapshot();
    let (emulator, text) = shown(&screen, SIZE);
    assert_eq!(emulator.active_screen().unwrap(), Screen::Alternate);
    assert!(text.contains("full screen") && !text.contains("primary"), "{text}");

    // The escape sequence that was cut in two continues after the snapshot.
    t.bytes.clear();
    t.input(b"\n");
    t.expect("mred");
    let (_, text) = shown(&[&screen[..], &t.bytes].concat(), SIZE);
    assert!(text.contains("full screenred"), "{text}");
    t.input(b"\n");
    t.expect("after");
    screen.extend(&t.bytes);
    let (_, text) = shown(&screen, SIZE);
    assert!(text.contains("primary text\nafter"), "{text}");

    let answer = std::fs::read_to_string(t.dir.join("answer")).unwrap();
    assert!(answer.starts_with("033]7501"), "the terminal answers the program: {answer}");
    t.input(b"\n");
    t.exit();
}

#[test]
fn resize_and_status_come_in_order() {
    let mut t = Test::sh(
        r"printf 'hello \033]7501;state=blocked:kind=question\033\\'; read l; printf '\033]7501;state=idle\033\\'; read l",
    );
    let status = |state: &str, kind: Option<&str>| {
        Output::Status(Some(ProgramStatus { state: state.into(), kind: kind.map(Into::into) }))
    };
    assert_eq!(t.message(), status("blocked", Some("question")));
    assert!(t.text().starts_with("hello"), "{}", t.text());
    let size = Size { cols: 40, rows: 10 };
    t.order(Order::Resize(size));
    assert_eq!(t.message(), Output::Resized(size));
    t.input(b"\r");
    assert_eq!(t.message(), status("idle", None));
    t.input(b"\r");
    t.exit();
    assert!(String::from_utf8(t.snapshot()).unwrap().starts_with("hello"));
}

/// `set -m` gives every background job its own process group.
const STUBBORN: &str = "trap '' HUP TERM; set -m; sleep 1000 & echo job=$!.; \
    (sh -c 'kill -STOP $$; sleep 1000') & echo stopped=$!.; echo ready;";

fn jobs(text: &str) -> Vec<i32> {
    ["job=", "stopped="]
        .map(|name| text.split_once(name).unwrap().1.split_once('.').unwrap().0.parse().unwrap())
        .to_vec()
}

#[test]
fn terminate_leaves_nothing_behind() {
    let mut t = Test::sh(&format!("{STUBBORN} while :; do sleep 1; done"));
    t.expect("ready");
    let mut pids = jobs(&t.text());
    pids.push(t.pid);
    assert!(pids.iter().all(|p| alive(*p)), "{pids:?}");

    let start = Instant::now();
    t.order(Order::Terminate { grace: Duration::from_millis(600) });
    assert_eq!(t.exit(), Exit { code: None, signal: Some(9) });
    let took = start.elapsed().as_millis();
    assert!((600..3000).contains(&took), "SIGKILL comes after the grace time: {took} ms");
    assert!(pids[..2].iter().all(|p| !alive(*p)), "{pids:?}");
    t.drop_terminal();
}

#[test]
fn a_program_that_obeys_ends_before_the_grace_time() {
    let mut t = Test::sh("trap 'echo bye; exit 5' HUP TERM; echo ready; while :; do sleep 0.1; done");
    t.expect("ready");
    let start = Instant::now();
    t.order(Order::Terminate { grace: Duration::from_secs(60) });
    assert_eq!(t.exit(), Exit { code: Some(5), signal: None });
    assert!(start.elapsed().as_secs() < 5);
    assert!(t.text().contains("bye"));
}

/// Codex starts each command in its own session. Here the parent obeys at once, so its children
/// lose the only connection to the terminal while they still ignore the signals.
#[test]
fn terminate_covers_children_in_other_sessions() {
    let script = r#"exec perl -MPOSIX -e '$| = 1; if (!fork) { setsid; $SIG{HUP} = $SIG{TERM} = "IGNORE";
        my $p = fork; if ($p) { print "job=$$. stopped=$p.\n" } sleep 1000; } sleep 1000'"#;
    let mut t = Test::sh(script);
    t.expect("stopped=");
    t.expect(".\r\n");
    let pids = jobs(&t.text());
    assert!(pids.iter().all(|p| alive(*p)), "{pids:?}");
    t.order(Order::Terminate { grace: Duration::from_millis(300) });
    assert_eq!(t.exit(), Exit { code: None, signal: Some(1) });
    assert!(pids.iter().all(|p| !alive(*p)), "{pids:?}");
}

/// Background jobs survive a normal exit, as in any terminal, but not a termination after it.
#[test]
fn terminate_after_the_exit_covers_the_jobs() {
    let mut t = Test::sh(&format!("{STUBBORN} exit 0"));
    assert_eq!(t.exit().code, Some(0));
    let pids = jobs(&t.text());
    assert!(alive(pids[0]), "{pids:?}");
    t.order(Order::Terminate { grace: Duration::from_millis(100) });
    t.drop_terminal();
    until("the jobs to end", || pids.iter().all(|p| !alive(*p)));
}

#[test]
fn the_title_is_told_only_when_asked() {
    let script = r#"
        stty raw -echo
        step() { read -r go; printf "$1"; touch $2; }
        step '\033]2;fir' half; step 'st \303' letter; step '\237\007' whole
        step '\033]0;second\033\\' changed; step '\033]2;\007' cleared
        step '\033]2;valid\007' valid; step '\033]2;bad \377\007' invalid; step "\033]2;$(printf %01100d 0)\007" long; step '\033]2;last\007' last; step '\033c' reset
        read -r go"#;
    let mut t = Test::sh(script);
    let step = |t: &mut Test, file: &str, expected: Option<&str>| {
        t.input(b"\n");
        until(file, || t.dir.join(file).exists());
        // The terminal reads the output a moment after the program wrote it.
        until(file, || t.title().as_deref() == expected);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(t.title().as_deref(), expected, "{file}");
    };
    step(&mut t, "half", None);
    step(&mut t, "letter", None);
    step(&mut t, "whole", Some("first ß"));
    step(&mut t, "changed", Some("second"));
    step(&mut t, "cleared", None);
    step(&mut t, "valid", Some("valid"));
    // The emulator ignores it, as if the program had sent nothing.
    step(&mut t, "invalid", Some("valid"));
    step(&mut t, "long", None);
    step(&mut t, "last", Some("last"));
    step(&mut t, "reset", None);
    t.input(b"\n");
    t.exit();
}

/// As in a closed terminal window, what the program left loses the terminal. The job would write
/// forever if it kept it, and it can end before anybody looks.
#[test]
fn what_the_program_left_loses_the_terminal() {
    let mut t = Test::sh("(trap '' HUP; while echo x; do sleep 0.1; done) & echo job=$!.; exit 0");
    assert_eq!(t.exit().code, Some(0));
    let job: i32 = t.text().split_once("job=").unwrap().1.split_once('.').unwrap().0.parse().unwrap();
    t.drop_terminal();
    until("the job to end", || !alive(job));
}
