//! An agent that a usage limit stopped goes on by itself after the reset, where its project has
//! `continue_after_limit`.

use crate::{Caller, Daemon, Result, context::keeps_running};
use std::{
    collections::BTreeSet,
    fs,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use sw8_protocol::{
    AgentId, ProjectId,
    client::{Agent, AgentState, ChatItem, Error, ErrorCode, Project},
};
use tokio::time::sleep;

/// The CLI may still wait for the reset by itself, so it gets the message a little later.
const AFTER_RESET: u64 = 60;
const PROMPT: &str = include_str!("../../../notes/prompts/continue-after-limit.md");
const FROM: &str = "sw8shop";
const CONTINUING: &str = "continue.json";

fn prompt() -> &'static str {
    PROMPT.split_once("<!-- prompt -->\n").map_or(PROMPT, |(_, text)| text).trim()
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// The line of the chat for the message that sw8shop sent.
pub fn notice(item: &mut ChatItem) {
    if item.kind == "user" && item.text.strip_prefix("[sw8shop] ") == Some(prompt()) {
        (item.kind, item.text) = ("notice".into(), "Went on after the limit reset".into());
    }
}

impl Daemon {
    /// See `Request::ProjectContinue`.
    pub fn set_continue(&self, project: ProjectId, on: bool, caller: &Caller) -> Result<Project> {
        if let Caller::Agent { .. } = caller {
            let message = "Only the user can change this. Ask the user to run this in a terminal of their own: \
                           sw8shop project settings continue-after-limit on";
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        let answer = self.project(project)?;
        // Held over the read and the write, so that two requests do not undo each other.
        let _one_writer = self.db.lock().unwrap();
        let mut projects = self.continuing();
        if on {
            projects.insert(project);
        } else {
            projects.remove(&project);
        }
        let file = self.home.0.join(CONTINUING);
        fs::write(&file, serde_json::to_vec(&projects).expect("ids are JSON"))
            .map_err(|e| Error::new(ErrorCode::Internal, format!("{}: {e}", file.display())))?;
        Ok(Project { continue_after_limit: Some(on), ..answer })
    }

    /// The projects that have `continue_after_limit`. Kept in the home and not in the project's folder:
    /// a folder that somebody sends must not make its agents act on this computer.
    pub fn continuing(&self) -> BTreeSet<ProjectId> {
        let text = fs::read(self.home.0.join(CONTINUING)).ok();
        text.and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default()
    }

    /// If sw8shop will continue the agent at the reset of its limit.
    pub fn goes_on(&self, agent: &Agent) -> bool {
        if agent.archived || agent.limit.is_none_or(|limit| limit.resets.is_none()) {
            return false;
        }
        self.continuing().contains(&agent.project)
            && self
                .settings(agent.project)
                .is_ok_and(|settings| settings.agents.iter().any(|a| a.id == agent.id && !a.continued))
    }

    /// Looks every few seconds, so that a restart of the daemon or a sleep of the computer over a reset only
    /// delays it.
    pub async fn continue_after_limits(self: Arc<Self>) {
        loop {
            sleep(Duration::from_secs(15)).await;
            let Ok(rows) = self.rows() else { continue };
            for row in rows {
                let due = row.agent.limit.and_then(|limit| limit.resets);
                if due.is_some_and(|resets| now() >= resets + AFTER_RESET)
                    && let Err(e) = self.go_on_after_limit(row.agent.id).await
                {
                    eprintln!("agent {}: it did not go on after its limit: {}", row.agent.name, e.message);
                }
            }
        }
    }

    /// Once for each limit: the next turn clears it. One that the user stopped or took into its terminal
    /// is left alone.
    async fn go_on_after_limit(self: &Arc<Self>, id: AgentId) -> Result<()> {
        let agent = self.agent_now(id)?;
        let rests = agent.status.as_ref().is_some_and(|s| !["working", "blocked"].contains(&&s.state[..]));
        let reaches = self.agent_runner(id).is_some_and(|runner| !runner.ended() && !keeps_running(&runner));
        if agent.state != AgentState::Running || !rests || !reaches || !self.goes_on(&agent) {
            return Ok(());
        }
        self.prompt_agent(id, prompt(), vec![], Some(FROM)).await?;
        self.db.lock().unwrap().change_agent(id, |agent| agent.continued = true)?;
        Ok(())
    }
}
