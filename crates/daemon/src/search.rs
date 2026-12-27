//! `AgentSearch`: the addon of each provider searches the conversations of its agents, and this puts what they
//! find together.

use crate::{Daemon, Result, action, internal, portable};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap},
    sync::Arc,
};
use sw8_contract::search::{Found, Search, Session};
use sw8_protocol::{
    AgentId, ProjectId,
    client::{Agent, Error, ErrorCode, Reply, SearchHit, SearchProblem},
};
use tokio::task::JoinSet;

/// The hits of one answer. More of them would not fit a frame.
const MOST: u32 = 1000;

impl Daemon {
    /// See `Request::AgentSearch`.
    pub async fn search(
        self: &Arc<Self>,
        project: ProjectId,
        wanted: Vec<AgentId>,
        text: String,
        tools: bool,
        skip: u32,
        count: u32,
    ) -> Result<Reply> {
        if text.trim().is_empty() {
            return Err(Error::new(ErrorCode::InvalidRequest, "there is no text to search for"));
        }
        let project = self.project(project)?;
        let mut providers: BTreeMap<String, Vec<Agent>> = BTreeMap::new();
        for agent in self.agents()? {
            let asked = wanted.is_empty() || wanted.contains(&agent.id);
            // One that never started has said nothing.
            if agent.project == project.id && asked && agent.native_session.is_some() {
                providers.entry(agent.provider.clone()).or_default().push(agent);
            }
        }
        let mut asks = JoinSet::new();
        for (provider, agents) in providers {
            let (daemon, project, text) = (self.clone(), project.clone(), text.clone());
            let most = skip.saturating_add(count).min(MOST);
            asks.spawn(async move {
                let ask = async {
                    let release = daemon.release_of(project.id, &provider)?;
                    if !release.manifest.agent.as_ref().is_some_and(|adapter| adapter.search) {
                        let name = &release.manifest.name;
                        let text = format!("{name} cannot search. Update it with: sw8shop addon update");
                        return Err(Error::new(ErrorCode::InvalidRequest, text));
                    }
                    let session = |agent: &Agent| Session {
                        session: agent.native_session.clone().unwrap_or_default(),
                        folder: project.root.join(agent.folder.as_deref().unwrap_or_default()),
                    };
                    let ask = Search {
                        contract: 1,
                        data: portable::data(&project.root, &provider)?,
                        text,
                        tools,
                        count: most,
                        sessions: agents.iter().map(session).collect(),
                    };
                    // Longer than the addon's own limit, so that it can say what it did not search.
                    let answer =
                        daemon.ask_alone(&release, &["search"], &ask, action::LONGEST_SLOW_RUN).await?;
                    serde_json::from_value::<Found>(answer).map_err(internal)
                };
                (ask.await, agents)
            });
        }

        let (mut hits, mut problems, mut more) = (vec![], vec![], 0);
        while let Some(done) = asks.join_next().await {
            let (found, agents) = done.map_err(internal)?;
            let found = match found {
                Ok(found) => found,
                Err(e) => {
                    let failed = |a: &Agent| SearchProblem { agent: a.id, text: e.message.clone() };
                    problems.extend(agents.iter().map(failed));
                    continue;
                }
            };
            let ids: HashMap<_, _> =
                agents.iter().filter_map(|a| Some((a.native_session.as_deref()?, a.id))).collect();
            more += found.more;
            for hit in found.hits {
                if let Some(&agent) = ids.get(&hit.session[..]) {
                    let (item, kind, at, text) = (hit.item, hit.kind, hit.at, hit.text);
                    hits.push(SearchHit { agent, item, kind, at, text });
                }
            }
            for problem in found.problems {
                if let Some(&agent) = ids.get(&problem.session[..]) {
                    problems.push(SearchProblem { agent, text: problem.text });
                }
            }
        }
        hits.sort_by_key(|hit| Reverse(hit.at));
        let all = hits.len() as u32 + more;
        let hits: Vec<_> = hits.into_iter().skip(skip as usize).take(count as usize).collect();
        let more = all.saturating_sub(skip).saturating_sub(hits.len() as u32);
        Ok(Reply::Found { hits, more, problems })
    }
}
