//! Whether a command line is one plain call of `sw8shop` that runs without a question.

use std::path::Path;

/// The shell that runs a line.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    /// Also Git Bash on Windows.
    Posix,
    PowerShell,
}

/// The line to run without a question in place of `line`: a single call of `sw8shop` that `free`, the list of
/// `Ask::free`, allows, with `program`, which is `Ask::program`, in place of the word `sw8shop`. A
/// line that has it already stays as it is.
/// An approved line runs outside the CLI's sandbox, so for whatever could run something else, or is not surely
/// readable, there is none, and the CLI asks as usual.
/// There is none for cmd. It refuses the line for PowerShell.
pub fn free_line(line: &str, free: &[Vec<String>], program: &Path, shell: Shell) -> Option<String> {
    let program = program.to_str()?;
    let line = line.trim_matches(BLANK);
    // They would end the quotes. PowerShell takes curly ones for straight ones.
    if program.contains(['\'', '\0', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}']) {
        return None;
    }
    let call = match shell {
        Shell::Posix if cfg!(windows) => format!("'{}'", program.replace('\\', "/")),
        Shell::Posix => format!("'{program}'"),
        Shell::PowerShell => format!("& '{program}'"),
    };
    let rest = match line.strip_prefix(&call) {
        Some(rest) if rest.starts_with([' ', '\t']) => rest,
        _ => {
            let (first, rest) = word(line, shell)?;
            (first == "sw8shop").then_some(rest)?
        }
    };
    let words = words(rest, shell)?;
    free.iter().any(|entry| allows(entry, &words)).then(|| format!("{call}{rest}"))
}

/// An entry names the first words of a command line. One with a `*` names all of its words, and `*` stands for
/// any word that is no option. No word of a line has a `*`, so a program of an earlier version of this crate
/// allows nothing for such an entry.
fn allows(entry: &[String], words: &[String]) -> bool {
    if !entry.iter().any(|one| one == "*") {
        return !entry.is_empty() && words.starts_with(entry);
    }
    let fits = |(one, word): (&String, &String)| one == word || (one == "*" && !word.starts_with('-'));
    entry.len() == words.len() && entry.iter().zip(words).all(fits)
}

const BLANK: [char; 4] = [' ', '\t', '\r', '\n'];

/// The words after the program, or `None` when the line runs something else too.
fn words(line: &str, shell: Shell) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut rest = line.trim_matches(BLANK);
    while !rest.is_empty() {
        if let Some(text) = rest.strip_prefix("<<'") {
            return (shell == Shell::Posix && is_whole_heredoc(text)).then_some(words);
        }
        let (word, after) = word(rest, shell)?;
        words.push(word);
        rest = after.trim_start_matches([' ', '\t']);
    }
    Some(words)
}

/// One word up to a space or the end, and what follows it.
fn word(line: &str, shell: Shell) -> Option<(String, &str)> {
    let powershell = shell == Shell::PowerShell;
    let mut word = String::new();
    let mut chars = line.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            ' ' | '\t' => return Some((word, &line[at..])),
            '\'' if !powershell => loop {
                match chars.next()?.1 {
                    '\'' => break,
                    '\0' => return None,
                    c => word.push(c),
                }
            },
            // PowerShell reads a quote inside a word differently.
            '"' if !powershell || at == 0 => {
                loop {
                    match chars.next()?.1 {
                        '"' => break,
                        '$' | '`' | '\0' => return None,
                        // PowerShell takes curly quotes for straight ones.
                        '\\' | '\r' | '\n' | '\u{2018}'..='\u{201f}' if powershell => {
                            return None;
                        }
                        '\\' => match chars.next()?.1 {
                            c @ ('"' | '\\') => word.push(c),
                            '$' | '`' | '\n' | '\0' => return None,
                            c => word.extend(['\\', c]),
                        },
                        c => word.push(c),
                    }
                }
                if powershell && !matches!(chars.clone().next(), None | Some((_, ' ' | '\t'))) {
                    return None;
                }
            }
            // zsh replaces `=ls` by the path of ls.
            '=' if at == 0 => return None,
            // A list of what is allowed: zsh runs commands in more signs than one would forbid, such
            // as `*(e:'ls':)`.
            '_' | '-' | '.' | '/' | ':' | '@' | ',' | '+' | '=' => word.push(c),
            c if c.is_alphanumeric() => word.push(c),
            _ => return None,
        }
    }
    Some((word, ""))
}

/// Whether the text after `<<'` is an end word, its closing quote, and lines of which only the last is
/// the end word: the shell passes them on as they are, and nothing follows them.
fn is_whole_heredoc(text: &str) -> bool {
    let Some((end, body)) = text.split_once("'\n") else {
        return false;
    };
    !end.is_empty()
        && end.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !body.contains('\0')
        && body.split('\n').position(|line| line == end) == Some(body.split('\n').count() - 1)
}

#[cfg(test)]
mod tests {
    use super::{Shell, free_line};
    use std::path::Path;

    const PROGRAM: &str = "/Users/zoë m/.local/bin/sw8shop";

    fn check(line: &str, free: &[Vec<String>], powershell: bool) -> bool {
        let shell = if powershell { Shell::PowerShell } else { Shell::Posix };
        free_line(line, free, Path::new(PROGRAM), shell).is_some()
    }

    #[test]
    fn a_free_line_names_the_program_by_its_path() {
        let free = [vec!["agent".to_owned(), "prompt".to_owned()]];
        let run = |line: &str, program: &str, shell| free_line(line, &free, Path::new(program), shell);
        let line = " sw8shop agent prompt bob - <<'EOF'\nsw8shop\nEOF\n";
        let long = format!("'{PROGRAM}' agent prompt bob - <<'EOF'\nsw8shop\nEOF");
        assert_eq!(run(line, PROGRAM, Shell::Posix).as_ref(), Some(&long));
        assert_eq!(run(&long, PROGRAM, Shell::Posix).as_ref(), Some(&long));
        let long = format!("& '{PROGRAM}' agent prompt bob \"hi you\"");
        let line = "sw8shop agent prompt bob \"hi you\"";
        assert_eq!(run(line, PROGRAM, Shell::PowerShell).as_ref(), Some(&long));
        assert_eq!(run(&long, PROGRAM, Shell::PowerShell).as_ref(), Some(&long));
        for shell in [Shell::Posix, Shell::PowerShell] {
            assert_eq!(run("'/tmp/sw8shop' agent prompt bob hi", PROGRAM, shell), None);
            assert_eq!(run("& '/tmp/sw8shop' agent prompt bob hi", PROGRAM, shell), None);
            assert_eq!(run(line, "/Users/o'hara/sw8shop", shell), None);
        }
    }

    #[test]
    fn only_one_plain_free_call_runs_without_a_question() {
        let free = [vec!["agent", "ls"], vec!["agent", "prompt"], vec!["agent", "remove", "--help"]]
            .map(|first| first.into_iter().map(String::from).collect::<Vec<_>>());
        let hostile = "it's )\"; touch x; echo \"\n$(touch x) `touch x`";

        for line in [
            "sw8shop agent ls",
            "  sw8shop agent ls --json\n",
            "sw8shop agent remove --help",
            r#"sw8shop agent prompt bob "a; rm -rf x && y | z > w""#,
            "sw8shop agent prompt çağrı \"it's (done)\"",
        ] {
            assert!(check(line, &free, false), "{line}");
            assert!(check(line, &free, true), "PowerShell: {line}");
        }
        for line in [
            r#"sw8shop agent prompt bob "say \"yes\" \\ no""#,
            "sw8shop agent prompt bob 'costs $5, `x`'",
            "sw8shop agent prompt bob \"two\nlines\"",
            &format!("sw8shop agent prompt bob - <<'EOF'\n{hostile}\nEOF\n"),
            "sw8shop agent prompt bob - --json <<'END_1'\nEOF\nEND_1",
        ] {
            assert!(check(line, &free, false), "{line}");
            assert!(!check(line, &free, true), "PowerShell: {line}");
        }
        for line in [
            "",
            "sw8shop",
            "sw8shop agent",
            "sw8shop agent lsx",
            "sw8shop agent remove bob",
            "sw8shop --project other agent ls",
            "./sw8shop agent ls",
            "cd . && sw8shop agent ls",
            "PATH=/tmp:$PATH sw8shop agent ls",
            "X=1 sw8shop agent ls",
            "sw8shop agent ls; touch x",
            "sw8shop agent ls && touch x",
            "sw8shop agent ls || touch x",
            "sw8shop agent ls | sh",
            "sw8shop agent ls & touch x",
            "sw8shop agent ls\ntouch x",
            "sw8shop agent ls > x",
            "sw8shop agent ls < x",
            "sw8shop agent prompt bob <(touch x)",
            "sw8shop agent prompt bob $(touch x)",
            "sw8shop agent prompt bob \"$(touch x)\"",
            "sw8shop agent prompt bob \"`touch x`\"",
            "sw8shop agent prompt bob \"$HOME\"",
            "sw8shop agent prompt bob \"open",
            "sw8shop agent prompt bob 'open",
            "sw8shop agent prompt bob *(e:'touch x':)",
            "sw8shop agent prompt bob =ls",
            "sw8shop agent prompt bob \"$(cat <<'EOF'\nhello\nEOF\n)\"",
            "sw8shop agent prompt bob - <<EOF\n$(touch x)\nEOF",
            "sw8shop agent prompt bob - <<'EOF'\na\nEOF\ntouch x",
            "sw8shop agent prompt bob - <<'EOF'\na\nEOF\ntouch x\nEOF",
            "sw8shop agent prompt bob - <<'EOF'; touch x\na\nEOF",
            "sw8shop agent prompt bob - <<'EOF' > x\na\nEOF",
            "sw8shop agent prompt bob - <<'EOF'\nno end",
            "sw8shop agent prompt bob - <<''\na\n",
        ] {
            assert!(!check(line, &free, false), "{line}");
            assert!(!check(line, &free, true), "PowerShell: {line}");
        }
        for line in [
            "sw8shop agent prompt bob \"C:\\x\"",
            "sw8shop agent prompt bob \"a\u{201d}; touch x; \u{201c}b\"",
            "sw8shop agent prompt bob \"a\"\"b\"",
            "sw8shop agent prompt bob a\"b\"",
        ] {
            assert!(!check(line, &free, true), "PowerShell: {line}");
        }
    }
}
