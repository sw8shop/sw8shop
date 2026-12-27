//! `sw8shop secret`. `run` runs an agent's command once with a secret of Secret store. The agent sees
//! only the command's output, with the value masked. Masking keeps a value out of a transcript by
//! accident; it does not stop a program of this account that wants the value. The other commands send
//! one action each, and `add`, `create`, `trust`, `accept`, `mode` and `delete` read a value or the vault
//! password hidden.

use anyhow::{Context, bail};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal::{disable_raw_mode, enable_raw_mode},
};
use serde_json::{Value, json};
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};
use sw8_platform::{Private, UnixStream, exit_code, pass_signals_to};
use sw8_protocol::{
    Home, ProjectId,
    client::{Reply, Request},
};

const MASK: &[u8] = b"***";

/// Answers the exit code of the command.
pub fn run(
    home: &Home,
    project: Option<String>,
    name: String,
    file: bool,
    command: Vec<String>,
) -> anyhow::Result<i32> {
    let (mut stream, _) = crate::connect(home)?;
    let project = crate::some_project(&mut stream, project)?;
    let input = json!({ "name": name, "command": command, "file": file });
    let given = action(home, project, "use", input)?;
    let value = serde_json::from_str::<Value>(&given)
        .ok()
        .and_then(|given| Some(given["value"].as_str()?.to_owned()));
    let value = value.context("Secret store gave no value")?;

    let mut child = Command::new(&command[0]);
    child.args(&command[1..]).stdout(Stdio::piped()).stderr(Stdio::piped());
    let folder = if file {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let folder = std::env::temp_dir().join(format!("sw8shop-secret-{}-{nanos}", std::process::id()));
        DirBuilder::new().private().create(&folder).with_context(|| folder.display().to_string())?;
        let path = folder.join(&name);
        let open = OpenOptions::new().write(true).create_new(true).private().open(&path);
        if let Err(e) = open.and_then(|mut written| written.write_all(value.as_bytes())) {
            let _ = fs::remove_dir_all(&folder);
            return Err(e).context(path.display().to_string());
        }
        child.env(&name, &path);
        Some(folder)
    } else {
        child.env(&name, &value);
        None
    };
    // The CLI outlives the command to delete the file and to log the end.
    pass_signals_to(0).context("a signal handler")?;
    let status = run_masked(child, &value);
    if let Some(folder) = folder {
        let _ = fs::remove_dir_all(folder);
    }
    let status = status.with_context(|| format!("cannot run {}", command[0]))?;
    let ran = json!({ "name": name, "command": command, "code": status.code() });
    if let Err(e) = action(home, project, "ran", ran) {
        eprintln!("sw8shop: Secret store did not log the end of the command: {e:#}");
    }
    Ok(exit_code(status))
}

/// An action of Secret store. Its input, which can hold a password or a value, is asked for once the
/// project is known.
pub fn act(
    home: &Home,
    project: Option<String>,
    action: &str,
    input: impl FnOnce() -> anyhow::Result<Value>,
) -> anyhow::Result<Option<Reply>> {
    let (mut stream, _) = crate::connect(home)?;
    let project = crate::some_project(&mut stream, project)?;
    call(&mut stream, project, action, input()?).map(Some)
}

/// Shows the user which vault it is and what the yes means, then asks for the password.
pub fn trust(home: &Home, project: Option<String>) -> anyhow::Result<Reply> {
    let (mut stream, _) = crate::connect(home)?;
    let project = crate::some_project(&mut stream, project)?;
    let list: Value = serde_json::from_str(&action(home, project, "list", json!({}))?)?;
    let Some(path) = list["unknown"].as_str() else {
        bail!("this project has no vault that waits for you");
    };
    // The names come from the file: escaped, because they could steer the terminal.
    let secrets = list["secrets"].as_array().into_iter().flatten();
    let names: Vec<_> = secrets
        .filter_map(|s| Some(format!("{} ({})", s["name"].as_str()?.escape_debug(), s["mode"].as_str()?)))
        .collect();
    eprintln!("The vault: {path}");
    eprintln!("Its secrets: {}", if names.is_empty() { "none".into() } else { names.join(", ") });
    eprintln!(
        "sw8shop does not know who made it. Whoever did can read every secret that you add. Use it only if \
         you made it, or if you trust the person who did."
    );
    let input = json!({ "password": hidden("The vault password")? });
    call(&mut stream, project, "trust", input)
}

fn call(stream: &mut UnixStream, project: ProjectId, action: &str, input: Value) -> anyhow::Result<Reply> {
    let run = Request::AddonRun {
        project: Some(project),
        addon: "secrets".into(),
        action: action.into(),
        release: None,
        input,
    };
    crate::call(stream, &run)
}

/// From a hidden prompt, or from stdin without its last newline when that is no terminal. Never from an
/// argument: the shell's history and `ps` show those.
pub fn hidden(prompt: &str) -> anyhow::Result<String> {
    let stdin = io::stdin();
    let text = if stdin.is_terminal() {
        eprint!("{prompt}: ");
        enable_raw_mode().context("the terminal")?;
        let line = unseen();
        let _ = disable_raw_mode();
        eprintln!();
        // What a shell gives for a program that Ctrl-C ended.
        line.context("the terminal")?.unwrap_or_else(|| std::process::exit(130))
    } else {
        io::read_to_string(stdin).context("stdin")?
    };
    // `echo` of Windows ends its line with both.
    let line = text.strip_suffix("\r\n").or_else(|| text.strip_suffix('\n'));
    Ok(line.unwrap_or(&text).to_owned())
}

/// The line that the user types, which the terminal does not show. `None`: Ctrl-C.
fn unseen() -> io::Result<Option<String>> {
    let mut line = String::new();
    loop {
        let Event::Key(key) = event::read()? else { continue };
        // AltGr is both of them on Windows.
        let control = key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT) == KeyModifiers::CONTROL;
        match key.code {
            _ if key.kind == KeyEventKind::Release => {}
            KeyCode::Enter => return Ok(Some(line)),
            KeyCode::Backspace => drop(line.pop()),
            KeyCode::Char('c') if control => return Ok(None),
            KeyCode::Char('u') if control => line.clear(),
            KeyCode::Char(c) if !control => line.push(c),
            _ => {}
        }
    }
}

/// A new connection each time: the command can run for hours.
fn action(home: &Home, project: ProjectId, action: &str, input: Value) -> anyhow::Result<String> {
    let (mut stream, _) = crate::connect(home)?;
    match call(&mut stream, project, action, input)? {
        Reply::AddonOutput(output) => Ok(output.stdout),
        _ => bail!("unexpected reply"),
    }
}

fn run_masked(mut command: Command, value: &str) -> io::Result<ExitStatus> {
    let mut child = command.spawn()?;
    pass_signals_to(child.id())?;
    let needles = needles(value);
    let (stdout, stderr) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    // A failed copy drops its pipe, so the command gets an error when it writes, not a full pipe.
    thread::scope(|scope| {
        scope.spawn(|| copy_masked(stderr, io::stderr(), &needles));
        let _ = copy_masked(stdout, io::stdout(), &needles);
    });
    let status = child.wait();
    // The pid is free again: a later signal must not reach whoever gets it next.
    pass_signals_to(0)?;
    status
}

/// The value and each of its lines, longest first, so the whole value masks as one.
fn needles(value: &str) -> Vec<Vec<u8>> {
    let mut needles: Vec<Vec<u8>> = value
        .lines()
        .chain([value])
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| n.as_bytes().to_vec())
        .collect();
    needles.sort_by_key(|needle| std::cmp::Reverse(needle.len()));
    needles.dedup();
    needles
}

/// Holds back the end of each read that could be the start of a value split by the next read.
fn copy_masked(mut from: impl Read, mut to: impl Write, needles: &[Vec<u8>]) -> io::Result<()> {
    let keep = needles.first().map_or(0, |longest| longest.len() - 1);
    let (mut held, mut chunk) = (Vec::new(), [0; 8192]);
    loop {
        let read = from.read(&mut chunk)?;
        held.extend_from_slice(&chunk[..read]);
        held = mask(&held, needles);
        let ready = if read == 0 { held.len() } else { held.len().saturating_sub(keep) };
        to.write_all(&held[..ready])?;
        to.flush()?;
        held.drain(..ready);
        if read == 0 {
            return Ok(());
        }
    }
}

fn mask(text: &[u8], needles: &[Vec<u8>]) -> Vec<u8> {
    let mut masked = Vec::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        match needles.iter().find(|needle| text[at..].starts_with(needle)) {
            Some(needle) => {
                masked.extend_from_slice(MASK);
                at += needle.len();
            }
            None => {
                masked.push(text[at]);
                at += 1;
            }
        }
    }
    masked
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that gives one piece per read, as a pipe can.
    struct Pieces(Vec<&'static [u8]>);

    impl Read for Pieces {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            let Some(piece) = (!self.0.is_empty()).then(|| self.0.remove(0)) else { return Ok(0) };
            into[..piece.len()].copy_from_slice(piece);
            Ok(piece.len())
        }
    }

    #[test]
    fn a_value_is_masked_also_where_a_read_splits_it() {
        let needles = needles("dummy-key\n  second-line  \n");
        let reads = Pieces(vec![b"a dum", b"my-ke", b"y b sec", b"ond-line c", b" dummy-key"]);
        let mut out = vec![];
        copy_masked(reads, &mut out, &needles).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "a *** b *** c ***");
        let mut out = vec![];
        copy_masked(Pieces(vec![b"dummy-ke"]), &mut out, &needles).unwrap();
        assert_eq!(out, b"dummy-ke");
    }
}
