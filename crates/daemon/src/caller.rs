//! Who asks, as a request labels itself. Every program that can open the socket of this account may do
//! everything that sw8shop offers, the user and the agents alike. The label only routes and tells an
//! addon who asks: what an addon keeps for an agent's session ends with that session.

use crate::{Daemon, Result, internal};
use sw8_protocol::{AgentId, ProjectId, TerminalId};

#[derive(Clone, Debug, PartialEq)]
pub enum Caller {
    /// No label, or one of no agent that runs.
    User,
    Agent {
        id: AgentId,
        project: ProjectId,
        /// The launch of its CLI, in a terminal or a chat, which a new start replaces.
        session: Option<TerminalId>,
    },
}

impl Daemon {
    /// `claimed`: the launch or terminal that the program names itself, `$SW8SHOP_TERMINAL`.
    pub fn caller(&self, claimed: Option<TerminalId>) -> Result<Caller> {
        let owners = self.db.lock().unwrap().owners().map_err(internal)?;
        let found = claimed.and_then(|claimed| owners.into_iter().find(|owner| owner.2 == Some(claimed)));
        Ok(found.map_or(Caller::User, |(id, project, session)| Caller::Agent { id, project, session }))
    }
}
