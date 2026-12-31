//! What a project carries in its own folder, in `<root>/.sw8shop`. `project.json` says what the project
//! is and names its addons, and `data/<addon>` belongs to the addon. The addons themselves are only on the
//! computer.
//! The folder can come from another computer, so nothing in it is trusted before it is checked.

use crate::{Daemon, Result, agent::AgentRow, db::Db, internal};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashSet},
    fs::DirBuilder,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::Arc,
};
use sw8_platform::{
    Private,
    folder::{Folder as Dir, Kind},
};
use sw8_protocol::{
    AgentId, ProjectId,
    client::{Agent, AtLimit, Error, ErrorCode, Project},
};
use uuid::Uuid;

pub const FOLDER: &str = ".sw8shop";
const SETTINGS: &str = "project.json";
const FORMAT: u32 = 1;
const MOST_SETTINGS: u64 = 16 << 20;
const IGNORE: &str = "\
# Conversations and what the agents remember. To commit them, remove the next line and keep this file.
/data/
";
/// An id that the project of an older sw8shop can name, and the addon that serves it: SSH store is Machine
/// store now, which takes the old addresses itself.
pub const RENAMED: (&str, &str) = ("ssh", "machines");

// Strict on purpose: a write would lose a field that this version does not know.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub format: u32,
    pub id: ProjectId,
    pub name: String,
    #[serde(default, with = "enabled")]
    pub addons: BTreeSet<String>,
    #[serde(default)]
    pub agents: Vec<AgentSettings>,
}

/// `{"notes": null}`. Up to 0.1.25 a project could name a version there, which is read over.
mod enabled {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::collections::{BTreeMap, BTreeSet};

    pub fn serialize<S: Serializer>(addons: &BTreeSet<String>, to: S) -> Result<S::Ok, S::Error> {
        to.collect_map(addons.iter().map(|addon| (addon, ())))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<BTreeSet<String>, D::Error> {
        Ok(BTreeMap::<String, Option<String>>::deserialize(from)?.into_keys().collect())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentSettings {
    pub id: AgentId,
    pub name: String,
    /// See `Request::AgentArchive`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// See `Request::AgentFavorite`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub favorite: bool,
    pub provider: String,
    /// `None`: the CLI's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// See `Request::ChatSet`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<u64>,
    /// The conversations that a clear left, the last one at the end.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleared: Vec<Left>,
    /// See `Agent::limit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<AtLimit>,
    /// The turn of `limit` was continued already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continued: bool,
    /// Where its CLI starts, relative to the project's folder, with `/` between the parts. `None`: the
    /// project's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// The conversation has content, so it must never be replaced by a blank one.
    #[serde(default)]
    pub used: bool,
    #[serde(default)]
    pub session: Option<Session>,
}

/// A conversation that the agent left.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Left {
    pub session: String,
    /// A clear left it and no conversation came back since, so the chat says so: by whom, and at how many
    /// tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<Line>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub by: Option<String>,
    pub before: Option<u64>,
}

/// The provider's own conversation.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub id: String,
    /// Somebody else on this computer has the same conversation: the project that this folder is a copy of,
    /// or the CLI that it was imported from. The next start must continue it under another id. Not for a
    /// folder from another computer: there the provider may have to ask the user first if this login may
    /// see the conversation.
    #[serde(default)]
    pub copied: bool,
}

impl Settings {
    pub fn new(name: String) -> Settings {
        let id = Uuid::new_v4();
        Settings { format: FORMAT, id, name, addons: BTreeSet::new(), agents: vec![] }
    }

    /// Who has this name, other than `than`. An archived agent holds none.
    fn holder(&self, name: &str, than: AgentId) -> Option<&AgentSettings> {
        self.agents.iter().find(|a| a.id != than && !a.archived && a.name == name)
    }

    /// Makes it independent of the project that it is a copy of. `here`: the conversations of the other
    /// projects on this computer.
    fn become_independent(&mut self, here: &HashSet<String>) {
        self.id = Uuid::new_v4();
        for agent in &mut self.agents {
            agent.id = Uuid::new_v4();
            if let Some(session) = &mut agent.session {
                session.copied |= here.contains(&session.id);
            }
        }
    }

    /// Names become paths and are shown in terminals.
    fn check(&self) -> std::result::Result<(), String> {
        let shown = |what: &str, text: &str| match text.trim().is_empty() || text.contains(char::is_control) {
            true => Err(format!("{what} {text:?} is empty or has control characters")),
            false => Ok(()),
        };
        shown("the name", &self.name)?;
        for addon in &self.addons {
            check_addon(addon)?;
        }
        let (mut ids, mut names) = (HashSet::new(), HashSet::new());
        for agent in &self.agents {
            shown("the agent name", &agent.name)?;
            check_addon(&agent.provider)?;
            for (what, choice) in [("the model", &agent.model), ("the effort", &agent.effort)] {
                if let Some(choice) = choice {
                    shown(what, choice)?;
                    // It becomes an argument of a CLI, which could read it as an option.
                    if choice.starts_with('-') {
                        return Err(format!("{what} {choice:?} starts with '-'"));
                    }
                }
            }
            if !ids.insert(agent.id) || !agent.archived && !names.insert(&agent.name) {
                return Err(format!("the agent {:?} is there twice", agent.name));
            }
            if let Some(folder) = &agent.folder {
                shown("the folder", folder)?;
                // It becomes the folder where a CLI starts.
                if !Path::new(folder).components().all(|part| matches!(part, Component::Normal(_))) {
                    return Err(format!("the folder {folder:?} is not a path inside the project"));
                }
            }
            if let Some(Session { id, .. }) = &agent.session
                && !is_session_id(id)
            {
                return Err(format!("{id:?} is not the id of a conversation"));
            }
        }
        Ok(())
    }
}

fn check_addon(id: &str) -> std::result::Result<(), String> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    match id.starts_with(allowed) && id.chars().all(|c| allowed(c) || "-_.".contains(c)) {
        true => Ok(()),
        false => Err(format!("{id:?} is not the id of an addon")),
    }
}

/// It can become an argument of a CLI and a name of a file, where a `:` leads to a hidden stream on Windows.
pub fn is_session_id(id: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    !id.is_empty() && id.len() <= 200 && !id.starts_with(['-', '.']) && id.chars().all(plain)
}

/// The name for the project in `root`: this one, else that of its folder, with a number if others have both.
pub fn free_name(name: &str, root: &Path, projects: &[Project]) -> String {
    let folder = root.file_name().map_or("/".into(), |n| n.to_string_lossy().into_owned());
    let numbered = (2..).map(|n| format!("{folder}-{n}"));
    let mut names = [name.to_owned(), folder.clone()].into_iter().chain(numbered);
    let taken = |name: &String| projects.iter().any(|p| p.name == *name && p.root != root);
    names.find(|name| !taken(name)).expect("the names never end")
}

pub fn no_project(root: &Path) -> Error {
    let create = format!("Make one there with: sw8shop project create NAME --path {root:?}");
    Error::new(ErrorCode::NoProject, format!("{} has no sw8shop project. {create}", root.display()))
}

/// `None`: there is no project in this folder, or no folder.
pub fn read(root: &Path) -> Result<Option<Settings>> {
    let path = root.join(FOLDER).join(SETTINGS);
    let wrong =
        |e: &dyn std::fmt::Display| Error::new(ErrorCode::InvalidRequest, format!("{}: {e}", path.display()));
    let none = |e: &io::Error| matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory);
    let folder = match Dir::open(root).and_then(|root| root.folder(FOLDER)) {
        Err(e) if none(&e) => return Ok(None),
        folder => folder.map_err(|e| wrong(&e))?,
    };
    let (file, info) = match folder.file(SETTINGS) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        file => file.map_err(|e| wrong(&e))?,
    };
    // A pipe would hold the daemon here, and a device or a file without end would fill its memory.
    if info.kind != Kind::File || info.size > MOST_SETTINGS {
        return Err(wrong(&"it must be a file of at most 16 MB"));
    }
    let mut text = vec![];
    file.take(MOST_SETTINGS).read_to_end(&mut text).map_err(|e| wrong(&e))?;
    #[derive(Deserialize)]
    struct Format {
        format: u32,
    }
    // First, because a later format can have fields that this version does not know.
    let Format { format } = serde_json::from_slice(&text).map_err(|e| wrong(&e))?;
    if format != FORMAT {
        return Err(wrong(&format!("this sw8shop knows format {FORMAT}, not {format}")));
    }
    let mut settings: Settings = serde_json::from_slice(&text).map_err(|e| wrong(&e))?;
    if settings.addons.remove(RENAMED.0) {
        settings.addons.insert(RENAMED.1.into());
    }
    settings.check().map_err(|e| wrong(&e))?;
    Ok(Some(settings))
}

/// All or nothing, also after a crash.
pub fn write(root: &Path, settings: &Settings) -> Result<()> {
    settings.check().map_err(|e| Error::new(ErrorCode::InvalidRequest, e))?;
    let (folder, at) = folder(root, &[])?;
    let new = format!(".new-{}", Uuid::new_v4());
    let save = || {
        let mut file = folder.create(&new, None)?;
        serde_json::to_writer_pretty(&mut file, settings)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        folder.rename(&new, SETTINGS, true)?;
        sw8_platform::sync_folder(&at)
    };
    save().map_err(|e| {
        let _ = folder.remove(&new);
        internal(format!("cannot save {}: {e}", at.join(SETTINGS).display()))
    })
}

/// A folder in `.sw8shop`, created if needed, and its path. An agent can put a link into the project at any
/// time, also one that its CLI holds in a sandbox, and the daemon must not follow it out: what the daemon
/// writes there goes through the open folder and never through the path.
pub fn folder(root: &Path, inner: &[&str]) -> Result<(Dir, PathBuf)> {
    let mut path = root.to_owned();
    let mut folder = Dir::open(root).map_err(|e| crate::at(root, e))?;
    for name in [FOLDER].iter().chain(inner) {
        path.push(name);
        let at = |e: io::Error| internal(format!("{}: {e}", path.display()));
        match DirBuilder::new().private().create(&path) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(at(e)),
            _ => {}
        }
        folder = folder.folder(name).map_err(at)?;
        if folder.info("state.db").is_ok() {
            let other = "this folder has the data of sw8shop itself, so it cannot be a project";
            return Err(Error::new(ErrorCode::InvalidRequest, format!("{}: {other}", path.display())));
        }
    }
    Ok((folder, path))
}

/// The copies of files that the user sent, as `<agent id>/<file id>/<name>`. Never for the project's git.
pub fn files(root: &Path) -> Result<PathBuf> {
    let (folder, path) = folder(root, &["files"])?;
    match folder.create(".gitignore", None).and_then(|mut file| file.write_all(b"*\n")) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(crate::at(&path, e)),
        _ => Ok(path),
    }
}

/// The folder in `files` for one file of an agent.
pub fn file_folder(root: &Path, agent: AgentId, file: Uuid) -> Result<(Dir, PathBuf)> {
    files(root)?;
    folder(root, &["files", &agent.to_string(), &file.to_string()])
}

/// Where an addon keeps what must travel with the project. Never for a login.
pub fn data(root: &Path, addon: &str) -> Result<PathBuf> {
    check_addon(addon).map_err(|e| Error::new(ErrorCode::InvalidRequest, e))?;
    Ok(folder(root, &["data", addon])?.1)
}

/// Keeps the conversations of the project out of its git, unless they are in it already. A `.gitignore` that
/// is there belongs to the user.
pub fn ignore_data(root: &Path) {
    let write = || {
        let folder = Dir::open(root)?.folder(FOLDER)?;
        if folder.info(".gitignore").is_ok() || is_data_in_git(root) {
            return Ok(());
        }
        folder.create(".gitignore", None)?.write_all(IGNORE.as_bytes())
    };
    if let Err(e) = write() {
        eprintln!("{}: git does not ignore its conversations: {e}", root.display());
    }
}

/// `false` also when git does not answer.
fn is_data_in_git(root: &Path) -> bool {
    // Without the developer tools, macOS asks the user to install them when `git` runs.
    if !root.ancestors().any(|folder| folder.join(".git").exists()) {
        return false;
    }
    let mut git = Command::new("git");
    // The folder can come from somebody else, and git would run the program that its settings name here.
    git.args(["-c", "core.fsmonitor=false", "ls-files", "--", ".sw8shop/data"]).current_dir(root);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        git.env_remove(name);
    }
    sw8_platform::no_window(&mut git).output().is_ok_and(|out| !out.stdout.is_empty())
}

/// The settings of a project and how they get into its folder. The lock of the database is also the lock
/// for these files, so the record of an input can be on the disk before the input goes out.
// One lock for all projects, also while a disk is slow. Give each its own if that gets in the way.
impl Db {
    /// The folder of the project is still where it was. One that nobody can read counts too, so the
    /// user sees the problem.
    pub fn is_here(&self, project: &Project) -> bool {
        match read(&project.root) {
            Ok(settings) => settings.is_some_and(|settings| settings.id == project.id),
            Err(_) => true,
        }
    }

    /// What the folder of the project says now.
    pub fn settings(&self, project: &Project) -> Result<Settings> {
        match read(&project.root)? {
            Some(settings) if settings.id == project.id => Ok(settings),
            _ => Err(gone(project)),
        }
    }

    /// The only way to change the settings of a project. They are on the disk when it returns.
    pub fn change<T>(&self, id: ProjectId, change: impl FnOnce(&mut Settings) -> Result<T>) -> Result<T> {
        let project = self.project(id).map_err(internal)?;
        let project = project.ok_or_else(|| Error::new(ErrorCode::NotFound, format!("no project {id}")))?;
        let before = self.settings(&project)?;
        let mut settings = before.clone();
        let result = change(&mut settings)?;
        if settings != before {
            write(&project.root, &settings)?;
            self.place(&settings, &project.root)?;
        }
        Ok(result)
    }

    pub fn place(&self, settings: &Settings, root: &Path) -> Result<()> {
        let root = root.to_str().ok_or_else(|| internal("the path is not UTF-8"))?;
        self.place_project(settings.id, &settings.name, root).map_err(internal)
    }

    /// The agents that the project folders name, with what this computer knows about them. One that runs
    /// is there in any case, because its terminal must never look like one without an agent.
    pub fn agents(&self, running: &HashSet<AgentId>) -> rusqlite::Result<Vec<AgentRow>> {
        let mut stored = self.stored_agents()?;
        let mut all = vec![];
        for project in self.projects()? {
            let (mut here, rest) = stored.into_iter().partition(|row| row.agent.project == project.id);
            stored = rest;
            match read(&project.root) {
                Ok(Some(settings)) if settings.id == project.id => {
                    for agent in settings.agents {
                        let known = here.iter().position(|row: &AgentRow| row.agent.id == agent.id);
                        all.push(agent.row(project.id, known.map(|at| here.remove(at))));
                    }
                }
                Err(_) => all.append(&mut here),
                Ok(_) => all.extend(here.into_iter().filter(|row| running.contains(&row.agent.id))),
            }
        }
        Ok(all)
    }

    /// False: the project already has an agent with this name.
    pub fn add_agent(&self, agent: &Agent) -> Result<bool> {
        self.change(agent.project, |settings| {
            let free = settings.holder(&agent.name, agent.id).is_none();
            if free {
                settings.agents.push(AgentSettings {
                    id: agent.id,
                    name: agent.name.clone(),
                    archived: false,
                    favorite: false,
                    provider: agent.provider.clone(),
                    model: agent.model.clone(),
                    effort: agent.effort.clone(),
                    auto_compact: agent.auto_compact,
                    cleared: vec![],
                    limit: agent.limit,
                    continued: false,
                    folder: agent.folder.clone(),
                    used: agent.native_session.is_some(),
                    session: agent.native_session.clone().map(|id| Session { id, copied: true }),
                });
            }
            Ok(free)
        })
    }

    /// False: another agent of the project has this name.
    pub fn rename_agent(&self, project: ProjectId, agent: AgentId, name: &str) -> Result<bool> {
        self.change(project, |settings| {
            let archived = settings.agents.iter().any(|a| a.id == agent && a.archived);
            let free = archived || settings.holder(name, agent).is_none();
            if free && let Some(found) = settings.agents.iter_mut().find(|a| a.id == agent) {
                found.name = name.to_owned();
            }
            Ok(free)
        })
    }

    /// See `Request::AgentMove`. `false`: `before` is no agent of the project.
    pub fn move_agent(&self, project: ProjectId, agent: AgentId, before: Option<AgentId>) -> Result<bool> {
        self.change(project, |settings| {
            let all = &mut settings.agents;
            if before.is_some_and(|before| !all.iter().any(|a| a.id == before)) {
                return Ok(false);
            }
            if before != Some(agent)
                && let Some(from) = all.iter().position(|a| a.id == agent)
            {
                let moved = all.remove(from);
                let to = all.iter().position(|a| Some(a.id) == before).unwrap_or(all.len());
                all.insert(to, moved);
            }
            Ok(true)
        })
    }

    /// See `Request::AgentUnarchive`.
    pub fn unarchive_agent(&self, project: ProjectId, agent: AgentId, name: &str) -> Result<()> {
        self.change(project, |settings| {
            if let Some(holder) = settings.holder(name, agent) {
                let free = (2..).map(|n| format!("{name}-{n}")).find(|n| settings.holder(n, agent).is_none());
                let message = format!(
                    "{name} is the name of another agent now ({}). Give this one another name: sw8shop agent \
                     unarchive {agent} --name {}",
                    holder.provider,
                    free.unwrap_or_default()
                );
                return Err(Error::new(ErrorCode::InvalidRequest, message));
            }
            if let Some(found) = settings.agents.iter_mut().find(|a| a.id == agent) {
                (found.name, found.archived) = (name.to_owned(), false);
            }
            Ok(())
        })
    }

    /// From the project and from this computer. The provider keeps the conversation.
    pub fn remove_agent(&self, project: ProjectId, agent: AgentId) -> Result<()> {
        self.change(project, |settings| {
            settings.agents.retain(|a| a.id != agent);
            Ok(())
        })?;
        self.forget_agent(agent).map_err(internal)
    }

    pub fn change_agent<T>(&self, id: AgentId, change: impl FnOnce(&mut AgentSettings) -> T) -> Result<T> {
        let missing = || Error::new(ErrorCode::NotFound, format!("no agent {id}"));
        let project = match self.stored_project(id).map_err(internal)? {
            Some(project) => project,
            None => {
                let all = self.agents(&HashSet::new()).map_err(internal)?;
                all.iter().find(|row| row.agent.id == id).ok_or_else(missing)?.agent.project
            }
        };
        self.change(project, |settings| {
            settings.agents.iter_mut().find(|agent| agent.id == id).map(change).ok_or_else(missing)
        })
    }

    /// The conversation of the agent can have content.
    pub fn set_used(&self, agent: AgentId) -> Result<()> {
        self.change_agent(agent, |agent| agent.used = true)
    }

    /// The next start makes a new conversation. The provider keeps the old one.
    pub fn forget_session(&self, agent: AgentId) -> Result<()> {
        self.change_agent(agent, |agent| (agent.session, agent.used) = (None, false))?;
        self.store_session(agent, None).map_err(internal)
    }

    /// Forgets the session and keeps it as one that a clear left. Returns it, unless nothing happened in it.
    pub fn leave_session(&self, agent: AgentId, line: Line) -> Result<Option<String>> {
        let left = self.change_agent(agent, |agent| {
            let used = std::mem::take(&mut agent.used);
            let session = agent.session.take().filter(|_| used).map(|session| session.id);
            if let Some(session) = &session {
                agent.cleared.push(Left { session: session.clone(), line: Some(line) });
            }
            session
        })?;
        self.store_session(agent, None).map_err(internal)?;
        Ok(left)
    }

    /// Goes back to a conversation that a clear left, and leaves the present one. `false`: no clear left it.
    /// It continues under a new id, because a copy of the project can have it too.
    pub fn take_back(&self, agent: AgentId, back: &str) -> Result<bool> {
        let found = self.change_agent(agent, |agent| {
            let Some(at) = agent.cleared.iter().position(|left| left.session == back) else { return false };
            agent.cleared.remove(at);
            let used = std::mem::replace(&mut agent.used, true);
            let now = agent.session.replace(Session { id: back.into(), copied: true });
            if let Some(session) = now.filter(|_| used) {
                agent.cleared.push(Left { session: session.id, line: None });
            }
            true
        })?;
        if found {
            self.store_session(agent, Some(back)).map_err(internal)?;
        }
        Ok(found)
    }

    pub fn used(&self, agent: AgentId) -> Result<bool> {
        self.change_agent(agent, |agent| agent.used)
    }

    /// The agent's conversation is now this one. `empty`: nothing has happened in it yet.
    pub fn saw_session(&self, agent: AgentId, native: &str, empty: bool) -> Result<()> {
        let now = Session { id: native.into(), copied: false };
        self.change_agent(agent, |agent| {
            if agent.session.as_ref() != Some(&now) {
                agent.session = Some(now);
                agent.used &= !empty;
            }
        })?;
        self.store_session(agent, Some(native)).map_err(internal)
    }

    /// Once for a database whose sessions are only those of the last starts, see `AgentSettings::row`.
    pub fn store_all_sessions(&self) -> Result<()> {
        if self.has_all_sessions().map_err(internal)? {
            return Ok(());
        }
        for project in self.projects().map_err(internal)? {
            if let Ok(Some(settings)) = read(&project.root)
                && settings.id == project.id
            {
                for agent in settings.agents {
                    let session = agent.session.as_ref().map(|session| &session.id[..]);
                    self.store_session(agent.id, session).map_err(internal)?;
                }
            }
        }
        self.set_all_sessions().map_err(internal)
    }
}

impl AgentSettings {
    /// `known`: what this computer stored at its last start.
    pub fn row(self, project: ProjectId, known: Option<AgentRow>) -> AgentRow {
        let (native_session, copied) = self.session.map(|s| (s.id, s.copied)).unzip();
        let mut lost_options = false;
        let (terminal, expected, setup, unsent_input, options) = known
            .map(|row| {
                // An agent can write project.json, and so give its own conversation the id of another agent,
                // which the user allowed more.
                let mut options = row.agent.options;
                if row.agent.native_session != native_session {
                    lost_options = !std::mem::take(&mut options).is_empty();
                }
                (row.agent.terminal, row.expected, row.setup, row.unsent_input, options)
            })
            .unwrap_or_default();
        AgentRow {
            agent: Agent {
                archived: self.archived,
                favorite: self.favorite,
                model: self.model,
                effort: self.effort,
                auto_compact: self.auto_compact,
                auto_compact_waits: None,
                limit: self.limit,
                folder: self.folder,
                // Only the database has them: the user allowed them for this computer, and a folder from
                // elsewhere must not.
                options,
                terminal,
                native_session,
                ..Agent::stopped(self.id, project, self.name, self.provider)
            },
            expected,
            setup,
            used: self.used,
            unsent_input,
            copied: copied.unwrap_or(false),
            lost_options,
        }
    }
}

impl Daemon {
    pub fn settings(&self, id: ProjectId) -> Result<Settings> {
        let project = self.project(id)?;
        self.db.lock().unwrap().settings(&project)
    }

    pub fn change<T>(&self, id: ProjectId, change: impl FnOnce(&mut Settings) -> Result<T>) -> Result<T> {
        self.db.lock().unwrap().change(id, change)
    }

    /// Makes the project in this folder usable. `root` is canonical.
    pub fn open_folder(&self, root: &Path) -> Result<ProjectId> {
        let _one = self.folders.lock().unwrap();
        let projects = self.db.lock().unwrap().projects().map_err(internal)?;
        let at_root = projects.iter().find(|p| p.root == root);
        let mut settings = read(root)?.ok_or_else(|| no_project(root))?;
        if let Some(project) = at_root.filter(|project| project.id == settings.id) {
            return Ok(project.id);
        }
        if let Some(project) = at_root {
            self.check_nothing_runs(project)?;
        }
        let known = projects.iter().find(|p| p.id == settings.id);
        let moved = match known {
            // Another computer had it. Nobody can know if the original is still there.
            None => false,
            // A link at the old place can lead to the new one.
            Some(old) => {
                sw8_platform::canonical(&old.root).is_ok_and(|old| old == root)
                    || !self.db.lock().unwrap().is_here(old)
            }
        };
        if let (true, Some(old)) = (moved, known) {
            self.check_nothing_runs(old)?;
        } else {
            let mut here = HashSet::new();
            for project in &projects {
                // One that nobody can read now cannot start either.
                if let Ok(Some(other)) = read(&project.root) {
                    here.extend(other.agents.into_iter().filter_map(|a| a.session).map(|s| s.id));
                }
            }
            if known.is_some() {
                // The original can have opened another conversation since the copy, and go back.
                here.extend(settings.agents.iter().filter_map(|a| a.session.as_ref()).map(|s| s.id.clone()));
            }
            settings.become_independent(&here);
            settings.name = free_name(&settings.name, root, &projects);
            write(root, &settings)?;
        }
        ignore_data(root);
        let db = self.db.lock().unwrap();
        db.place(&settings, root)?;
        // Its agents start only when the user wants them on this computer.
        if !projects.iter().any(|p| p.id == settings.id) {
            db.set_off(settings.id, true).map_err(internal)?;
        }
        Ok(settings.id)
    }

    pub fn check_nothing_runs(&self, project: &Project) -> Result<()> {
        match self.runs(project.id) {
            false => Ok(()),
            true => Err(Error::new(
                ErrorCode::InvalidRequest,
                format!("project {:?} still runs, switch it off before its folder moves", project.name),
            )),
        }
    }

    pub fn add_addon(&self, id: ProjectId, addon: &str) -> Result<()> {
        self.change(id, |settings| {
            settings.addons.insert(addon.into());
            Ok(())
        })
    }

    /// For work that can wait for a disk.
    pub async fn on_disk<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&Daemon) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let daemon = self.clone();
        tokio::task::spawn_blocking(move || work(&daemon)).await.map_err(internal)?
    }
}

pub fn gone(project: &Project) -> Error {
    let message = format!("project {:?}: its folder {} is gone", project.name, project.root.display());
    Error::new(ErrorCode::NotFound, message)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn a_link_in_a_foreign_project_leads_nowhere() {
        let top = std::env::temp_dir().join(format!("sw8-links-{}", Uuid::new_v4()));
        let (root, outside) = (top.join("project"), top.join("outside"));
        let agent = AgentId::new_v4();
        fs::create_dir_all(root.join(".sw8shop/files")).unwrap();
        fs::create_dir(&outside).unwrap();
        symlink(outside.join("new"), root.join(".sw8shop/files/.gitignore")).unwrap();
        symlink(&outside, root.join(".sw8shop/files").join(agent.to_string())).unwrap();
        files(&root).unwrap();
        assert!(file_folder(&root, agent, Uuid::new_v4()).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        let settings = Settings::new("p".into());
        fs::write(outside.join(SETTINGS), serde_json::to_vec(&settings).unwrap()).unwrap();
        symlink(outside.join(SETTINGS), root.join(".sw8shop").join(SETTINGS)).unwrap();
        assert!(read(&root).is_err());
        write(&root, &settings).unwrap();
        assert_eq!(read(&root).unwrap(), Some(settings));
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn a_permission_stays_with_its_conversation() {
        let top = std::env::temp_dir().join(format!("sw8-rights-{}", Uuid::new_v4()));
        let root = top.join("project");
        fs::create_dir_all(&root).unwrap();
        let db = Db::open(&top.join("state.db")).unwrap();
        let settings = Settings::new("p".into());
        write(&root, &settings).unwrap();
        db.place(&settings, &root).unwrap();
        let ids = [AgentId::new_v4(), AgentId::new_v4()];
        for (id, name) in ids.into_iter().zip(["careful", "free"]) {
            db.add_agent(&Agent::stopped(id, settings.id, name.into(), "robot".into())).unwrap();
        }
        let rows = || db.agents(&HashSet::new()).unwrap();
        let allowed = || rows().iter().filter(|row| !row.agent.options.is_empty()).count();
        let mut free = rows().remove(1);
        free.agent.options.insert("permission".into(), "all".into());
        db.store_agent(&rows()[0]).unwrap();
        db.store_agent(&free).unwrap();
        db.saw_session(ids[0], "one", false).unwrap();
        db.saw_session(ids[1], "two", false).unwrap();
        assert_eq!(allowed(), 1, "a new conversation of its own keeps it");

        let mut swapped = read(&root).unwrap().unwrap();
        (swapped.agents[0].id, swapped.agents[1].id) = (ids[1], ids[0]);
        write(&root, &swapped).unwrap();
        assert_eq!(allowed(), 0);
        db.store_all_sessions().unwrap();
        assert_eq!(allowed(), 1, "a database from before takes what is there");
        db.store_session(ids[1], None).unwrap();
        db.store_all_sessions().unwrap();
        assert_eq!(allowed(), 0, "only once");
        fs::remove_dir_all(top).unwrap();
    }
}
