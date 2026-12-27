//! The memory of addons with `memory = true`, and what their panels want from the user. Only in RAM: a restart
//! ends it, and nothing of it goes to a log or to another addon.

use crate::{Caller, Daemon, Result, internal, portable};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
pub use sw8_contract::action::Answer;
use sw8_protocol::{
    ProjectId, TerminalId,
    client::{Attention, Project, ProjectState},
};

/// The project, the addon and the digest of its release: memory never crosses one of them.
pub type Slot = (ProjectId, String, String);

#[derive(Default)]
pub struct Memory {
    addons: HashMap<Slot, Value>,
    sessions: HashMap<(Slot, TerminalId), Value>,
}

impl Memory {
    /// The memory of the addon's release in the project, and of its agents' sessions, for stdin.
    pub fn of(&self, slot: &Slot) -> (Value, HashMap<TerminalId, Value>) {
        let shared = self.addons.get(slot).cloned().unwrap_or(Value::Null);
        let sessions = self.sessions.iter().filter(|((s, _), _)| s == slot);
        (shared, sessions.map(|((_, terminal), memory)| (*terminal, memory.clone())).collect())
    }

    /// `agents`: the terminals of the project's agents that run now. Another one gets nothing, so
    /// nothing outlives its session.
    pub fn keep(&mut self, slot: &Slot, answer: &mut Answer, agents: &HashSet<TerminalId>) {
        if let Some(memory) = answer.memory.take() {
            match memory {
                Value::Null => self.addons.remove(slot),
                memory => self.addons.insert(slot.clone(), memory),
            };
        }
        for (terminal, memory) in answer.sessions.drain() {
            let key = (slot.clone(), terminal);
            match memory {
                Value::Null => drop(self.sessions.remove(&key)),
                _ if !agents.contains(&terminal) => {}
                memory => drop(self.sessions.insert(key, memory)),
            }
        }
    }
}

/// The last answer of an addon's `attention` action.
#[derive(Default)]
pub struct Mark {
    now: Attention,
    /// Something changed since the last run began, so it needs another one.
    old: bool,
    runs: bool,
}

impl Daemon {
    /// The projects with what waits for the user in their panels. An answer that is old is there until the
    /// new one comes.
    pub fn marked_projects(self: &Arc<Self>) -> Result<Vec<Project>> {
        let mut projects = self.projects()?;
        for project in projects.iter_mut().filter(|p| p.state == ProjectState::On) {
            let Ok(Some(settings)) = portable::read(&project.root) else { continue };
            for addon in settings.addons {
                let release = self.catalog.lock().unwrap().release(&addon);
                let Ok(release) = release else { continue };
                let Some(action) = release.manifest.attention.clone() else { continue };
                let slot: Slot = (project.id, addon.clone(), release.digest.clone());
                let mut marks = self.marks.lock().unwrap();
                let mark = marks.entry(slot.clone()).or_insert_with(|| Mark { old: true, ..Mark::default() });
                if mark.now != Attention::default() {
                    project.attention.insert(addon, mark.now.clone());
                }
                if mark.old && !mark.runs {
                    (mark.old, mark.runs) = (false, true);
                    let daemon = self.clone();
                    tokio::spawn(async move {
                        let now = daemon.ask_attention(&slot, &action).await.unwrap_or_else(|e| {
                            eprintln!("addon {}: its action {action} failed: {}", slot.1, e.message);
                            Attention::default()
                        });
                        if let Some(mark) = daemon.marks.lock().unwrap().get_mut(&slot) {
                            (mark.now, mark.runs) = (now, false);
                        }
                    });
                }
            }
        }
        Ok(projects)
    }

    async fn ask_attention(self: &Arc<Self>, slot: &Slot, action: &str) -> Result<Attention> {
        let (project, addon, digest) = slot;
        let run = self.run_action(Some(*project), addon, action, Some(digest), Value::Null, &Caller::User);
        let now: Attention = serde_json::from_str(&run.await?.stdout).map_err(internal)?;
        // It is shown in terminals too.
        match now.text.as_ref().is_some_and(|text| text.contains(char::is_control)) {
            true => Err(internal("its text is not one line")),
            false => Ok(now),
        }
    }

    /// The addon must say again what waits for the user in its panel.
    pub fn attention_changed(&self, project: ProjectId, addon: &str) {
        let mut marks = self.marks.lock().unwrap();
        for (_, mark) in marks.iter_mut().filter(|((p, a, _), _)| *p == project && a == addon) {
            mark.old = true;
        }
    }

    /// The launches of the project's agents that run now, in a terminal or a chat.
    pub(crate) fn agent_sessions(&self, project: ProjectId) -> HashSet<TerminalId> {
        let live =
            self.live(project).into_iter().filter(|runner| runner.guard().is_some() && !runner.ended());
        live.map(|runner| runner.id()).collect()
    }

    /// Forgets the memory of a CLI session that is gone.
    pub fn session_ended(&self, terminal: TerminalId) {
        let mut ended = vec![];
        self.memory.lock().unwrap().sessions.retain(|(slot, session), _| {
            let ends = *session == terminal;
            if ends {
                ended.push(slot.clone());
            }
            !ends
        });
        ended.iter().for_each(|(project, addon, _)| self.attention_changed(*project, addon));
    }
}
