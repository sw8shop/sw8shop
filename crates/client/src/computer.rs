//! A computer with sw8shop: this one, or one behind an SSH link. Both speak the same protocol, and
//! the one that owns a project makes every change in it.

use crate::{
    Event, Proxy,
    daemon::{self, Connect, Reader},
};
use serde::Serialize;
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Duration,
};
use sw8_peer::{LinkState, SshTarget};
use sw8_protocol::{
    ProgramStatus, ProjectId, TerminalId,
    client::{
        AddonPackage, AddonSelection, Agent, AgentState, AtLimit, Cli, Context, Control, DraftInfo,
        LimitWaits, Machine, Peer, Project, Question, Reply, Request, Signal, Terminal, Update,
    },
};
use uuid::Uuid;

/// `None`: this computer.
pub type ComputerId = Option<Uuid>;

/// The daemon has no event for a change, so the client asks again and again.
const ACTIVE: Duration = Duration::from_secs(1);
/// The window can be visible next to the one that the user works in.
const BEHIND: Duration = Duration::from_secs(5);

/// One answer to everything that the window shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub version: String,
    /// Where new projects go.
    pub folder: PathBuf,
    /// It shows notices to its user.
    pub notifications: bool,
    /// It and the others on its local network see each other.
    pub discovery: bool,
    /// See `Daemon::start_at_login`.
    pub start_at_login: Option<bool>,
    pub projects: Vec<Project>,
    /// Of all projects.
    pub tabs: Vec<Tab>,
    /// The other computers that this one sees in its network. Presence only.
    pub peers: Vec<Peer>,
    /// The index of this computer, where the user's remote sw8shops are. Empty for another computer.
    pub machines: Vec<Machine>,
    /// Why this computer's daemon cannot read its index. The rest of its answer is still good.
    pub machines_error: Option<String>,
    /// On that computer.
    pub installed: Vec<AddonPackage>,
    /// The project of the lists below. `None`: they are empty.
    pub selected: Option<ProjectId>,
    /// The addons of the selected project and the release of each.
    pub selections: Vec<AddonSelection>,
    /// The drafts of new projects on that computer, newest first.
    pub drafts: Vec<DraftInfo>,
    pub update: Option<Update>,
    /// Those of the providers there.
    pub clis: Vec<Cli>,
}

impl State {
    pub fn project(&self, id: ProjectId) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    pub fn selection(&self, addon: &str) -> Option<&AddonSelection> {
        self.selections.iter().find(|s| s.id == addon)
    }

    /// The agent waits for the user in the Agents tab, or in the panel of an addon.
    pub fn waits(&self, tab: &Tab) -> (bool, bool) {
        let asks = tab.agent.as_ref().is_some_and(|a| !a.questions.is_empty());
        let blocked = tab.status.as_ref().is_some_and(|s| s.state == "blocked");
        let panels = self.project(tab.project).into_iter().flat_map(|p| p.attention.values());
        (asks || blocked, panels.into_iter().any(|a| a.agents.contains(&tab.id)))
    }

    /// An addon whose panel works for this computer.
    pub fn panel(&self, addon: &str) -> Option<&AddonPackage> {
        self.installed.iter().find(|a| a.id == addon && a.computer.is_some())
    }
}

/// An agent or a terminal of a project. An agent keeps its tab while it has no terminal.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tab {
    /// Of the agent, else of the terminal.
    pub id: Uuid,
    pub project: ProjectId,
    pub name: String,
    pub terminal: Option<TerminalId>,
    /// The program's own words.
    pub status: Option<ProgramStatus>,
    /// `None`: not an agent.
    #[serde(flatten)]
    pub agent: Option<AgentTab>,
}

impl Tab {
    pub fn archived(&self) -> bool {
        self.agent.as_ref().is_some_and(|a| a.archived)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentTab {
    #[serde(rename = "agent")]
    pub state: AgentState,
    pub provider: String,
    pub archived: bool,
    /// `None`: the CLI's own default.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// What its conversation holds now. `None`: its CLI does not tell.
    pub context: Option<Context>,
    /// Tokens at which its CLI compacts by itself. `None`: the CLI's own default.
    pub auto_compact: Option<u64>,
    /// A new limit that its CLI does not have yet.
    pub auto_compact_waits: Option<LimitWaits>,
    pub compacts: bool,
    /// Its provider stopped it at a limit. It stays until its next turn.
    pub limit: Option<AtLimit>,
    pub sends_now: bool,
    pub clones: bool,
    /// Shown also under its closed project.
    pub favorite: bool,
    pub auto_compacts: bool,
    /// "compact" or "clear", while one waits or runs.
    pub pending: Option<String>,
    /// The wait for the agent's turn is over.
    pub pending_runs: bool,
    /// A question of its CLI before the conversation opens. Only direct keys can answer it.
    pub setup: Option<String>,
    /// What its addon says and offers now. The window knows no meaning of them.
    pub signals: Vec<Signal>,
    pub controls: Vec<Control>,
    /// Why its last start failed.
    pub problem: Option<String>,
    /// Its last start failed because its CLI cannot find its conversation on this computer.
    pub missing: bool,
    /// Those of its CLI that are open, the oldest first.
    pub questions: Vec<Question>,
    /// The release of its addon that it takes at its next start.
    pub next_version: Option<String>,
    /// The project and name that its running CLI still has, after a rename.
    pub runs_as: Option<String>,
    /// Where its CLI starts, from its project's folder on. `None`: the project's folder.
    pub folder: Option<String>,
    /// The folder that its running CLI is still in, after a change of `folder`. `.`: the project's folder.
    pub runs_in: Option<String>,
    /// Its addon has a chat, see `ChatRead`.
    pub chat: bool,
    /// It runs in its terminal, so it has no chat and no call until it goes back.
    pub taken: bool,
    /// The user can call it: what the button says about the sound.
    pub calls: Option<String>,
    /// The addon that must be set up before it can be called.
    pub calls_need: Option<String>,
    /// Its open call, also of another client.
    pub call: Option<Uuid>,
}

macro_rules! ask {
    ($reader:expr, $request:expr, $kind:ident) => {
        match $reader.ask(&$request)? {
            Reply::$kind(value) => value,
            _ => return Err(crate::UNEXPECTED.into()),
        }
    };
}

/// `wanted` stays selected while it exists, otherwise the first project is. `here`: this computer,
/// because only its own network matters.
pub fn look(reader: &mut Reader, here: bool, wanted: Option<ProjectId>) -> Result<State, String> {
    let daemon = ask!(reader, Request::DaemonStatus, Daemon);
    let projects = ask!(reader, Request::ProjectList, Projects);
    let agents = ask!(reader, Request::AgentList, Agents);
    let terminals = ask!(reader, Request::TerminalList, Terminals);
    let peers = if here { ask!(reader, Request::Peers, Peers) } else { vec![] };
    let (machines, machines_error) = match here.then(|| reader.try_ask(&Request::MachineList)).transpose()? {
        None => (vec![], None),
        Some(Ok(Reply::Machines(machines))) => (machines, None),
        Some(Ok(_)) => return Err(crate::UNEXPECTED.into()),
        Some(Err(e)) => (vec![], Some(e.message)),
    };
    let selected = projects.iter().find(|p| Some(p.id) == wanted).or(projects.first()).map(|p| p.id);
    let drafts = ask!(reader, Request::Drafts, Drafts);
    let update = ask!(reader, Request::UpdateStatus, Update);
    // Without them only their rows are missing.
    let clis = match reader.try_ask(&Request::Clis { check: false })? {
        Ok(Reply::Clis(clis)) => clis,
        _ => vec![],
    };
    let mut state = State {
        version: daemon.version,
        folder: daemon.projects,
        notifications: daemon.notifications,
        discovery: daemon.discovery,
        start_at_login: daemon.start_at_login,
        installed: ask!(reader, Request::AddonPackages, AddonPackages),
        projects,
        tabs: tabs(agents, terminals),
        peers,
        machines,
        machines_error,
        selected,
        drafts,
        update: Some(update),
        clis,
        ..State::default()
    };
    // A project.json that cannot be read has no addons to list, and its problem is in the list.
    let readable = state.projects.iter().any(|p| Some(p.id) == selected && p.problem.is_none());
    if let Some(project) = selected.filter(|_| readable) {
        state.selections = ask!(reader, Request::AddonSelections { project }, AddonSelections);
    }
    Ok(state)
}

/// Agents first, then the terminals that belong to none. The order does not depend on states, so a
/// tab never moves under the pointer.
fn tabs(agents: Vec<Agent>, terminals: Vec<Terminal>) -> Vec<Tab> {
    let of_agents: HashSet<_> = agents.iter().filter_map(|a| a.terminal).collect();
    let mut tabs: Vec<_> = agents.into_iter().map(tab).collect();
    tabs.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
    let mut others: Vec<_> = terminals.into_iter().filter(|t| !of_agents.contains(&t.id)).collect();
    others.sort_by_key(|t| t.id);
    tabs.extend(others.into_iter().map(|t| Tab {
        id: t.id,
        project: t.project,
        name: t.argv.first().and_then(|p| p.rsplit('/').next()).unwrap_or("terminal").into(),
        terminal: Some(t.id),
        status: t.status,
        agent: None,
    }));
    tabs
}

pub fn tab(a: Agent) -> Tab {
    Tab {
        id: a.id,
        project: a.project,
        name: a.name,
        terminal: a.terminal,
        status: a.status,
        agent: Some(AgentTab {
            // A state of a newer version is not one that the user must act on, and its chat can still show.
            state: if a.state == AgentState::Unknown { AgentState::Running } else { a.state },
            provider: a.provider,
            archived: a.archived,
            setup: a.setup,
            signals: a.signals,
            controls: a.controls,
            problem: a.problem,
            missing: a.missing,
            questions: a.questions,
            next_version: a.next_version,
            runs_as: a.runs_as,
            model: a.model,
            effort: a.effort,
            context: a.context,
            auto_compact: a.auto_compact,
            auto_compact_waits: a.auto_compact_waits,
            compacts: a.compacts,
            limit: a.limit,
            sends_now: a.sends_now,
            clones: a.clones,
            favorite: a.favorite,
            auto_compacts: a.auto_compacts,
            pending: a.pending,
            pending_runs: a.pending_runs,
            folder: a.folder,
            runs_in: a.runs_in,
            chat: a.chat,
            taken: a.taken,
            calls: a.calls,
            calls_need: a.calls_need,
            call: a.call,
        }),
    }
}

enum Wake {
    Look(Option<ProjectId>),
    Focus(bool),
}

pub struct Remote {
    pub target: SshTarget,
    pub link: Box<dyn crate::Line>,
    pub state: LinkState,
    /// No address of it answered the last time. It stays while the link tries again.
    pub away: bool,
    /// An address of it that another computer knows, see `Client::seek`.
    pub found: Option<String>,
    /// The computers that were asked for it since it went away.
    pub asked: HashSet<ComputerId>,
}

impl Remote {
    pub fn new(target: SshTarget, link: Box<dyn crate::Line>, state: LinkState) -> Remote {
        Remote { target, link, state, away: false, found: None, asked: HashSet::new() }
    }
}

/// What the window knows about a computer. Each has a thread for its reads, so a slow one delays
/// nobody else.
pub struct Computer {
    pub connect: Connect,
    /// `None`: this computer.
    pub remote: Option<Remote>,
    /// Tells it from an earlier one with the same id. An answer to that one is dropped.
    pub epoch: u64,
    /// The last good answer. It stays while the computer is away.
    pub state: Option<State>,
    pub error: Option<String>,
    /// The changes that the owner has not answered yet: an addon, an agent or the project itself.
    changing: HashSet<(ProjectId, Option<String>)>,
    reads: mpsc::Sender<Wake>,
}

impl Computer {
    pub fn new(
        id: ComputerId,
        epoch: u64,
        connect: Connect,
        remote: Option<Remote>,
        proxy: Proxy,
    ) -> Computer {
        let (reads, queue) = mpsc::channel();
        let mut reader = Reader::new(connect.clone());
        thread::spawn(move || {
            let (mut wanted, mut pause, mut last) = (None, ACTIVE, None);
            loop {
                let result = look(&mut reader, id.is_none(), wanted);
                if last.as_ref() != Some(&result) {
                    last = Some(result.clone());
                    if proxy.send_event(Event::State { computer: id, epoch, result }).is_err() {
                        return;
                    }
                }
                let first = match queue.recv_timeout(pause) {
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return,
                    Ok(wake) => wake,
                };
                for wake in std::iter::once(first).chain(queue.try_iter()) {
                    match wake {
                        Wake::Look(project) => wanted = project,
                        Wake::Focus(has) => pause = if has { ACTIVE } else { BEHIND },
                    }
                }
            }
        });
        Computer { connect, remote, epoch, state: None, error: None, changing: HashSet::new(), reads }
    }

    /// Asks now. `wanted`: the project whose lists the window shows.
    pub fn load(&self, wanted: Option<ProjectId>) {
        let _ = self.reads.send(Wake::Look(wanted));
    }

    pub fn focus(&self, has: bool) {
        let _ = self.reads.send(Wake::Focus(has));
    }

    /// It can be asked now.
    pub fn up(&self) -> bool {
        self.error.is_none() && self.remote.as_ref().is_none_or(|r| matches!(r.state, LinkState::Up { .. }))
    }

    /// One change at a time for `what` of a project. `None`: the project itself. Reads go on meanwhile.
    pub fn change(
        &mut self,
        id: ComputerId,
        project: ProjectId,
        what: Option<String>,
        show: bool,
        request: Request,
        proxy: &Proxy,
    ) {
        if !self.changing.insert((project, what.clone())) {
            return;
        }
        let (connect, proxy, epoch) = (self.connect.clone(), proxy.clone(), self.epoch);
        thread::spawn(move || {
            let result = daemon::change(&connect, &request);
            let _ = proxy.send_event(Event::Changed { computer: id, epoch, project, what, show, result });
        });
    }

    pub fn changed(&mut self, project: ProjectId, what: Option<String>) {
        self.changing.remove(&(project, what));
    }

    /// The lists of this project are here.
    pub fn shows(&self, project: ProjectId) -> Option<&State> {
        self.state.as_ref().filter(|s| s.selected == Some(project))
    }

    pub fn waits(&self, project: ProjectId, what: Option<&str>) -> bool {
        self.changing.contains(&(project, what.map(str::to_owned)))
    }

    /// The addons and agents of this project that still change.
    pub fn waiting(&self, project: ProjectId) -> Vec<&str> {
        self.changing.iter().filter(|(p, _)| *p == project).filter_map(|(_, what)| what.as_deref()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw8_protocol::{
        Size,
        client::{Attention, ProjectState},
    };

    /// `scripts/ci.sh` also runs it with the last release as `SW8SHOP_BIN`.
    // The robot is a shell script.
    #[cfg(unix)]
    #[test]
    fn a_computer_shows_what_its_daemon_has() {
        let sw8 = sw8_tests::Instance::new();
        let robot = concat!(env!("CARGO_MANIFEST_DIR"), "/../sw8shop/tests/robot");
        sw8.ok(&["addon", "install", "--yes", robot]);
        sw8.ok(&["project", "create", "p", "--path", sw8.home().0.join("p").to_str().unwrap()]);
        sw8.ok(&["addon", "enable", "robot", "--project", "p"]);
        sw8.ok(&["agent", "add", "x", "--project", "p", "--provider", "robot"]);
        let mut reader = Reader::new(crate::daemon::local(&sw8.home()));
        let state = look(&mut reader, true, None).unwrap();
        assert_eq!((state.projects.len(), state.tabs.len(), state.selections.len()), (1, 1, 1));
        assert!(state.update.is_some() && !state.installed.is_empty());
    }

    #[test]
    fn an_agent_and_its_terminal_are_one_tab() {
        let id = Uuid::from_u128;
        let agent = |n, name: &str, terminal: Option<Uuid>| Agent {
            state: if terminal.is_none() { AgentState::Stopped } else { AgentState::Running },
            terminal,
            ..Agent::stopped(id(n), id(1), name.into(), "fake".into())
        };
        let terminal = |n| Terminal {
            id: id(n),
            project: id(1),
            argv: vec!["/bin/sh".into(), "-i".into()],
            size: Size { cols: 80, rows: 24 },
            child_pid: 2,
            status: None,
            controlled: false,
            observers: 0,
        };
        let agents =
            vec![agent(3, "zoe", Some(id(11))), agent(4, "amy", None), agent(5, "bob", Some(id(12)))];
        let tabs = tabs(agents, vec![terminal(10), terminal(11)]);
        let seen: Vec<_> = tabs.iter().map(|t| (t.name.as_str(), t.agent.is_some())).collect();
        assert_eq!(seen, [("amy", true), ("bob", true), ("zoe", true), ("sh", false)]);
    }

    #[test]
    fn an_agent_waits_in_its_chat_and_in_a_panel() {
        let id = Uuid::from_u128;
        let mut state = State {
            tabs: tabs(
                (2..5).map(|n| Agent::stopped(id(n), id(1), n.to_string(), "fake".into())).collect(),
                vec![],
            ),
            projects: vec![Project {
                id: id(1),
                name: "p".into(),
                root: "/p".into(),
                state: ProjectState::On,
                problem: None,
                attention: [("vault".into(), Attention { agents: vec![id(2), id(3)], text: None })].into(),
                continue_after_limit: None,
            }],
            ..State::default()
        };
        state.tabs[0].status = Some(ProgramStatus { state: "blocked".into(), kind: None });
        let waits: Vec<_> = state.tabs.iter().map(|tab| state.waits(tab)).collect();
        assert_eq!(waits, [(true, true), (false, true), (false, false)]);
    }
}
