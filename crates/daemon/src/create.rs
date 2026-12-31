//! New projects. `ProjectCreate` makes an empty one at once. A draft makes one from a conversation: it has
//! a setup agent, a normal agent of its own project in a folder of ours that no list shows. It proposes with
//! `sw8shop draft propose`, and only the approval of the user writes something: a new folder in
//! `Home::projects`, or the project in a folder that the user has, with agents that continue copies of its
//! old conversations.

use crate::{
    Daemon, Result, action, at,
    caller::Caller,
    history::{self, Undo},
    internal,
    package::{self, Adapter, Release},
    portable::{self, AgentSettings, Session, Settings},
};
use serde::{
    Deserialize, Serialize,
    de::{DeserializeOwned, Visitor},
};
use serde_json::Value;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, hash_map::Entry},
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};
use sw8_contract::agent::{Check, CheckAsk, DraftAddon, DraftLaunch, Forget};
use sw8_platform::Private;
use sw8_protocol::{
    AgentId, DraftId, Home, ProjectId, Size,
    client::{
        AddonReason, Agent, AgentState, Choice, Conversation, Draft, DraftInfo, DraftState, Error, ErrorCode,
        MOST_SUBMITTED, Model, Planner, Project, Proposal, ProposalText, ProposedAddon, ProposedAgent,
        ProviderConversations, TeamAgent,
    },
};
use uuid::Uuid;

const GUIDE: &str = "AGENTS.md";
/// Claude Code reads this one, and it only points to the guide.
const CLAUDE_GUIDE: &str = "CLAUDE.md";
const IMPORTS_GUIDE: &str = "@AGENTS.md\n";
/// In the home: the folder of new projects that the user chose on this computer.
const PROJECTS_FOLDER: &str = "projects-folder";
const DRAFT_FORMAT: u32 = 2;
/// The agent of a draft.
const SETUP: &str = "setup";
/// A draft without a proposal.
const UNTITLED: &str = "New project";
/// Its first `markdown` block is the `AGENTS.md` of a new project, which an agent also fills by hand.
const DRAFT_SKILL: &str = include_str!("../../../notes/prompts/skill-sw8shop-draft.md");

/// A folder of ours that goes away in any case.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(path: PathBuf) -> Result<Scratch> {
        DirBuilder::new().recursive(true).private().create(&path).map_err(|e| at(&path, e))?;
        Ok(Scratch(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn invalid(message: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::InvalidRequest, message)
}

impl Daemon {
    /// Where new projects go: the chosen folder, else the default one of the home.
    pub fn projects_folder(&self) -> PathBuf {
        fs::read_to_string(self.home.0.join(PROJECTS_FOLDER))
            .map_or_else(|_| self.home.projects(), PathBuf::from)
    }

    /// See `ProjectsFolder`.
    pub fn choose_projects_folder(&self, path: &Path) -> Result<()> {
        // A relative one would follow the working folder of the daemon.
        if !path.is_absolute() {
            return Err(invalid(format!("{}: the path must be absolute", path.display())));
        }
        fs::create_dir_all(path).map_err(|e| invalid(format!("{}: {e}", path.display())))?;
        let file = self.home.0.join(PROJECTS_FOLDER);
        fs::write(&file, path.to_string_lossy().as_bytes()).map_err(|e| at(&file, e))
    }

    fn planner(&self, provider: &str) -> Result<Arc<Release>> {
        let release = self.catalog.lock().unwrap().release(provider);
        let release = release.map_err(|e| Error::new(ErrorCode::NotFound, e))?;
        match &release.manifest.agent {
            Some(Adapter { plan: true, .. }) => Ok(release),
            _ => Err(invalid(format!("the addon {provider:?} cannot propose projects"))),
        }
    }

    pub async fn planners(&self) -> Result<Vec<Planner>> {
        let all = self.catalog.lock().unwrap().packages();
        let mut planners = vec![];
        for release in all.iter().filter_map(|package| self.planner(&package.id).ok()) {
            planners.push(self.check_planner(&release).await);
        }
        Ok(planners)
    }

    async fn check_planner(&self, release: &Release) -> Planner {
        let ask = CheckAsk { contract: 2 };
        let answer = self.ask_alone(release, &["plan", "check"], &ask, action::LONGEST_RUN);
        let check = match answer.await.map(serde_json::from_value::<Check>) {
            Ok(Ok(check)) => check,
            Ok(Err(e)) => Check { problem: Some(format!("it gave a wrong answer: {e}")), ..Check::default() },
            Err(e) => Check { problem: Some(e.message), ..Check::default() },
        };
        let package::Manifest { id, name, .. } = &release.manifest;
        Planner {
            provider: id.clone(),
            name: name.clone(),
            problem: check.problem,
            setup: check.setup && release.manifest.setup.is_some(),
            models: check
                .models
                .into_iter()
                .filter(|model| is_shown(&model.id) && is_shown(&model.name))
                .map(|model| Model { efforts: choices(model.efforts), ..model })
                .collect(),
            efforts: choices(check.efforts),
        }
    }

    /// In an empty folder of ours.
    pub async fn ask_alone(
        &self,
        release: &Release,
        verb: &[&str],
        ask: &impl Serialize,
        limit: Duration,
    ) -> Result<Value> {
        let adapter = release.manifest.agent.as_ref().ok_or_else(|| internal("it has no agents"))?;
        let empty = Scratch::new(self.home.plans().join(Uuid::new_v4().to_string()))?;
        let mut command = self.addon_command(release, &adapter.command, &empty.0)?;
        command.args(verb);
        let input = serde_json::to_vec(ask).map_err(internal)?;
        let output = action::run_for(limit, command.into(), input, ()).await?;
        serde_json::from_str(&output)
            .map_err(|e| Error::new(ErrorCode::ActionFailed, format!("it gave a wrong answer: {e}")))
    }

    /// The addons that a new project can have.
    pub fn offered(&self) -> Vec<Arc<Release>> {
        let catalog = self.catalog.lock().unwrap();
        catalog.packages().iter().filter_map(|p| catalog.release(&p.id).ok()).collect()
    }

    /// From the setup agent or the user. Nothing of it is trusted. The error has `problems` and every other
    /// problem, each on its own line and named by its place in the JSON, so that one more try is enough.
    /// `kept`: see `kept_for`.
    fn proposal(
        &self,
        answer: ProposalText,
        planner: &str,
        edited: bool,
        mut problems: Vec<String>,
        kept: &[ProviderConversations],
    ) -> Result<Proposal> {
        let p = &mut problems;
        shown(p, "name", &answer.name);
        // It becomes a folder in the default one, and a '/' or '..' would put it elsewhere.
        let folder = &answer.folder;
        let existing = Path::new(folder).is_absolute();
        let root = match existing {
            true => self.free_folder(Path::new(folder)).unwrap_or_else(|e| {
                p.push(format!("folder: {}", e.message));
                folder.into()
            }),
            false => {
                if !is_shown(folder) || folder.starts_with('.') || folder.contains('/') {
                    p.push(format!(
                        "folder {folder:?}: must be one folder name that does not start with '.', or the \
                         absolute path of a folder that exists"
                    ));
                }
                self.free_root(folder)
            }
        };
        // Each is made in the new folder, so no part may lead out of it.
        let mut folders = vec![];
        for (i, folder) in answer.folders.iter().enumerate() {
            let folder = folder.trim_end_matches('/');
            // On Windows one part between '/' can hold more of them, or a drive.
            let is_name = |part: &str| {
                let mut all = Path::new(part).components();
                matches!((all.next(), all.next()), (Some(Component::Normal(only)), None) if only == part)
            };
            if !folder.split('/').all(is_name) || folder.contains(char::is_control) {
                p.push(format!(
                    "folders[{i}] {folder:?}: must be folder names joined with '/', not '.' or '..'"
                ));
            } else if !folders.iter().any(|f| f == folder) {
                folders.push(folder.to_owned());
            }
        }
        let (mut creates, mut changes) = (vec![], vec![]);
        // Which of them, not yet with which text.
        match guides(&root, "") {
            Ok(all) => {
                for guide in all {
                    if guide.there { &mut changes } else { &mut creates }.push(guide.name.to_owned());
                }
            }
            Err(e) if existing => p.push(format!("folder: {}", e.message)),
            Err(_) => {}
        }
        creates.push(".sw8shop/".into());
        creates.extend(folders.iter().filter(|f| !root.join(f).is_dir()).map(|folder| format!("{folder}/")));

        let offered = self.offered();
        let find = |id: &str| offered.iter().find(|r| r.manifest.id == id);
        if answer.agents.is_empty() {
            p.push("agents: none, the first one leads".into());
        }
        let mut agents: Vec<ProposedAgent> = vec![];
        for (i, TeamAgent { name, owns, provider, model, effort, options, conversation }) in
            answer.agents.into_iter().enumerate()
        {
            shown(p, &format!("agents[{i}].name"), &name);
            if agents.iter().any(|other| other.name == name) {
                p.push(format!("agents[{i}].name {name:?}: another agent has it"));
            }
            text(p, &format!("agents[{i}].owns"), &owns);
            for (what, choice) in [("model", &model), ("effort", &effort)] {
                if let Some(choice) = choice {
                    shown(p, &format!("agents[{i}].{what}"), choice);
                }
            }
            let provider = provider.unwrap_or_else(|| planner.into());
            if find(&provider).is_none_or(|release| release.manifest.agent.is_none()) {
                p.push(format!("agents[{i}].provider {provider:?}: no addon here runs agents with this id"));
            }
            let conversation = conversation.and_then(|id| {
                let mut found = kept.iter().filter(|k| k.provider == provider).flat_map(|k| &k.conversations);
                let found = found.find(|c| c.id == id).cloned();
                let taken = agents.iter().any(|a| a.conversation.as_ref().is_some_and(|c| c.id == id));
                let at = format!("agents[{i}].conversation {id:?}");
                if !existing {
                    p.push(format!("{at}: folder must be the absolute path of the folder that has it"));
                } else if taken {
                    p.push(format!("{at}: another agent continues it"));
                } else if found.is_none() {
                    let why = kept.iter().find(|k| k.provider == provider).and_then(|k| k.problem.clone());
                    let why = why.unwrap_or_else(|| "it is not one of this folder".into());
                    p.push(format!("{at}: {provider:?} cannot continue it: {why}"));
                }
                found
            });
            agents.push(ProposedAgent { name, provider, owns, model, effort, options, conversation });
        }

        let mut reasons = BTreeMap::new();
        for (i, AddonReason { id, reason }) in answer.addons.into_iter().enumerate() {
            if find(&id).is_none() {
                p.push(format!("addons[{i}].id {id:?}: no addon with this id is installed here"));
            }
            text(p, &format!("addons[{i}].reason"), &reason);
            reasons.insert(id, reason);
        }
        let needed: HashSet<_> = agents.iter().map(|agent| &agent.provider[..]).collect();
        // Only in the order and with the names of this computer.
        let addons = offered.iter().filter_map(|release| {
            let package::Manifest { id, name, .. } = &release.manifest;
            let required = needed.contains(&id[..]);
            let reason = reasons.remove(id).filter(|reason| !(required && reason.trim().is_empty()));
            let reason = reason.or_else(|| required.then(|| "It runs the agents.".into()))?;
            Some(ProposedAddon { id: id.clone(), name: name.clone(), reason, required })
        });
        let addons = addons.collect();

        text(p, "workflow", &answer.workflow);
        for (i, rule) in answer.rules.iter().enumerate() {
            text(p, &format!("rules[{i}]"), rule);
        }
        text(p, "summary", &answer.summary);
        text(p, "first_task", &answer.first_task);
        refuse(problems)?;
        Ok(Proposal {
            revision: Uuid::new_v4(),
            edited,
            name: answer.name,
            root,
            existing,
            creates,
            changes,
            folders,
            agents,
            addons,
            workflow: answer.workflow,
            rules: answer.rules,
            first_task: answer.first_task,
            summary: answer.summary,
        })
    }

    /// The conversations that the agents of this proposal can continue. Only asked for when one does.
    async fn kept_for(&self, answer: &ProposalText) -> Vec<ProviderConversations> {
        let folder = Path::new(&answer.folder);
        match folder.is_absolute() && answer.agents.iter().any(|agent| agent.conversation.is_some()) {
            true => self.conversations(folder).await.unwrap_or_default(),
            false => vec![],
        }
    }

    /// A folder of the user that can become a project.
    fn free_folder(&self, path: &Path) -> Result<PathBuf> {
        let root = Daemon::folder_at(path)?;
        if self.is_of_draft(&root) {
            return Err(invalid(format!("{} belongs to a draft", root.display())));
        }
        match portable::read(&root)? {
            Some(there) => Err(invalid(format!(
                "{} is the sw8shop project {:?} already, open it instead",
                root.display(),
                there.name
            ))),
            None => Ok(root),
        }
    }

    fn is_of_draft(&self, root: &Path) -> bool {
        let drafts = self.home.drafts();
        root.starts_with(sw8_platform::canonical(&drafts).unwrap_or(drafts))
    }

    /// A folder in the default one that nobody has.
    fn free_root(&self, folder: &str) -> PathBuf {
        let all = self.projects_folder();
        let names = std::iter::once(folder.to_owned()).chain((2..).map(|n| format!("{folder}-{n}")));
        let mut roots = names.map(|name| all.join(name));
        roots.find(|root| fs::symlink_metadata(root).is_err()).expect("the names never end")
    }

    fn settings_of(&self, proposal: &Proposal, imported: &[Option<Conversation>]) -> Result<Settings> {
        let projects = self.db.lock().unwrap().projects().map_err(internal)?;
        let mut settings = Settings::new(portable::free_name(&proposal.name, &proposal.root, &projects));
        for addon in &proposal.addons {
            let found = self.catalog.lock().unwrap().release(&addon.id);
            found.map_err(|e| Error::new(ErrorCode::NotFound, e))?;
            settings.addons.insert(addon.id.clone());
        }
        for (agent, imported) in proposal.agents.iter().zip(imported) {
            settings.agents.push(AgentSettings {
                id: Uuid::new_v4(),
                name: agent.name.clone(),
                archived: false,
                favorite: false,
                provider: agent.provider.clone(),
                model: agent.model.clone(),
                effort: agent.effort.clone(),
                auto_compact: None,
                cleared: vec![],
                limit: None,
                continued: false,
                folder: imported.as_ref().and_then(|c| history::inside(&proposal.root, &c.folder)),
                used: imported.is_some(),
                session: imported.as_ref().map(|c| Session { id: c.id.clone(), copied: true }),
            });
        }
        Ok(settings)
    }

    /// In the user's folder: `project.json` comes last, and a failure before it takes all back.
    fn write_into(&self, proposal: &Proposal, settings: &Settings) -> Result<()> {
        let root = &proposal.root;
        self.check_nothing_runs_in(root)?;
        let mut undo = Undo::default();
        for guide in guides(root, &guide_text(proposal))? {
            undo.write(&guide.path, &guide.text).map_err(|e| at(&guide.path, e))?;
        }
        for inner in &proposal.folders {
            undo.folders(root, inner).map_err(|e| at(&root.join(inner), e))?;
        }
        portable::write(root, settings)?;
        undo.keep();
        Ok(())
    }

    /// All or nothing: the folder is there with everything, or not at all.
    fn write_project(&self, proposal: &Proposal, settings: &Settings) -> Result<PathBuf> {
        // On the same disk, so that a rename brings it to its place.
        let parent = self.projects_folder();
        fs::create_dir_all(&parent).map_err(|e| at(&parent, e))?;
        let parent = sw8_platform::canonical(&parent).map_err(|e| at(&parent, e))?;
        let new = Scratch::new(parent.join(format!(".sw8shop-new-{}", Uuid::new_v4())))?;
        portable::write(&new.0, settings)?;
        let guide = guide_text(proposal);
        for (file, text) in [(GUIDE, &guide[..]), (CLAUDE_GUIDE, IMPORTS_GUIDE)] {
            fs::write(new.0.join(file), text).map_err(|e| at(&new.0.join(file), e))?;
        }
        for inner in &proposal.folders {
            fs::create_dir_all(new.0.join(inner)).map_err(|e| at(&new.0.join(inner), e))?;
        }
        let root = parent.join(proposal.root.file_name().unwrap_or_default());
        // Fails if somebody made it meanwhile. The rename takes only an empty one.
        fs::create_dir(&root).map_err(|e| at(&root, e))?;
        if let Err(e) = fs::rename(&new.0, &root) {
            let _ = fs::remove_dir(&root);
            return Err(internal(format!("nothing was created in {}: {e}", root.display())));
        }
        Ok(root)
    }

    /// The settings of the agents stay on this computer, like those of a control.
    fn store_rows(&self, project: ProjectId, proposal: &Proposal) -> Result<()> {
        let db = self.db.lock().unwrap();
        let rows = db.agents(&HashSet::new()).map_err(internal)?;
        for mut row in rows.into_iter().filter(|row| row.agent.project == project) {
            let agent = proposal.agents.iter().find(|agent| agent.name == row.agent.name);
            let options = agent.map(|agent| agent.options.clone()).unwrap_or_default();
            if !options.is_empty() {
                row.agent.options = options;
                db.store_agent(&row).map_err(internal)?;
            }
        }
        Ok(())
    }

    /// The project that was in this folder can still have terminals.
    fn check_nothing_runs_in(&self, root: &Path) -> Result<()> {
        let projects = self.db.lock().unwrap().projects().map_err(internal)?;
        projects.iter().find(|p| p.root == root).map_or(Ok(()), |old| self.check_nothing_runs(old))
    }

    pub fn open_project(&self, path: &Path) -> Result<Project> {
        let root = Daemon::folder_at(path)?;
        if self.is_of_draft(&root) {
            return Err(portable::no_project(&root));
        }
        self.project(self.open_folder(&root)?)
    }

    /// See `ProjectCreate`.
    pub fn create_project(&self, name: String, path: Option<PathBuf>) -> Result<Project> {
        if !is_shown(&name) {
            return Err(invalid(format!(
                "{name:?}: a name needs a visible character and no control characters"
            )));
        }
        let default = path.is_none();
        let path = match path {
            Some(path) if path.is_absolute() => path,
            Some(path) => return Err(invalid(format!("{}: the path must be absolute", path.display()))),
            // `a/b` or `..` would put it in another folder than a new one in the default folder.
            None if Path::new(&name).file_name() != Some(name.as_ref()) => {
                return Err(invalid(format!("{name:?} cannot be a folder name, so give the project a path")));
            }
            None => self.projects_folder().join(&name),
        };
        // A folder that the user names can be in a repository, and one that exists can hold files.
        let made = default && !path.exists();
        let _one = self.folders.lock().unwrap();
        let there = sw8_platform::canonical(&path).ok();
        self.check_free(&name, |other| Some(&other.root) != there.as_ref())?;
        fs::create_dir_all(&path).map_err(|e| invalid(format!("{}: {e}", path.display())))?;
        let root = Daemon::folder_at(&path)?;
        if let Some(there) = portable::read(&root)? {
            let here = self.db.lock().unwrap().project(there.id).map_err(internal)?;
            let message = match here.is_some_and(|p| p.root == root) {
                true => format!("project {:?} is in {} and open already", there.name, root.display()),
                false => format!(
                    "{} has a sw8shop project already. Open it with: sw8shop project open {root:?}",
                    root.display()
                ),
            };
            return Err(invalid(message));
        }
        self.check_nothing_runs_in(&root)?;
        let settings = Settings::new(name);
        portable::write(&root, &settings)?;
        portable::ignore_data(&root);
        let db = self.db.lock().unwrap();
        db.place(&settings, &root)?;
        db.set_off(settings.id, true).map_err(internal)?;
        drop(db);
        if made {
            self.made_folders.lock().unwrap().insert(root);
        }
        self.project(settings.id)
    }
}

/// What the file of a draft has. The conversation is the setup agent's own, in its CLI.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Stored {
    format: u32,
    provider: String,
    model: Option<String>,
    effort: Option<String>,
    /// The user's name for it.
    named: Option<String>,
    /// The setup agent's.
    called: Option<String>,
    /// Of the message box.
    unsent: String,
    /// The saved version.
    proposal: Option<Proposal>,
    /// A newer one of the setup agent while the saved version is the user's.
    suggestion: Option<Proposal>,
    updated: u64,
    /// Its setup agent runs, also after a restart of the daemon.
    on: bool,
}

impl Stored {
    /// The project gets the user's name for the draft.
    fn use_name(&mut self) {
        let Some(name) = &self.named else { return };
        for proposal in self.proposal.iter_mut().chain(&mut self.suggestion).filter(|p| p.name != *name) {
            (proposal.name, proposal.revision) = (name.clone(), Uuid::new_v4());
        }
    }
}

pub struct Live {
    stored: Stored,
    /// Its file is gone then.
    created: Option<(Project, AgentId)>,
}

/// The drafts of this computer. One that cannot be read stays as it is, for the user to look at.
pub fn load(home: &Home) -> HashMap<DraftId, Live> {
    let mut all = HashMap::new();
    for entry in fs::read_dir(home.drafts()).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        // The folders of the setup agents are next to the files.
        let id =
            name.to_str().and_then(|name| name.strip_suffix(".json")).and_then(|id| Uuid::parse_str(id).ok());
        let Some(id) = id else {
            // The daemon ended during a write.
            if name.as_encoded_bytes().starts_with(b".new-") {
                let _ = fs::remove_file(&path);
            }
            continue;
        };
        let read = fs::read(&path).map_err(|e| e.to_string());
        match read.and_then(|text| serde_json::from_slice::<Stored>(&text).map_err(|e| e.to_string())) {
            Ok(stored) if stored.format == DRAFT_FORMAT => {
                all.insert(id, Live { stored, created: None });
            }
            Ok(stored) => eprintln!(
                "draft {}: this sw8shop knows format {DRAFT_FORMAT}, not {}",
                path.display(),
                stored.format
            ),
            Err(e) => eprintln!("draft {} cannot be read: {e}", path.display()),
        }
    }
    all
}

fn file(home: &Home, id: DraftId) -> PathBuf {
    home.drafts().join(format!("{id}.json"))
}

/// All or nothing, also after a crash. Only the user can read it.
fn save(home: &Home, id: DraftId, stored: &mut Stored) -> Result<()> {
    stored.updated = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let folder = home.drafts();
    DirBuilder::new().recursive(true).private().create(&folder).map_err(|e| at(&folder, e))?;
    let (new, path) = (folder.join(format!(".new-{}", Uuid::new_v4())), file(home, id));
    let write = || {
        let mut file = OpenOptions::new().write(true).create_new(true).private().open(&new)?;
        serde_json::to_writer(&mut file, stored)?;
        file.flush()?;
        file.sync_all()?;
        fs::rename(&new, &path)
    };
    write().map_err(|e: io::Error| {
        let _ = fs::remove_file(&new);
        at(&path, e)
    })
}

fn no_draft(id: DraftId) -> Error {
    Error::new(ErrorCode::NotFound, format!("no draft {id}, it was deleted"))
}

fn no_open_draft(id: DraftId) -> Error {
    Error::new(ErrorCode::NotFound, format!("no open draft {id}"))
}

fn conflict(message: &str) -> Error {
    Error::new(ErrorCode::Conflict, message)
}

fn created_already() -> Error {
    conflict("the project of this draft is created already")
}

fn runs(agent: &Agent) -> bool {
    matches!(agent.state, AgentState::Starting | AgentState::Running | AgentState::Stopping)
}

impl Live {
    pub fn on(&self) -> bool {
        self.created.is_none() && self.stored.on
    }

    fn title(&self) -> String {
        let s = &self.stored;
        let proposed = s.proposal.as_ref().map(|proposal| &proposal.name);
        s.named.as_ref().or(s.called.as_ref()).or(proposed).map_or(UNTITLED.into(), String::clone)
    }

    fn state(&self, agent: Option<&Agent>) -> DraftState {
        match (&self.created, agent) {
            (Some(_), _) => DraftState::Created,
            (_, Some(agent)) if runs(agent) => DraftState::Running,
            _ => DraftState::Idle,
        }
    }

    fn info(&self, draft: DraftId, agent: Option<Agent>) -> Draft {
        let s = &self.stored;
        let (project, lead) = self.created.clone().unzip();
        Draft {
            draft,
            title: self.title(),
            provider: s.provider.clone(),
            model: s.model.clone(),
            effort: s.effort.clone(),
            unsent: s.unsent.clone(),
            state: self.state(agent.as_ref()),
            agent: agent.filter(|_| self.created.is_none()),
            proposal: s.proposal.clone(),
            suggestion: s.suggestion.clone(),
            project,
            lead,
            updated: s.updated,
        }
    }
}

impl Daemon {
    /// The only agent in the project of the draft.
    fn setup_agent(&self, draft: DraftId) -> Option<Agent> {
        self.agents().ok()?.into_iter().find(|agent| agent.project == draft)
    }

    pub fn drafts(&self) -> Vec<DraftInfo> {
        let agents = self.agents().unwrap_or_default();
        let all = self.drafts.lock().unwrap();
        let mut list: Vec<_> = all
            .iter()
            .filter(|(_, live)| live.created.is_none())
            .map(|(id, live)| {
                let agent = agents.iter().find(|agent| agent.project == *id);
                DraftInfo {
                    draft: *id,
                    title: live.title(),
                    updated: live.stored.updated,
                    state: live.state(agent),
                    agent: agent.map(|agent| agent.id),
                    proposal: live.stored.proposal.is_some(),
                }
            })
            .collect();
        list.sort_by_key(|info| (Reverse(info.updated), info.draft));
        list
    }

    pub fn draft(&self, id: DraftId) -> Result<Draft> {
        let agent = self.setup_agent(id);
        let all = self.drafts.lock().unwrap();
        Ok(all.get(&id).ok_or_else(|| no_draft(id))?.info(id, agent))
    }

    /// Nothing for any other project: its agents run while the project is on.
    pub fn power_draft(&self, project: ProjectId, on: bool) -> Result<()> {
        let mut all = self.drafts.lock().unwrap();
        match all.get_mut(&project).filter(|live| live.created.is_none()) {
            Some(live) if live.stored.on != on => {
                live.stored.on = on;
                save(&self.home, project, &mut live.stored)
            }
            _ => Ok(()),
        }
    }

    /// The first save makes the folder, the project and the setup agent of the draft.
    pub async fn save_draft(
        self: &Arc<Self>,
        id: DraftId,
        provider: String,
        model: Option<String>,
        effort: Option<String>,
        text: String,
    ) -> Result<Draft> {
        for choice in [&provider].into_iter().chain(&model).chain(&effort) {
            if !is_shown(choice) {
                return Err(invalid(format!("the choice {choice:?} is empty or has control characters")));
            }
        }
        // The window sends it with one `Submit`, which takes no more.
        if text.len() > MOST_SUBMITTED {
            return Err(invalid(format!("the message has more than {MOST_SUBMITTED} bytes")));
        }
        self.planner(&provider)?;
        let before = {
            let mut all = self.drafts.lock().unwrap();
            let live = match all.entry(id) {
                Entry::Occupied(live) => live.into_mut(),
                Entry::Vacant(new) => {
                    self.setup_project(id, &provider, &model, &effort)?;
                    let (provider, model, effort) = (provider.clone(), model.clone(), effort.clone());
                    let stored =
                        Stored { format: DRAFT_FORMAT, provider, model, effort, ..Stored::default() };
                    new.insert(Live { stored, created: None })
                }
            };
            if live.created.is_some() {
                return Err(created_already());
            }
            let s = &mut live.stored;
            s.unsent = text;
            save(&self.home, id, s)?;
            (s.provider.clone(), s.model.clone(), s.effort.clone())
        };
        if before != (provider.clone(), model.clone(), effort.clone()) {
            self.change_setup(id, provider, model, effort).await?;
        }
        self.draft(id)
    }

    fn setup_project(
        &self,
        id: DraftId,
        provider: &str,
        model: &Option<String>,
        effort: &Option<String>,
    ) -> Result<()> {
        let root = self.home.drafts().join(id.to_string());
        DirBuilder::new().recursive(true).private().create(&root).map_err(|e| at(&root, e))?;
        let mut settings = Settings { id, ..Settings::new(UNTITLED.into()) };
        settings.addons.insert(provider.into());
        settings.agents.push(AgentSettings {
            id: Uuid::new_v4(),
            name: SETUP.into(),
            archived: false,
            favorite: false,
            provider: provider.into(),
            model: model.clone(),
            effort: effort.clone(),
            auto_compact: None,
            cleared: vec![],
            limit: None,
            continued: false,
            folder: None,
            used: false,
            session: None,
        });
        portable::write(&root, &settings)?;
        self.db.lock().unwrap().place(&settings, &root)
    }

    /// Another provider, model or effort. A running setup agent goes on with them in the same conversation.
    async fn change_setup(
        self: &Arc<Self>,
        id: DraftId,
        provider: String,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<()> {
        let agent = self.setup_agent(id).ok_or_else(|| internal(format!("draft {id} has no setup agent")))?;
        let other = agent.provider != provider;
        if other && self.agent(agent.id)?.used {
            return Err(conflict("the setup agent was used, start a new draft for another provider"));
        }
        let size = runs(&agent).then(|| {
            let shown = agent.terminal.and_then(|t| self.terminal(t).ok()).map(|t| t.info().size);
            shown.unwrap_or(Size { cols: 80, rows: 24 })
        });
        if size.is_some() {
            self.stop_agent(agent.id).await?;
        }
        let setup = self.change(id, |settings| {
            // Another agent: a conversation of the other CLI is not its own.
            let new = if other { Uuid::new_v4() } else { agent.id };
            if other {
                settings.addons = BTreeSet::from([provider.clone()]);
            }
            for agent in &mut settings.agents {
                (agent.model, agent.effort) = (model.clone(), effort.clone());
                if other {
                    (agent.id, agent.provider, agent.session) = (new, provider.clone(), None);
                }
            }
            Ok(new)
        })?;
        {
            let mut all = self.drafts.lock().unwrap();
            let live = all.get_mut(&id).ok_or_else(|| no_draft(id))?;
            let s = &mut live.stored;
            (s.provider, s.model, s.effort) = (provider, model, effort);
            save(&self.home, id, s)?;
        }
        // Not when the switch turned the draft off meanwhile.
        if let Some(size) = size
            && let Err(e) = self.start_agent(setup, size, crate::agent::Run::ByItself).await
            && e.code != ErrorCode::NotEnabled
        {
            return Err(e);
        }
        Ok(())
    }

    pub fn draft_launch(&self, project: ProjectId) -> Option<DraftLaunch> {
        let all = self.drafts.lock().unwrap();
        let live = all.get(&project).filter(|live| live.created.is_none())?;
        let offered = self.offered();
        let addons = offered.iter().map(|r| {
            let package::Manifest { id, name, description, .. } = &r.manifest;
            DraftAddon { id: id.clone(), name: name.clone(), description: description.clone() }
        });
        Some(DraftLaunch { title: live.title(), addons: addons.collect() })
    }

    /// See `Request::DraftTitle`.
    pub fn title_draft(&self, draft: Option<DraftId>, title: String, caller: &Caller) -> Result<Draft> {
        let id = self.which_draft(draft, caller)?;
        let by_its_agent = matches!(caller, Caller::Agent { project, .. } if *project == id);
        if by_its_agent || !title.is_empty() {
            crate::agent::check_name(&title)?;
        }
        let agent = self.setup_agent(id);
        let mut all = self.drafts.lock().unwrap();
        let live = all.get_mut(&id).filter(|live| live.created.is_none()).ok_or_else(|| no_open_draft(id))?;
        let s = &mut live.stored;
        match by_its_agent {
            true => s.called = Some(title),
            false => s.named = Some(title).filter(|title| !title.is_empty()),
        }
        s.use_name();
        save(&self.home, id, s)?;
        Ok(live.info(id, agent))
    }

    /// From the setup agent of the draft. The text goes back to that agent.
    pub async fn propose_draft(
        &self,
        draft: Option<DraftId>,
        caller: &Caller,
        mut answer: Value,
    ) -> Result<String> {
        let id = self.which_draft(draft, caller)?;
        let mut problems = unknown_fields(&mut answer);
        let answer: ProposalText = match serde_json::from_value(answer) {
            Ok(answer) => answer,
            Err(e) => {
                problems.push(e.to_string());
                return Err(invalid(problems.join("\n")));
            }
        };
        let kept = self.kept_for(&answer).await;
        let mut all = self.drafts.lock().unwrap();
        let live = all.get_mut(&id).filter(|live| live.created.is_none());
        let s = &mut live.ok_or_else(|| no_open_draft(id))?.stored;
        let proposal = self.proposal(answer, &s.provider, false, problems, &kept)?;
        let name = proposal.name.clone();
        let open = proposal.agents.iter().filter_map(|agent| {
            let open = agent.conversation.as_ref().filter(|c| c.running == Some(true))?;
            Some(format!(
                "\nThe conversation {:?} of {} is open in another program now. The agent continues a copy, so \
                 the two go apart. Tell the user.",
                open.title, agent.name
            ))
        });
        let open: String = open.collect();
        let theirs = s.proposal.as_ref().is_some_and(|saved| saved.edited);
        match theirs {
            true => s.suggestion = Some(proposal),
            false => {
                s.called = Some(proposal.name.clone());
                s.proposal = Some(proposal);
            }
        }
        let renamed = s.named.as_ref().filter(|named| **named != name).map_or(String::new(), |named| {
            format!(" The user named the draft {named:?}, so the proposal has that name instead of {name:?}.")
        });
        let name = s.named.clone().unwrap_or(name);
        s.use_name();
        save(&self.home, id, s)?;
        let told = match theirs {
            true => format!(
                "The user edited the proposal, so {name:?} waits for the user's yes and replaces their version \
                 only then. Tell the user so. `sw8shop draft show` shows their version."
            ),
            false => format!(
                "The user sees the proposal {name:?} now and can approve it. Propose again to change it."
            ),
        };
        Ok(told + &renamed + &open)
    }

    /// The draft that the request names, else the one whose setup agent asks: in a terminal of ours, the
    /// CLI leaves it out, so that the agent can run it in any folder.
    fn which_draft(&self, draft: Option<DraftId>, caller: &Caller) -> Result<DraftId> {
        match (draft, caller) {
            (Some(draft), _) => Ok(draft),
            (None, Caller::Agent { project, .. }) if self.drafts.lock().unwrap().contains_key(project) => {
                Ok(*project)
            }
            (None, _) => Err(invalid("only the setup agent of a draft can do this, in its own terminal")),
        }
    }

    /// For the setup agent of the draft: the saved version, to revise it.
    pub fn show_draft(&self, draft: Option<DraftId>, caller: &Caller) -> Result<String> {
        let id = self.which_draft(draft, caller)?;
        let all = self.drafts.lock().unwrap();
        let live = all.get(&id).filter(|live| live.created.is_none()).ok_or_else(|| no_open_draft(id))?;
        match &live.stored.proposal {
            Some(saved) => serde_json::to_string_pretty(&saved.text()).map_err(internal),
            None => Ok("There is no proposal yet.".into()),
        }
    }

    /// The user's version of `revision`. If the setup agent proposed after it, the agent's one becomes the
    /// suggestion, so that nothing of either is lost.
    pub async fn edit_draft(&self, id: DraftId, revision: Uuid, edited: ProposalText) -> Result<Draft> {
        let kept = self.kept_for(&edited).await;
        let agent = self.setup_agent(id);
        let mut all = self.drafts.lock().unwrap();
        let live = all.get_mut(&id).ok_or_else(|| no_draft(id))?;
        if live.created.is_some() {
            return Err(created_already());
        }
        let s = &mut live.stored;
        if s.proposal.is_none() {
            return Err(conflict("there is no proposal to edit yet"));
        }
        let saved = s.proposal.take_if(|saved| saved.revision == revision || !saved.edited);
        let Some(saved) = saved else {
            return Err(conflict("another version is saved now, look again"));
        };
        let proposal = match self.proposal(edited, &s.provider, true, vec![], &kept) {
            Ok(proposal) => proposal,
            Err(e) => {
                s.proposal = Some(saved);
                return Err(e);
            }
        };
        if proposal.name != saved.name {
            s.named = Some(proposal.name.clone());
        }
        if saved.revision != revision {
            s.suggestion = Some(saved);
        }
        s.proposal = Some(proposal);
        s.use_name();
        save(&self.home, id, s)?;
        Ok(live.info(id, agent))
    }

    pub fn answer_suggestion(&self, id: DraftId, revision: Uuid, accept: bool) -> Result<Draft> {
        let agent = self.setup_agent(id);
        let mut all = self.drafts.lock().unwrap();
        let live = all.get_mut(&id).ok_or_else(|| no_draft(id))?;
        // Its file is gone, and a save would bring it back as a draft after a restart.
        if live.created.is_some() {
            return Err(created_already());
        }
        let s = &mut live.stored;
        let suggestion = s.suggestion.take_if(|suggestion| suggestion.revision == revision);
        let suggestion = suggestion.ok_or_else(|| conflict("there is another suggestion now, look again"))?;
        if accept {
            // The user's now, like an edit.
            s.called = Some(suggestion.name.clone());
            s.proposal = Some(Proposal { edited: true, ..suggestion });
        }
        save(&self.home, id, s)?;
        Ok(live.info(id, agent))
    }

    /// Ends the setup agent and removes all of the draft. Its CLI deletes the conversation that the draft
    /// began, if it can. The answer says if it did.
    pub async fn delete_draft(self: &Arc<Self>, id: DraftId) -> Result<String> {
        let forgot = self.end_setup(id, true).await?;
        self.drafts.lock().unwrap().remove(&id);
        match fs::remove_file(file(&self.home, id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(internal(e)),
            _ => {}
        }
        Ok(match forgot {
            None => "The draft is deleted.".into(),
            Some(Ok(())) => "The draft and its conversation are deleted.".into(),
            Some(Err(e)) => {
                format!("The draft is deleted. Its conversation stays in the history of its CLI: {e}")
            }
        })
    }

    /// `forget`: also the conversation that the setup agent began. `None`: it began none.
    async fn end_setup(self: &Arc<Self>, id: DraftId, forget: bool) -> Result<Option<Result<()>>> {
        let mut forgot = None;
        if let Some(agent) = self.setup_agent(id) {
            let agent = self.stop_agent(agent.id).await?;
            let origin = self.db.lock().unwrap().origin(agent.id).map_err(internal)?;
            if forget && let Some(session) = origin {
                let ask = Forget { contract: 1, session };
                let release = self.release_of(id, &agent.provider);
                forgot = Some(match release {
                    Ok(release) => {
                        self.ask_alone(&release, &["forget"], &ask, action::LONGEST_RUN).await.map(drop)
                    }
                    Err(e) => Err(e),
                });
            }
        }
        self.db.lock().unwrap().forget_project(id).map_err(internal)?;
        let folder = self.home.drafts().join(id.to_string());
        match fs::remove_dir_all(&folder) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(at(&folder, e)),
            _ => Ok(forgot),
        }
    }

    /// Writes the approved project and starts its team, then ends the draft like a delete. Only the
    /// first call starts the team, so a retry after a failed end only ends the draft.
    pub async fn create_draft(self: &Arc<Self>, id: DraftId, revision: Uuid) -> Result<Draft> {
        let (draft, new) = {
            // A second call waits, and then finds the project.
            let lock = self.project_lock(id);
            let _alone = lock.write().await;
            let (imported, begun) = self.import_chosen(id, revision).await?;
            let written = self.on_disk(move |daemon| daemon.write_draft(id, revision, imported)).await?;
            drop(begun);
            written
        };
        if let Some(project) = new {
            let team = self.team(project)?;
            // Only one that sw8shop made itself.
            if draft.proposal.as_ref().is_some_and(|proposal| !proposal.existing) {
                let root = self.project(project)?.root;
                self.new_folders.lock().unwrap().extend(team.iter().map(|id| (*id, root.clone())));
            }
            self.start_soon(team, crate::agent::FIRST_SIZE);
        }
        self.end_setup(id, false).await?;
        Ok(draft)
    }

    /// The project of a draft follows its file. Without the file it goes: the approval ended before the
    /// draft did, or the file cannot be read, and its setup agent must not start. Without its row, as in
    /// a new state.db, it comes back from its folder, and its setup agent goes on in its conversation.
    pub fn place_drafts(&self) -> Result<()> {
        let drafts = self.drafts.lock().unwrap();
        let db = self.db.lock().unwrap();
        let projects = db.projects().map_err(internal)?;
        for project in &projects {
            if project.root.starts_with(self.home.drafts()) && !drafts.contains_key(&project.id) {
                db.forget_project(project.id).map_err(internal)?;
            }
        }
        for id in drafts.keys().filter(|id| !projects.iter().any(|p| p.id == **id)) {
            let root = self.home.drafts().join(id.to_string());
            match portable::read(&root) {
                Ok(Some(settings)) if settings.id == *id => db.place(&settings, &root)?,
                _ => eprintln!("draft {id}: {} holds no project of it", root.display()),
            }
        }
        Ok(())
    }

    /// Copies the conversations that the agents of the approved proposal continue into its folder, one for
    /// each agent. `Begun` removes them again if no project follows.
    async fn import_chosen(
        &self,
        id: DraftId,
        revision: Uuid,
    ) -> Result<(Vec<Option<Conversation>>, Option<Begun>)> {
        let proposal = {
            let all = self.drafts.lock().unwrap();
            let live = all.get(&id).filter(|live| live.created.is_none());
            live.and_then(|live| live.stored.proposal.clone())
                .filter(|p| p.existing && p.revision == revision)
        };
        // `write_draft` says what is wrong.
        let Some(proposal) = proposal else { return Ok((vec![], None)) };
        self.free_folder(&proposal.root)?;
        let begun = Begun::new(proposal.root.join(portable::FOLDER))?;
        let mut imported = vec![];
        for agent in &proposal.agents {
            imported.push(match &agent.conversation {
                Some(chosen) => {
                    let release = self.catalog.lock().unwrap().release(&agent.provider);
                    let release = release.map_err(|e| Error::new(ErrorCode::NotFound, e))?;
                    let copy = self.import(&release, &proposal.root, &chosen.id).await;
                    Some(copy.map_err(|e| Error::new(e.code, format!("{}: {}", agent.name, e.message)))?)
                }
                None => None,
            });
        }
        Ok((imported, Some(begun)))
    }

    /// With the new project, the first time. `imported`: for each agent, in a folder of the user.
    fn write_draft(
        &self,
        id: DraftId,
        revision: Uuid,
        mut imported: Vec<Option<Conversation>>,
    ) -> Result<(Draft, Option<ProjectId>)> {
        let mut all = self.drafts.lock().unwrap();
        let live = all.get_mut(&id).ok_or_else(|| no_draft(id))?;
        if live.created.is_some() {
            return Ok((live.info(id, None), None));
        }
        let s = &mut live.stored;
        let proposal = s
            .proposal
            .as_mut()
            .filter(|proposal| proposal.revision == revision)
            .ok_or_else(|| conflict("another version is saved now, look again"))?;
        let folder = self.projects_folder();
        let moved = proposal.root.parent() != Some(&folder);
        if !proposal.existing && (moved || fs::symlink_metadata(&proposal.root).is_ok()) {
            let name = proposal.root.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let taken = match moved {
                true => format!("new projects go to {} now, look at the new folder", folder.display()),
                false => format!("{} exists now, look at the new folder", proposal.root.display()),
            };
            proposal.root = self.free_root(&name);
            proposal.revision = Uuid::new_v4();
            save(&self.home, id, s)?;
            return Err(conflict(&taken));
        }
        imported.resize(proposal.agents.len(), None);
        // Until the database has it, nobody else may find the folder.
        let _one = self.folders.lock().unwrap();
        let settings = self.settings_of(proposal, &imported)?;
        let root = match proposal.existing {
            true => {
                self.write_into(proposal, &settings)?;
                proposal.root.clone()
            }
            false => self.write_project(proposal, &settings)?,
        };
        portable::ignore_data(&root);
        self.db.lock().unwrap().place(&settings, &root)?;
        if let Err(e) = self.store_rows(settings.id, proposal) {
            eprintln!("project {:?} has not the approved settings of its agents: {e}", settings.name);
        }
        live.created = Some((self.project(settings.id)?, settings.agents[0].id));
        if let Err(e) = fs::remove_file(file(&self.home, id)) {
            eprintln!("draft {id} stays after its project was created: {e}");
        }
        Ok((live.info(id, None), Some(settings.id)))
    }
}

/// What an import adds to the `.sw8shop` of the user's folder. It goes again unless a project follows.
struct Begun {
    folder: PathBuf,
    before: HashSet<PathBuf>,
}

impl Begun {
    fn new(folder: PathBuf) -> Result<Begun> {
        let mut before = HashSet::new();
        if folder.exists() {
            before.insert(folder.clone());
        }
        let mut folders = vec![folder.clone()];
        while let Some(folder) = folders.pop() {
            for (path, is_folder) in inside(&folder).map_err(|e| at(&folder, e))? {
                if is_folder {
                    folders.push(path.clone());
                }
                before.insert(path);
            }
        }
        Ok(Begun { folder, before })
    }

    fn remove_new(&self, folder: &Path) -> io::Result<()> {
        if !self.before.contains(folder) {
            return fs::remove_dir_all(folder);
        }
        for (path, is_folder) in inside(folder)? {
            match is_folder {
                true => self.remove_new(&path)?,
                false if self.before.contains(&path) => {}
                false => fs::remove_file(&path)?,
            }
        }
        Ok(())
    }
}

impl Drop for Begun {
    fn drop(&mut self) {
        // An import refuses a link, and what is behind it is not ours.
        let is_folder = fs::symlink_metadata(&self.folder).is_ok_and(|info| info.is_dir());
        if is_folder
            && !self.folder.join("project.json").exists()
            && let Err(e) = self.remove_new(&self.folder)
        {
            eprintln!("{}: the copied conversations stay there: {e}", self.folder.display());
        }
    }
}

/// Each path in the folder, and if it is a folder itself. A link is none.
fn inside(folder: &Path) -> io::Result<Vec<(PathBuf, bool)>> {
    match fs::read_dir(folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        all => all?.map(|entry| entry.and_then(|e| Ok((e.path(), e.file_type()?.is_dir())))).collect(),
    }
}

/// `AGENTS.md` or `CLAUDE.md` in a folder that becomes a project.
struct Guide {
    name: &'static str,
    /// Where a link of it leads.
    path: PathBuf,
    there: bool,
    text: String,
}

/// Those that `guide` changes or makes. What they have stays: the sections from "Team" on come at the end of
/// `AGENTS.md`, and `CLAUDE.md` gets the line that reads it.
fn guides(root: &Path, guide: &str) -> Result<Vec<Guide>> {
    let read = |name: &'static str| -> Result<(PathBuf, Option<String>)> {
        let path = root.join(name);
        if fs::symlink_metadata(&path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            return Ok((path, None));
        }
        let real = sw8_platform::canonical(&path).map_err(|e| at(&path, e))?;
        // Other folders can use the same file.
        if !real.starts_with(root) {
            let to = real.display();
            return Err(invalid(format!(
                "{name} is a link to {to}. Put a file of this folder in its place first"
            )));
        }
        // A pipe would hold the daemon here.
        if !real.is_file() {
            return Err(invalid(format!("{} is not a file", path.display())));
        }
        let text = fs::read_to_string(&real).map_err(|e| at(&path, e))?;
        Ok((real, Some(text)))
    };
    let add = |old: &str, new: &str| {
        let gap = if old.is_empty() || old.ends_with('\n') { "" } else { "\n" };
        format!("{old}{gap}{}{new}", if old.trim().is_empty() { "" } else { "\n" })
    };
    let sections = guide.find("\n## Team\n").map_or(guide, |at| &guide[at + 1..]);
    let (path, old) = read(GUIDE)?;
    let (claude, claude_old) = read(CLAUDE_GUIDE)?;
    let there = old.is_some();
    // One of them can be a link to the other.
    let imports = there && claude == path
        || claude_old.as_ref().is_some_and(|text| {
            text.split_whitespace().any(|word| matches!(word, "@AGENTS.md" | "@./AGENTS.md"))
        });
    let text = old.map_or(guide.into(), |old| add(&old, sections));
    let mut all = vec![Guide { name: GUIDE, path, there, text }];
    if !imports {
        let there = claude_old.is_some();
        let text = add(&claude_old.unwrap_or_default(), IMPORTS_GUIDE);
        all.push(Guide { name: CLAUDE_GUIDE, path: claude, there, text });
    }
    Ok(all)
}

/// Takes each field that a proposal does not have out of the answer, and names it.
fn unknown_fields(answer: &mut Value) -> Vec<String> {
    let mut problems = vec![];
    let mut known_only = |at: String, object: &mut Value, known: &[&str]| {
        let Some(object) = object.as_object_mut() else { return };
        object.retain(|key, _| {
            let fits = known.contains(&&key[..]);
            if !fits {
                problems.push(format!("{at}unknown field {key:?}, the fields are: {}", known.join(", ")));
            }
            fits
        });
    };
    known_only(String::new(), answer, fields::<ProposalText>());
    for (part, known) in [("agents", fields::<TeamAgent>()), ("addons", fields::<AddonReason>())] {
        if let Some(Value::Array(all)) = answer.get_mut(part) {
            for (i, one) in all.iter_mut().enumerate() {
                known_only(format!("{part}[{i}]: "), one, known);
            }
        }
    }
    problems
}

/// The fields of `T`, as its derived `Deserialize` names them.
fn fields<T: DeserializeOwned>() -> &'static [&'static str] {
    struct Names<'a>(&'a mut &'static [&'static str]);
    impl<'de> serde::Deserializer<'de> for Names<'_> {
        type Error = serde::de::value::Error;
        fn deserialize_any<V: Visitor<'de>>(self, _: V) -> std::result::Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("only the names"))
        }
        fn deserialize_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            fields: &'static [&'static str],
            visitor: V,
        ) -> std::result::Result<V::Value, Self::Error> {
            *self.0 = fields;
            self.deserialize_any(visitor)
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit
            unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
        }
    }
    let mut names: &'static [&'static str] = &[];
    let _ = T::deserialize(Names(&mut names));
    names
}

/// Each problem on its own line.
fn refuse(problems: Vec<String>) -> Result<()> {
    match problems.is_empty() {
        true => Ok(()),
        false => Err(invalid(problems.join("\n"))),
    }
}

/// Not empty, and one line: it becomes a name in `project.json` or an argument of a CLI, and terminals show it.
fn is_shown(text: &str) -> bool {
    !text.trim().is_empty() && !text.contains(char::is_control)
}

fn shown(problems: &mut Vec<String>, what: &str, text: &str) {
    if !is_shown(text) {
        problems.push(format!("{what} {text:?}: empty, or a line break or another control character"));
    }
}

/// The user sees it before the approval, and it can go to `AGENTS.md`. A control character, such as the
/// start of an escape sequence, can hide a part of it in a terminal.
fn text(problems: &mut Vec<String>, what: &str, text: &str) {
    if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        problems.push(format!("{what}: control characters, only line breaks and tabs can be in it"));
    }
}

/// Puts each value in place of its `{key}`, in one pass: a value is never read as a template.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut text = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        text.push_str(&rest[..start]);
        rest = &rest[start..];
        let key = rest.find('}').map(|end| &rest[1..end]);
        match values.iter().find(|(name, _)| Some(*name) == key) {
            Some((name, value)) => {
                text.push_str(value);
                rest = &rest[name.len() + 2..];
            }
            None => {
                text.push('{');
                rest = &rest[1..];
            }
        }
    }
    text + rest
}

fn guide_template() -> &'static str {
    let block = DRAFT_SKILL.split_once("\n```markdown\n").and_then(|(_, rest)| rest.split_once("\n```\n"));
    block.expect("skill-sw8shop-draft.md has a markdown block").0
}

fn guide_text(proposal: &Proposal) -> String {
    let cell = |text: &str| text.replace('|', "\\|").replace('\n', " ");
    let team = proposal.agents.iter().enumerate().map(|(at, agent)| {
        let lead = if at == 0 { " (lead)" } else { "" };
        format!("| {}{lead} | {} |", cell(&agent.name), cell(&agent.owns))
    });
    let rules = proposal.rules.iter().map(|rule| format!("- {rule}"));
    let text = fill(
        guide_template(),
        &[
            ("name", &proposal.name),
            ("summary", proposal.summary.trim()),
            ("team", &team.collect::<Vec<_>>().join("\n")),
            ("workflow", proposal.workflow.trim()),
            ("rules", &rules.collect::<Vec<_>>().join("\n")),
        ],
    );
    // Each section that stays empty goes.
    let mut parts = text.split("\n## ");
    let mut guide = parts.next().unwrap_or_default().trim_end().to_owned() + "\n";
    for part in parts {
        let (heading, body) = part.split_once('\n').unwrap_or((part, ""));
        if !body.trim().is_empty() {
            guide += &format!("\n## {heading}\n{}\n", body.trim_end());
        }
    }
    guide
}

/// Only those that can be shown.
fn choices(all: Vec<Choice>) -> Vec<Choice> {
    all.into_iter().filter(|choice| is_shown(&choice.id) && is_shown(&choice.name)).collect()
}
