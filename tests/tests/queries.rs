//! A program gets exactly one answer to a terminal query, no matter who is attached. The windows of
//! the clients answer every query that reaches them, as real terminals do.
//! On Windows the console of the system answers, so it runs on macOS only.
#![cfg(unix)]

use sw8_tests::{Instance, Journal, Pty, wait_for};

/// Row 1 with a column from 2 to 8 is special: the answer is also the code of F3 with a modifier.
const SHIFT_F3: &str = "\x1b[1;2R";
const QUERIES: [&str; 5] =
    ["\x1b[1;2H\x1b[6n", "\x1b[5;10H\x1b[6n", "\x1b]10;?\x1b\\", "\x1b]11;?\x1b\\", "\x1b]11;?\x07"];

/// An `ask` command. Each part is one write of the program.
fn ask<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let hex = |part: &str| part.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    parts.into_iter().fold("ask".into(), |line, part| line + " " + &hex(part))
}

/// What the program received for its ask number `n`, from its journal.
fn received(journal: &Journal, n: usize) -> String {
    let hex = wait_for("the program reports the answers", || journal.with_prefix("GOT ").get(n).cloned());
    let bytes = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap());
    String::from_utf8(bytes.collect()).unwrap()
}

/// Exactly one valid answer for each of `QUERIES`, in their order, and nothing else.
fn check(when: &str, got: &str) {
    let answers: Vec<&str> = got.split_inclusive(['R', '\x07', '\\']).collect();
    let valid = answers.len() == QUERIES.len()
        && answers[..2] == ["\x1b[1;2R", "\x1b[5;10R"]
        && is_color(answers[2], "10")
        && is_color(answers[3], "11")
        && is_color(answers[4], "11");
    assert!(valid, "{when}: the program asked {QUERIES:?} and got {answers:?}");
}

/// `OSC <code> ; rgb:hhhh/hhhh/hhhh`, with one to four digits for each color, and BEL or ST.
fn is_color(answer: &str, code: &str) -> bool {
    let text = answer.strip_prefix(&format!("\x1b]{code};rgb:"));
    let text = text.and_then(|t| t.strip_suffix('\x07').or_else(|| t.strip_suffix("\x1b\\")));
    text.is_some_and(|t| {
        let parts: Vec<&str> = t.split('/').collect();
        let digits = |p: &&str| (1..=4).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_hexdigit());
        parts.len() == 3 && parts.iter().all(digits)
    })
}

fn detach(mut client: Pty) {
    client.send("\x1d");
    assert_eq!(client.wait_exit(), 0);
}

#[test]
fn queries_before_the_first_attach() {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    sw8.start_fake_agent_with(50, &["--run", &ask(QUERIES)]);
    check("before the first attach", &received(&sw8.journal(), 0));
}

#[test]
fn queries_with_clients_and_after_the_detach() {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    let terminal = sw8.start_fake_agent(50);
    let journal = sw8.journal();

    let mut controller = sw8.attach(&terminal, &[]);
    controller.expect("TICK ");
    controller.send(&(ask(QUERIES) + "\r"));
    check("with a controller", &received(&journal, 0));

    let mut observer = sw8.attach(&terminal, &["--observe"]);
    observer.expect("TICK ");
    controller.send(&(ask(QUERIES) + "\r"));
    check("with a controller and an observer", &received(&journal, 1));

    // Each byte is its own write.
    let all = QUERIES.concat();
    controller.send(&(ask(all.split("").filter(|b| !b.is_empty())) + "\r"));
    check("in pieces", &received(&journal, 2));

    let go = sw8.home().0.join("go");
    controller.send(&format!("when {} {}\r", go.display(), ask(QUERIES)));
    wait_for("the program waits", || journal.with_prefix("WHEN").pop());
    detach(controller);
    detach(observer);
    wait_for("nobody is attached", || {
        let t = sw8.terminal();
        (!t.controlled && t.observers == 0).then_some(())
    });
    std::fs::write(&go, "").unwrap();
    check("after the detach", &received(&journal, 3));
}

/// The answer to a query at row 1, column 2 and this key are the same bytes. A key must arrive.
#[test]
fn shift_f3_is_a_key() {
    let sw8 = Instance::new();
    sw8.ok(&["project", "ls"]);
    let terminal = sw8.start_fake_agent(50);
    let journal = sw8.journal();
    let mut controller = sw8.attach(&terminal, &[]);
    controller.expect("TICK ");
    let mut observer = sw8.attach(&terminal, &["--observe"]);
    observer.expect("TICK ");

    for n in 0..3 {
        // `ask` without a query only listens. Between the rounds there is a real query.
        if n == 1 {
            controller.send(&(ask(QUERIES) + "\r"));
            received(&journal, n);
            continue;
        }
        controller.send("ask\r");
        let asked = n + 1;
        wait_for("the program listens", || (journal.with_prefix("ASKED").len() == asked).then_some(()));
        observer.send(SHIFT_F3);
        controller.send(SHIFT_F3);
        assert_eq!(received(&journal, n), SHIFT_F3, "round {n}: one key from the controller");
    }
}
