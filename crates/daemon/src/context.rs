//! A new or a shorter conversation for an agent, see `Request::AgentCompact` and `Request::AgentClear`. Each
//! waits for the end of the agent's turn.

use crate::{
    Caller, Daemon, Result, agent::Run, agent::Runner, agent::WAITS, internal, package::ChatMode,
    portable::Line,
};
use std::{path::PathBuf, sync::Arc, time::Duration};
use sw8_protocol::{
    Size, TerminalId,
    client::{AgentState, Conversation, Error, ErrorCode, Reply},
};
use tokio::{sync::OwnedMutexGuard, time::sleep};
use uuid::Uuid;

/// A turn can take hours.
const TURN_WAIT_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Clone)]
enum Change {
    Compact(Option<String>),
    Clear(Option<String>),
}

/// A new limit that the running CLI of an agent does not have yet, see `Daemon::take_limit`.
pub struct Relimit {
    /// The launch that runs with `old`. Another one has the new limit.
    pub launch: TerminalId,
    pub old: Option<u64>,
}

/// One in a terminal of its own keeps it until its next start: the user took it there, or its addon has no
/// chat. One with a chat beside its terminal is restarted like one in a chat.
pub fn keeps_running(runner: &Runner) -> bool {
    let chat = runner.guard().and_then(|guard| guard.release.manifest.agent.as_ref()?.chat);
    runner.terminal().is_some() && chat != Some(ChatMode::Beside)
}

/// Until it drops, the agent takes no other change.
struct Pending(Arc<Daemon>, Uuid);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.pending.lock().unwrap().remove(&self.1);
    }
}

impl Daemon {
    /// The limit of the agent is `new` now, and `old` before. `now`: its CLI has it already. Else its chat
    /// starts the CLI again once it is idle, and one in a terminal takes it at its next start.
    pub fn relimit(self: &Arc<Self>, id: Uuid, old: Option<u64>, new: Option<u64>, now: bool) {
        let mut relimit = self.relimit.lock().unwrap();
        let Some(runner) = self.agent_runner(id).filter(|runner| !runner.ended() && !now) else {
            relimit.remove(&id);
            return;
        };
        let waited = relimit.get(&id).filter(|r| r.launch == runner.id()).map(|r| r.old);
        let old = waited.unwrap_or(old);
        if old == new {
            relimit.remove(&id);
            return;
        }
        relimit.insert(id, Relimit { launch: runner.id(), old });
        // A wait that runs already sees the new value.
        if waited.is_none() && !keeps_running(&runner) {
            let daemon = self.clone();
            tokio::spawn(async move {
                while daemon.relimit.lock().unwrap().contains_key(&id) {
                    if let Err(e) = daemon.take_limit(id).await {
                        eprintln!("agent {id}: it keeps the old limit until its next start: {}", e.message);
                        return;
                    }
                    // Not sooner: each try that a program of the CLI refuses closes the input for a moment.
                    sleep(Duration::from_secs(2)).await;
                }
            });
        }
    }

    /// Starts the CLI again for a new limit if that loses nothing now, else does nothing. Before each
    /// message, so that it goes to the new one. While a new limit waits, the caller holds what this
    /// returns until its message is in: a try to restart closes the input for a moment.
    pub async fn take_limit(self: &Arc<Self>, id: Uuid) -> Result<Option<OwnedMutexGuard<()>>> {
        if !self.relimit.lock().unwrap().contains_key(&id) {
            return Ok(None);
        }
        let row = self.agent(id)?;
        let _ready = self.cli_ready(&row.agent.provider).await;
        let permit = self.may_start(row.agent.project).await?;
        let only_one = self.agent_lock(id).lock_owned().await;
        let launch = self.relimit.lock().unwrap().get(&id).map(|r| r.launch);
        let Some(launch) = launch else { return Ok(Some(only_one)) };
        let runner = self.agent_runner(id).filter(|runner| !runner.ended() && runner.id() == launch);
        let Some(runner) = runner else {
            self.relimit.lock().unwrap().remove(&id);
            return Ok(Some(only_one));
        };
        if keeps_running(&runner) || self.may_restart(id, &runner).await.is_err() {
            return Ok(Some(only_one));
        }
        let size = runner.size();
        runner.kill().await?;
        self.read_last_events(&row).map_err(internal)?;
        let started = self.agent_process(id, size, permit, None).await;
        started.inspect_err(|e| self.start_failed(id, e))?;
        // The message that waits for this needs the conversation open.
        let waits = WAITS.map(String::from);
        let open = self.wait_for_agent(id, &waits, None, 60_000).await;
        self.relimit.lock().unwrap().remove(&id);
        open.map(|_| Some(only_one))
    }

    pub async fn compact_agent(
        self: &Arc<Self>,
        id: Uuid,
        instructions: Option<String>,
        caller: &Caller,
    ) -> Result<Reply> {
        let agent = self.agent_now(id)?;
        if !agent.compacts {
            let message = format!("the CLI of {} cannot compact", agent.name);
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        // Says why it has no chat, before anything waits.
        self.chat(id, None).await?;
        self.change_context(id, Change::Compact(instructions), caller).await
    }

    pub async fn clear_agent(
        self: &Arc<Self>,
        id: Uuid,
        back: Option<String>,
        caller: &Caller,
    ) -> Result<Reply> {
        let agent = self.agent(id)?.agent;
        crate::agent::not_archived(&agent)?;
        self.change_context(id, Change::Clear(back), caller).await
    }

    /// See `Request::AgentClone`.
    pub fn clone_agent(self: &Arc<Self>, id: Uuid, name: String, caller: &Caller) -> Result<Reply> {
        let source = self.agent_now(id)?;
        let limit = source.auto_compact_waits.map_or(source.auto_compact, |waits| waits.tokens);
        if !source.clones {
            let message = format!("the CLI of {} cannot copy a conversation", source.name);
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        // Without content there is nothing to copy.
        let used = self.db.lock().unwrap().used(id)?;
        let conversation = source.native_session.clone().filter(|_| used);
        // `add_agent` takes only the id and the folder.
        let conversation = conversation.map(|id| Conversation {
            id,
            title: String::new(),
            model: None,
            effort: None,
            folder: PathBuf::new(),
            updated: 0,
            bytes: 0,
            running: None,
        });
        let settings = [source.model.clone(), source.effort.clone()];
        let mut copy = self.add_agent(
            source.project,
            name,
            source.provider.clone(),
            settings,
            // Without a folder of its own it would take the empty one of the conversation.
            Some(source.folder.clone().unwrap_or_else(|| ".".into())),
            conversation,
        )?;
        self.db.lock().unwrap().change_agent(copy.id, |settings| settings.auto_compact = limit)?;
        // Only the user gives a permission, so a copy for an agent starts with the default.
        if let Caller::User = caller {
            let mut row = self.agent(copy.id)?;
            row.agent.options = self.agent(id)?.agent.options;
            self.db.lock().unwrap().store_agent(&row).map_err(internal)?;
        }
        if self.keeps_up(source.project) {
            self.start_soon(vec![copy.id], crate::agent::FIRST_SIZE);
            copy.state = AgentState::Starting;
        }
        Ok(Reply::Agent(copy))
    }

    async fn change_context(self: &Arc<Self>, id: Uuid, change: Change, caller: &Caller) -> Result<Reply> {
        let what = match change {
            Change::Compact(_) => "compact",
            Change::Clear(_) => "clear",
        };
        let name = self.agent(id)?.agent.name;
        {
            let mut pending = self.pending.lock().unwrap();
            if let Some((other, _)) = pending.get(&id) {
                let message = format!("a {other} of {name} waits already");
                return Err(Error::new(ErrorCode::Conflict, message));
            }
            pending.insert(id, (what, false));
        }
        let pending = Pending(self.clone(), id);
        let (myself, by) = match caller {
            Caller::User => (false, None),
            Caller::Agent { id: caller, .. } => (*caller == id, Some(self.agent(*caller)?.agent.name)),
        };
        let daemon = self.clone();
        // Apart: it goes on when its caller goes.
        let done = tokio::spawn(async move {
            let done = daemon.apply(id, change, by).await;
            drop(pending);
            if let Err(e) = &done {
                eprintln!("{what} of {name}: {}", e.message);
            }
            done
        });
        match myself {
            true => Ok(Reply::Done),
            false => done.await.map_err(internal)?,
        }
    }

    async fn apply(self: &Arc<Self>, id: Uuid, change: Change, by: Option<String>) -> Result<Reply> {
        let runs = self.agent_now(id)?.state != AgentState::Stopped;
        if runs {
            let waits = WAITS.map(String::from);
            self.wait_for_agent(id, &waits, None, TURN_WAIT_MS).await?;
        }
        if let Some((_, runs)) = self.pending.lock().unwrap().get_mut(&id) {
            *runs = true;
        }
        let back = match change {
            Change::Compact(instructions) => {
                let (before, after) = self.chat(id, None).await?.compact(instructions, by).await?;
                return Ok(Reply::Compacted { before, after });
            }
            Change::Clear(back) => back,
        };
        let before = self.agent_now(id)?.context.and_then(|context| context.tokens);
        // Its CLI ends first, so that it writes no session back.
        if runs {
            self.stop_agent(id).await?;
        }
        if let Some(last) = self.agent(id)?.agent.terminal {
            let _ = std::fs::remove_dir_all(self.home.launch(last));
        }
        let old = self.change_session(id, back, Line { by, before });
        if runs {
            self.start_agent(id, Size { cols: 120, rows: 40 }, Run::ByHand { new: false }).await?;
        }
        Ok(Reply::Cleared { old: old? })
    }

    /// Returns the conversation that it left.
    fn change_session(&self, id: Uuid, back: Option<String>, line: Line) -> Result<Option<String>> {
        let old = self.agent(id)?.agent.native_session;
        let db = self.db.lock().unwrap();
        match back {
            None => db.leave_session(id, line),
            Some(back) if db.take_back(id, &back)? => Ok(old),
            Some(back) => {
                let message = format!("no clear of this agent left the conversation {back:?}");
                Err(Error::new(ErrorCode::NotFound, message))
            }
        }
    }

    /// See `Chat::cleared`.
    pub fn cleared(&self, id: Uuid) -> Option<sw8_protocol::client::Cleared> {
        let left = self.db.lock().unwrap().change_agent(id, |agent| agent.cleared.last().cloned()).ok()??;
        let line = left.line?;
        Some(sw8_protocol::client::Cleared { session: left.session, by: line.by, before: line.before })
    }
}
