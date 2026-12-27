//! The program of an addon that knows one kind of agent. The core knows none. One JSON object goes
//! to its stdin and one comes back from its stdout. What happens later comes as JSON lines in the
//! events file of the launch.

use crate::{Daemon, Result, action, agent::AgentRow, internal, package::Release, portable};
use serde::de::DeserializeOwned;
use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};
use sw8_contract::agent::{Agent, Ask, Event, Project, Prompts};
pub use sw8_contract::agent::{Controlled, Launch};
use sw8_protocol::{
    ProjectId, TerminalId,
    client::{AddonAction, Answer, Error, ErrorCode, Question, Signal},
};

/// The version of this contract.
const CONTRACT: u32 = 1;
/// The first version whose ask names the folder where the CLI starts. An earlier addon would start its CLI,
/// or look for its conversation, in the project's folder.
const FOLDERS: i64 = 8;
/// More than any real file of one launch.
const MOST_EVENTS: u64 = 64 << 20;

/// What sw8shop tells every agent: the identity with its name, and the skills as `sw8shop --skill`
/// prints them.
fn prompts(name: &str) -> Prompts {
    let skills = SKILLS.iter().map(|(id, file)| (id.to_string(), template(file).to_owned()));
    Prompts {
        identity: template(include_str!("../../../notes/prompts/agent-identity.md")).replace("{name}", name),
        skills: skills.collect(),
    }
}

const SKILLS: [(&str, &str); 2] = [
    ("sw8shop", include_str!("../../../notes/prompts/skill-sw8shop.md")),
    ("sw8shop-draft", include_str!("../../../notes/prompts/skill-sw8shop-draft.md")),
];

/// The text of a skill, `sw8shop` or `sw8shop-draft`.
pub fn skill(id: &str) -> Option<&'static str> {
    SKILLS.iter().find(|(name, _)| *name == id).map(|(_, file)| template(file))
}

/// What a file of `notes/prompts` has below its `<!-- prompt -->` line.
fn template(file: &'static str) -> &'static str {
    file.split_once("<!-- prompt -->\n").map_or(file, |(_, template)| template)
}

/// What only one verb gets.
#[derive(Clone, Copy)]
pub enum Extra<'a> {
    None,
    /// For `control`.
    Signals(&'a BTreeMap<String, Signal>),
    /// For `answer`: the question and an answer for each part.
    Answer(&'a str, &'a BTreeMap<String, Answer>),
}

const MOST_QUESTIONS: usize = 20;

/// The sizes keep `AgentList`, which carries the open questions of every agent, inside one frame. An
/// answer names each part by its id, and a part that has neither options nor a free answer has no answer.
/// The window opens the link in a browser.
fn fits(question: &Question) -> bool {
    let short = |text: &str, most: usize| text.chars().count() <= most;
    let mut ids = HashSet::new();
    let part_fits = |part: &sw8_protocol::client::QuestionPart| {
        let options = part
            .options
            .iter()
            .all(|o| short(&o.id, 64) && short(&o.label, 200) && short(&o.description, 500));
        short(&part.id, 64)
            && part.text.len() <= 4096
            && (part.other || !part.options.is_empty())
            && part.options.len() <= 20
            && options
    };
    let least = usize::from(question.answerable);
    short(&question.id, 64)
        && short(&question.header, 200)
        && question.text.len() <= 4096
        && question.link.as_deref().is_none_or(|link| link.starts_with("https://") && short(link, 2000))
        && (least..=4).contains(&question.parts.len())
        && question.parts.iter().all(|part| ids.insert(&part.id) && part_fits(part))
}

/// What the events of one launch say.
#[derive(Default, Debug, PartialEq)]
pub struct Events {
    pub first: Option<String>,
    /// What the first one continues.
    pub from: Option<String>,
    pub last: Option<String>,
    /// The conversation has content, also if it came from another client of the provider.
    pub used: bool,
    pub signals: BTreeMap<String, Signal>,
    /// `None`: all.
    pub controls: Option<Vec<String>>,
    /// Open, in the order they came.
    pub questions: Vec<Question>,
    pub conversation_missing: bool,
    /// Each limit of the provider that ended a turn: its text and reset.
    pub limits: Vec<(String, Option<u64>)>,
    /// See `Event::Background`.
    pub background: bool,
    /// Of the CLI in this run.
    pub version: Option<String>,
}

impl Events {
    /// Without a file nothing has happened yet.
    pub fn read(path: &Path) -> std::result::Result<Events, String> {
        let wrong = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        match std::fs::metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Events::default()),
            Err(e) => return Err(wrong(&e)),
            Ok(info) if info.len() > MOST_EVENTS => return Err(wrong(&"it is too large")),
            Ok(_) => {}
        }
        Events::parse(&std::fs::read(path).map_err(|e| wrong(&e))?).map_err(|e| wrong(&e))
    }

    fn parse(file: &[u8]) -> serde_json::Result<Events> {
        let mut all = Events::default();
        // Somebody can still write the rest of the last line.
        let complete = file.iter().rposition(|b| *b == b'\n').map_or(0, |end| end + 1);
        for line in file[..complete].split(|b| *b == b'\n').filter(|line| !line.trim_ascii().is_empty()) {
            match serde_json::from_slice(line)? {
                Event::Session { id, from } => {
                    if all.first.is_none() {
                        (all.first, all.from) = (Some(id.clone()), from);
                    }
                    // A new one is empty until something happens in it.
                    all.used &= all.last.as_ref() == Some(&id);
                    all.last = Some(id);
                }
                Event::Controls { ids } => all.controls = Some(ids),
                Event::Turn { state } => all.used |= state == "started",
                Event::Signal { id, label, text: Some(text), tone, switch } => {
                    all.signals.insert(id.clone(), Signal { id, label, text, tone, switch });
                }
                Event::Signal { id, text: None, .. } => drop(all.signals.remove(&id)),
                Event::Question(value) => {
                    let open = all.questions.len() < MOST_QUESTIONS;
                    if let Ok(question) = serde_json::from_value::<Question>(value)
                        && open
                        && fits(&question)
                        && !all.questions.iter().any(|q| q.id == question.id)
                    {
                        all.questions.push(question);
                    }
                }
                Event::QuestionEnd { id } => all.questions.retain(|q| q.id != id),
                Event::Limit { text, resets } => all.limits.push((text, resets)),
                Event::Background { open } => all.background = open,
                Event::Version { version } => all.version = Some(version),
                Event::ConversationMissing => all.conversation_missing = true,
                Event::Other => {}
            }
        }
        Ok(all)
    }
}

/// Why an agent of this addon can have no folder of its own, if so.
pub fn knows_folders(release: &Release) -> Result<()> {
    let manifest = &release.manifest;
    if manifest.manifest_version >= FOLDERS {
        return Ok(());
    }
    let message = format!(
        "{} {} starts agents only in the project's folder. Look for a newer version with: sw8shop addon update",
        manifest.id, manifest.version
    );
    Err(Error::new(ErrorCode::InvalidRequest, message))
}

/// The form of `Agent::runs_as`.
pub fn names(project: &str, agent: &str) -> String {
    format!("{project}/{agent}")
}

impl Daemon {
    /// `verb` is `launch`, or `control` and its id. `launch`: the terminal, and the folder that the
    /// approval of the project created for this first launch. `permit` is kept until the program is gone.
    pub async fn ask_adapter<T: DeserializeOwned>(
        &self,
        release: &Arc<Release>,
        verb: &[&str],
        row: &AgentRow,
        launch: Option<(TerminalId, Option<PathBuf>)>,
        extra: Extra<'_>,
        permit: impl Send + 'static,
    ) -> Result<T> {
        let (input, command) = self.adapter_call(release, verb, row, launch, extra)?;
        let failed = |e: &dyn std::fmt::Display| {
            let id = &release.manifest.id;
            Error::new(ErrorCode::ConversationFailed, format!("the addon {id:?}: {e}"))
        };
        let output = action::run(command.into(), input, permit).await.map_err(|e| failed(&e))?;
        serde_json::from_str(&output).map_err(|e| failed(&format!("it gave a wrong answer: {e}")))
    }

    /// See `Ask::free`.
    fn free(&self, project: ProjectId, program: &Path) -> Result<Vec<Vec<String>>> {
        // A sandbox lets an agent write in its project and in the temporary folder.
        let temporary =
            [std::env::temp_dir(), "/tmp".into()].map(|one| sw8_platform::canonical(&one).unwrap_or(one));
        let roots = self.projects()?.into_iter().map(|project| project.root);
        if roots.chain(temporary).any(|folder| program.starts_with(folder)) {
            return Ok(vec![]);
        }
        let mut free = self.free.clone();
        for addon in self.selections(project)? {
            // One that is not here now cannot run either.
            let Ok(release) = self.release_of(project, &addon.id) else { continue };
            // Those that `sw8shop addon ls` shows. The others are for the addon's own page.
            let harmless =
                |action: &AddonAction| release.manifest.action(&action.id).is_some_and(|a| !a.asks);
            let run = |action: AddonAction| vec!["addon".into(), "run".into(), addon.id.clone(), action.id];
            free.extend(addon.actions.into_iter().filter(harmless).map(run));
        }
        Ok(free)
    }

    /// The program of the addon for `verb`, and the `Ask` for its stdin.
    pub fn adapter_call(
        &self,
        release: &Arc<Release>,
        verb: &[&str],
        row: &AgentRow,
        launch: Option<(TerminalId, Option<PathBuf>)>,
        extra: Extra<'_>,
    ) -> Result<(Vec<u8>, Command)> {
        let Some(adapter) = &release.manifest.agent else {
            return Err(internal(format!("the addon {:?} has no agents", release.manifest.id)));
        };
        let project = self.project(row.agent.project)?;
        if row.agent.folder.is_some() {
            knows_folders(release)?;
        }
        if let Some((launch, _)) = &launch {
            // The first ask of a launch starts its CLI. A later one tells that CLI no name and no folder.
            let mut started = self.started_as.lock().unwrap();
            if started.get(&row.agent.id).is_none_or(|known| known.launch != *launch) {
                let names = names(&project.name, &row.agent.name);
                let folder = row.agent.folder.clone();
                started.insert(row.agent.id, crate::Started { launch: *launch, names, folder });
            }
        }
        let program =
            std::env::current_exe().and_then(|exe| sw8_platform::canonical(&exe)).map_err(internal)?;
        let ask = Ask {
            contract: CONTRACT,
            project: Project { id: project.id, name: project.name.clone(), root: project.root.clone() },
            agent: Agent {
                id: row.agent.id,
                name: row.agent.name.clone(),
                model: row.agent.model.clone(),
                effort: row.agent.effort.clone(),
                auto_compact: row.agent.auto_compact,
            },
            folder: self.start_folder(&row.agent)?,
            session: row.agent.native_session.clone(),
            fork: row.copied,
            used: row.used,
            options: row.agent.options.clone(),
            data: portable::data(&project.root, &row.agent.provider)?,
            files: portable::files(&project.root)?,
            free: self.free(project.id, &program)?,
            program,
            runtime: launch.as_ref().map(|(id, _)| self.home.launch(*id)),
            events: launch.as_ref().map(|(id, _)| self.home.agent_events(*id)),
            signals: match extra {
                Extra::Signals(all) => Some(all.iter().map(|(id, s)| (id.clone(), s.tone)).collect()),
                _ => None,
            },
            question: match extra {
                Extra::Answer(question, _) => Some(question.to_owned()),
                _ => None,
            },
            answers: match extra {
                Extra::Answer(_, answers) => Some(answers.clone()),
                _ => None,
            },
            draft: self.draft_launch(project.id),
            new_folder: launch.is_some_and(|(_, made)| made.is_some_and(|root| root == project.root)),
            prompts: prompts(&row.agent.name),
        };
        let input = serde_json::to_vec(&ask).map_err(internal)?;
        let mut command = self.addon_command(release, &adapter.command, &project.root)?;
        command.args(verb);
        Ok((input, command))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw8_protocol::client::Tone;

    #[test]
    fn events_say_what_is_true_now() {
        let file = concat!(
            r#"{"type":"session","id":"a","source":"startup"}"#,
            "\n",
            r#"{"type":"signal","id":"rc","label":"Remote","text":"On","tone":"ok"}"#,
            "\n",
            r#"{"type":"signal","id":"login","label":"Login","text":"Expired","tone":"new"}"#,
            "\n",
            r#"{"type":"from_the_future","x":1}"#,
            "\n",
            r#"{"type":"turn","state":"started"}"#,
            "\n",
            r#"{"type":"session","id":"b"}"#,
            "\n",
            r#"{"type":"controls","ids":["x"]}"#,
            "\n",
            r#"{"type":"signal","id":"rc","label":"Remote","text":null,"tone":"off"}"#,
            "\n",
        );
        let all = Events::parse(file.as_bytes()).unwrap();
        assert_eq!((all.first.as_deref(), all.last.as_deref(), all.used), (Some("a"), Some("b"), false));
        assert_eq!(all.signals.keys().collect::<Vec<_>>(), ["login"]);
        assert_eq!(all.signals["login"].tone, Tone::Unknown);
        // A line that is still written waits, a wrong one is an error.
        assert_eq!(Events::parse(br#"{"type":"session","id":"a"}"#).unwrap(), Events::default());
        assert!(Events::parse(b"no json\n").is_err());
        assert!(Events::parse(b"{\"type\":\"session\"}\n").is_err());
    }
}
