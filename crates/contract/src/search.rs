//! The verb `search`, from version 18 with `search = true` under `[agent]`: find text in the conversations of
//! the addon's agents. The addon reads the CLI's files, so agents that do not run and archived ones count too.
//! It starts and changes nothing and takes at most 10 s.

use crate::chat::Item;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The stdin of `search`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Search {
    /// 1.
    pub contract: u32,
    /// As in `Ask`.
    pub data: PathBuf,
    pub text: String,
    /// Also in the lines and outputs of tools.
    pub tools: bool,
    /// At most this many hits.
    pub count: u32,
    pub sessions: Vec<Session>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Session {
    pub session: String,
    /// Where the agent's CLI starts, as in `Ask`.
    pub folder: PathBuf,
}

/// The answer to `search`: the hits newest first, at most `Search::count`.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Found {
    pub hits: Vec<Hit>,
    /// How many matches are not among the hits.
    pub more: u32,
    #[serde(default)]
    pub problems: Vec<Problem>,
}

/// One item of a conversation that matches. Copies of it in other conversations are hits of their own.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Hit {
    pub session: String,
    pub item: String,
    pub kind: String,
    pub at: u64,
    /// The text around the match, see `matched`.
    pub text: String,
}

/// A conversation that could not be searched.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Problem {
    pub session: String,
    pub text: String,
}

/// The characters kept on each side of a match.
const AROUND: usize = 80;

/// Without the case, and with the four Turkish letters I, i, İ and ı as one.
fn fold(c: char) -> char {
    match c {
        'I' | 'i' | 'İ' | 'ı' => 'i',
        c => c.to_lowercase().next().unwrap_or(c),
    }
}

/// The text around the first `needle` in the item, in one line, or `None`. Without `tools` only the words of
/// the user and the agent count. A message of another agent keeps the `[name] ` in front, which names the
/// sender.
pub fn matched(item: &Item, needle: &str, tools: bool) -> Option<String> {
    if !tools && !["user", "agent"].contains(&&item.kind[..]) {
        return None;
    }
    let needle: Vec<char> = needle.chars().map(fold).collect();
    if needle.is_empty() {
        return None;
    }
    let detail = tools.then_some(item.detail.as_deref()).flatten();
    [Some(&item.text[..]), detail].into_iter().flatten().find_map(|text| {
        let chars: Vec<char> = text.chars().collect();
        let folded: Vec<char> = chars.iter().copied().map(fold).collect();
        let at = folded.windows(needle.len()).position(|part| part == needle)?;
        let start = at.saturating_sub(AROUND);
        let end = (at + needle.len() + AROUND).min(chars.len());
        let cut: String = chars[start..end].iter().map(|&c| if c.is_control() { ' ' } else { c }).collect();
        let (before, after) = (if start > 0 { "…" } else { "" }, if end < chars.len() { "…" } else { "" });
        let cut_off =
            |name: &&str| item.kind == "user" && start > name.chars().count() && name.starts_with('[');
        let sender = text.split_inclusive("] ").next().filter(cut_off).unwrap_or_default();
        Some(format!("{sender}{before}{}{after}", cut.trim()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_match_ignores_case_and_the_turkish_i() {
        let item = Item { kind: "agent".into(), text: "Run in\nİSTANBUL".into(), ..Item::default() };
        assert_eq!(matched(&item, "istanbul", false).as_deref(), Some("Run in İSTANBUL"));
        assert_eq!(matched(&item, "ankara", false), None);
        let text = format!("[core] {}fix it", "x ".repeat(100));
        let item = Item { kind: "user".into(), text, ..Item::default() };
        assert!(matched(&item, "fix", false).is_some_and(|found| found.starts_with("[core] …")));
    }
}
