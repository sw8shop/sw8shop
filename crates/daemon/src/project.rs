//! What a project may run, and what it uses.

use crate::{
    Daemon, Result, action,
    agent::Runner,
    caller::Caller,
    clean_env, internal,
    memory::{Answer, Slot},
    own_env,
    package::Release,
    portable::{self, Settings},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};
use sw8_contract::action as contract;
use sw8_protocol::{
    ProjectId,
    client::{
        AddonAction, AddonOutput, AddonSelection, AddonUse, Agent, Error, ErrorCode, Folder, FolderEntry,
        MOST_ENTRIES, Project, ProjectState,
    },
};
use tokio::{
    sync::{Notify, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock},
    task::JoinSet,
    time::{sleep, timeout},
};

/// Of each value that an addon keeps in the daemon's memory, for each project and session.
const MOST_MEMORY: usize = 1 << 20;

/// What runs for the computer without a project has the lock and the stop of this id, which no project has.
const COMPUTER: ProjectId = ProjectId::nil();

/// For programs that were stopped to end.
const LET_GO: Duration = Duration::from_secs(10);

impl Daemon {
    pub fn project(&self, id: ProjectId) -> Result<Project> {
        let found = self.db.lock().unwrap().project(id).map_err(internal)?;
        let found = found.ok_or_else(|| Error::new(ErrorCode::NotFound, format!("no project {id}")))?;
        match self.is_listed(&found)? {
            true => Ok(found),
            false => Err(portable::gone(&found)),
        }
    }

    pub fn projects(&self) -> Result<Vec<Project>> {
        let all = self.db.lock().unwrap().projects().map_err(internal)?;
        let mut listed = vec![];
        // The project of a draft is for its setup agent only.
        for mut project in all.into_iter().filter(|p| !p.root.starts_with(self.home.drafts())) {
            if self.is_listed(&project)? {
                project.problem = portable::read(&project.root).err().map(|e| e.message);
                listed.push(project);
            }
        }
        Ok(listed)
    }

    /// See `Project::continue_after_limit`.
    pub fn fill(&self, project: &mut Project) {
        project.continue_after_limit = Some(self.continuing().contains(&project.id));
    }

    /// Without its folder a project is only there until nothing of it runs.
    fn is_listed(&self, project: &Project) -> Result<bool> {
        Ok(self.db.lock().unwrap().is_here(project) || self.runs(project.id))
    }

    pub fn runs(&self, project: ProjectId) -> bool {
        !self.live(project).is_empty()
    }

    pub fn live(&self, project: ProjectId) -> Vec<Runner> {
        self.all_live().into_iter().filter(|runner| runner.project() == project).collect()
    }

    /// Every terminal, and every chat that runs a CLI alone.
    pub fn all_live(&self) -> Vec<Runner> {
        let terminals =
            self.terminals.lock().unwrap().iter().cloned().map(Runner::Terminal).collect::<Vec<_>>();
        let runners = self.runners.lock().unwrap();
        let chats = runners.values().filter(|runner| runner.terminal().is_none()).cloned();
        terminals.into_iter().chain(chats).collect()
    }

    /// See `ProjectRename`.
    pub fn rename_project(&self, id: ProjectId, name: String) -> Result<Project> {
        let invalid = |text: String| Error::new(ErrorCode::InvalidRequest, text);
        if self.drafts.lock().unwrap().contains_key(&id) {
            return Err(invalid("a draft has a title and no name".into()));
        }
        crate::agent::check_name(&name)?;
        // No other rename takes the name meanwhile.
        let _one = self.folders.lock().unwrap();
        self.check_free(&name, |other| other.id != id)?;
        self.change(id, |settings| {
            settings.name = name;
            Ok(())
        })?;
        self.project(id)
    }

    /// `is_other`: not the project that gets the name.
    pub fn check_free(&self, name: &str, is_other: impl Fn(&Project) -> bool) -> Result<()> {
        match self.projects()?.iter().any(|project| project.name == name && is_other(project)) {
            true => {
                let message = format!("Another project is already named {name}.");
                Err(Error::new(ErrorCode::InvalidRequest, message))
            }
            false => Ok(()),
        }
    }

    pub fn project_lock(&self, id: ProjectId) -> Arc<RwLock<()>> {
        self.project_locks.lock().unwrap().entry(id).or_default().clone()
    }

    /// For a change of the project: nothing starts in it meanwhile. Slow actions end for it.
    async fn project_alone(&self, id: ProjectId) -> OwnedRwLockWriteGuard<()> {
        let mut alone = std::pin::pin!(self.project_lock(id).write_owned());
        loop {
            self.slow_ends(id).notify_waiters();
            // Again: an action that had its permit already may have started after the call.
            if let Ok(alone) = timeout(Duration::from_millis(50), &mut alone).await {
                return alone;
            }
        }
    }

    fn slow_ends(&self, id: ProjectId) -> Arc<Notify> {
        self.slow_ends.lock().unwrap().entry(id).or_default().clone()
    }

    /// See `slow` in the manifest of an addon.
    pub fn is_slow(&self, project: Option<ProjectId>, addon: &str, action: &str) -> bool {
        let release = self.release_for(project, addon);
        release.is_ok_and(|release| release.manifest.action(action).is_some_and(|action| action.slow))
    }

    /// Every start in a project needs this and keeps it until the terminal is listed. So a project
    /// that goes off sees the terminal, or the start sees that the project is off.
    pub async fn may_start(&self, id: ProjectId) -> Result<OwnedRwLockReadGuard<()>> {
        let permit = self.project_lock(id).read_owned().await;
        self.check_on(id)?;
        Ok(permit)
    }

    /// `may_start` without waiting: `None` while a project that goes on or off waits for the permits.
    pub fn try_start(&self, id: ProjectId) -> Option<Result<OwnedRwLockReadGuard<()>>> {
        let permit = self.project_lock(id).try_read_owned().ok()?;
        Some(self.check_on(id).map(|()| permit))
    }

    fn check_on(&self, id: ProjectId) -> Result<()> {
        let project = self.project(id)?;
        if project.state == ProjectState::Off {
            let message = format!("project {:?} is off, see `project on`", project.name);
            return Err(Error::new(ErrorCode::NotEnabled, message));
        }
        self.settings(id)?;
        Ok(())
    }

    fn check_enabled(&self, project: ProjectId, addon: &str) -> Result<()> {
        let Settings { name, addons, .. } = self.settings(project)?;
        if addons.contains(addon) {
            return Ok(());
        }
        let message = format!("project {name:?} does not have the addon {addon:?}, see `addon enable`");
        Err(Error::new(ErrorCode::NotEnabled, message))
    }

    /// The newest installed release, for everything that runs code of it.
    pub fn release_of(&self, project: ProjectId, addon: &str) -> Result<Arc<Release>> {
        self.check_enabled(project, addon)?;
        let found = self.catalog.lock().unwrap().release(addon);
        found.map_err(|e| Error::new(ErrorCode::NotFound, e))
    }

    /// Without a project only if its panel works for the computer.
    pub fn release_for(&self, project: Option<ProjectId>, addon: &str) -> Result<Arc<Release>> {
        if let Some(project) = project {
            return self.release_of(project, addon);
        }
        let found = self.catalog.lock().unwrap().release(addon);
        let release = found.map_err(|e| Error::new(ErrorCode::NotFound, e))?;
        match release.manifest.for_a_computer() {
            true => Ok(release),
            false => {
                let message = format!("the addon {addon:?} works only in a project");
                Err(Error::new(ErrorCode::InvalidRequest, message))
            }
        }
    }

    pub fn selections(&self, project: ProjectId) -> Result<Vec<AddonSelection>> {
        let settings = self.settings(project)?;
        let catalog = self.catalog.lock().unwrap();
        let select = |id: String| {
            let found = catalog.release(&id);
            let missing = catalog.is_missing(&id);
            let (found, problem) = found.map_or_else(|e| (None, Some(e)), |found| (Some(found), None));
            let version = found.as_ref().map(|r| r.manifest.version.clone());
            let actions = found.as_ref().map(|r| r.manifest.guided()).unwrap_or_default();
            AddonSelection {
                id,
                version,
                page: found.as_ref().and_then(|r| r.page()),
                actions: actions
                    .into_iter()
                    .map(|(id, title)| AddonAction { id: id.into(), title: title.into() })
                    .collect(),
                guide: found.as_ref().and_then(|r| r.manifest.guide.as_ref()).map(|g| g.trim().to_owned()),
                release: found.map(|r| r.digest.clone()),
                problem,
                missing,
            }
        };
        Ok(settings.addons.into_iter().map(select).collect())
    }

    /// The permit stays until the program is gone, so after a removal or `project off` none runs.
    pub async fn run_action(
        self: &Arc<Self>,
        project: Option<ProjectId>,
        addon: &str,
        action: &str,
        expected: Option<&str>,
        input: serde_json::Value,
        caller: &Caller,
    ) -> Result<AddonOutput> {
        let place = project.unwrap_or(COMPUTER);
        let permit = self.project_lock(place).read_owned().await;
        // One look: the command and its files are from the same release, also if a newer one comes.
        let release = self.release_for(project, addon)?;
        if expected.is_some_and(|expected| expected != release.digest) {
            let message = format!(
                "Release {} of {addon} is used now, not the one that was asked for. Look at the \
                 version again before you try again.",
                release.manifest.version
            );
            return Err(Error::new(ErrorCode::StaleRelease, message));
        }
        let Some(action) = release.manifest.action(action) else {
            return Err(Error::new(
                ErrorCode::NotFound,
                format!("the addon {addon:?} has no action {action:?}"),
            ));
        };
        let folder = match project {
            Some(project) => {
                if !action.off {
                    self.check_on(project)?;
                }
                self.project(project)?.root
            }
            None if action.computer => {
                let folder = self.home.addon_data(addon);
                fs::create_dir_all(&folder).map_err(|e| crate::at(&folder, e))?;
                folder
            }
            None => {
                let message = "this action needs a project";
                return Err(Error::new(ErrorCode::InvalidRequest, message));
            }
        };
        let command = self.addon_command(&release, &action.command, &folder)?;
        let caller = match caller {
            Caller::User => contract::Caller::User(contract::User::User),
            // An agent of another project is still an agent, but has no session in this one.
            Caller::Agent { id, project: its, session } => contract::Caller::Agent {
                agent: *id,
                name: self.agent(*id)?.agent.name,
                project: *its,
                session: session.filter(|_| *its == place),
            },
        };
        let mut stdin =
            contract::Request { caller, computer: project.is_none(), input, memory: None, sessions: None };
        // One at a time, so that two runs do not lose each other's memory.
        let turn = match release.manifest.memory {
            true => Some(self.memory_turn(addon).lock_owned().await),
            false => None,
        };
        let slot: Slot = (place, addon.to_owned(), release.digest.clone());
        if turn.is_some() {
            let (memory, sessions) = self.memory.lock().unwrap().of(&slot);
            (stdin.memory, stdin.sessions) = (Some(memory), Some(sessions));
        }
        let stdin = serde_json::to_vec(&stdin).map_err(internal)?;
        let ends = self.slow_ends(place);
        let stdout = match action.slow {
            // The dropped run kills its program.
            true => tokio::select! {
                out = action::run_for(action::LONGEST_SLOW_RUN, command.into(), stdin, permit) => out,
                () = ends.notified() => {
                    Err(Error::new(ErrorCode::ActionFailed, "it was stopped, because its project changes"))
                }
            },
            false => action::run(command.into(), stdin, permit).await,
        };
        let stdout = stdout.map_err(|e| match e.code {
            ErrorCode::ActionFailed => {
                Error::new(e.code, format!("the action failed, maybe after a part of its work: {e}"))
            }
            _ => e,
        })?;
        if turn.is_none() {
            return Ok(AddonOutput { stdout });
        }
        // Not the parser's message: it can quote a value.
        let wrong =
            || Error::new(ErrorCode::ActionFailed, format!("the addon {addon:?} gave a wrong answer"));
        let mut answer: Answer = serde_json::from_str(&stdout).map_err(|_| wrong())?;
        let too_big = |m: &serde_json::Value| serde_json::to_vec(m).map_or(true, |m| m.len() > MOST_MEMORY);
        if answer.memory.iter().chain(answer.sessions.values()).any(too_big) {
            let message = format!("the addon {addon:?} wants to keep more than {MOST_MEMORY} bytes");
            return Err(Error::new(ErrorCode::ActionFailed, message));
        }
        if let Some(message) = &answer.message
            && self.agent(message.agent)?.agent.project != place
        {
            return Err(wrong());
        }
        let agents = self.agent_sessions(place);
        self.memory.lock().unwrap().keep(&slot, &mut answer, &agents);
        if let Some(contract::Message { agent, text }) = answer.message {
            self.tell_agent(agent, text, addon.to_owned())?;
        }
        match answer.error {
            Some(error) => Err(Error::new(ErrorCode::ActionFailed, error)),
            None => Ok(AddonOutput { stdout: answer.output }),
        }
    }

    fn memory_turn(&self, addon: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.memory_turns.lock().unwrap().entry(addon.to_owned()).or_default().clone()
    }

    /// A program of a release, in the folder of a project.
    pub fn addon_command(&self, release: &Release, command: &[String], root: &Path) -> Result<Command> {
        let program = match release.program(&command[0])? {
            Some(path) => path,
            None => action::find(&command[0], std::env::var_os("PATH").as_deref())?,
        };
        let mut cmd = Command::new(program);
        cmd.args(&command[1..]).current_dir(root);
        cmd.env_clear().envs(clean_env(&self.home, own_env()));
        // Python writes next to its modules, and that would damage the release.
        cmd.env("PYTHONDONTWRITEBYTECODE", "1");
        cmd.env("SW8SHOP_ADDON_DATA", self.home.addon_data(&release.manifest.id));
        sw8_platform::apart_in_group(&mut cmd);
        Ok(cmd)
    }

    /// It does not look at the catalog: an addon that is no longer installed can go too.
    pub async fn remove_addon(&self, project: ProjectId, addon: &str) -> Result<Vec<String>> {
        // No agent of it starts meanwhile.
        let _alone = self.project_alone(project).await;
        self.check_enabled(project, addon)?;
        self.change(project, |settings| {
            settings.addons.remove(addon);
            Ok(settings.addons.iter().cloned().collect())
        })
    }

    pub fn projects_with(&self, addon: &str) -> Result<Vec<Project>> {
        let db = self.db.lock().unwrap();
        let mut all = db.projects().map_err(internal)?;
        all.retain(|p| db.settings(p).is_ok_and(|s| s.addons.contains(addon)));
        Ok(all)
    }

    /// See `Request::AddonUse`.
    pub fn addon_use(&self, addon: &str) -> Result<AddonUse> {
        let releases: Vec<PathBuf> = {
            let catalog = self.catalog.lock().unwrap();
            catalog.find(addon).map_err(|e| Error::new(ErrorCode::NotFound, e))?;
            catalog.releases(addon).unwrap_or_default().iter().map(|r| r.folder.clone()).collect()
        };
        let projects = self.projects_with(addon)?;
        let its: Vec<Agent> = self.agents()?.into_iter().filter(|agent| agent.provider == addon).collect();
        let runs = its.iter().filter(|agent| self.agent_runner(agent.id).is_some_and(|r| !r.ended()));
        Ok(AddonUse {
            agents: runs.map(|agent| self.full_name(agent)).collect::<Result<_>>()?,
            calls: self.calls_with(addon)?.iter().map(|(_, a)| self.full_name(a)).collect::<Result<_>>()?,
            projects: projects.into_iter().map(|p| p.name).collect(),
            has_agents: !its.is_empty(),
            releases: releases.iter().map(|folder| bytes(folder)).sum(),
            data: bytes(&self.home.addon_data(addon)),
        })
    }

    fn full_name(&self, agent: &Agent) -> Result<String> {
        let project = self.db.lock().unwrap().project(agent.project).map_err(internal)?;
        Ok(format!("{}/{}", project.map(|p| p.name).unwrap_or_default(), agent.name))
    }

    /// See `Request::AddonUninstall`.
    pub async fn uninstall_everywhere(self: &Arc<Self>, addon: &str, seen: AddonUse) -> Result<()> {
        let id = addon.to_owned();
        let now = self.on_disk(move |daemon| daemon.addon_use(&id)).await?;
        // The bytes can change at any time, for example by a log.
        if (&now.agents, &now.projects, &now.calls) != (&seen.agents, &seen.projects, &seen.calls) {
            let was = [&seen.agents[..], &seen.calls, &seen.projects].concat();
            let mut new = [now.agents, now.calls, now.projects].concat();
            new.retain(|name| !was.contains(name));
            // An agent in a call is there twice.
            new.sort();
            new.dedup();
            let message = match &new[..] {
                [] => "This changed meanwhile.".to_owned(),
                [one] => format!("This changed meanwhile: {one} uses it now."),
                _ => format!("This changed meanwhile: {} use it now.", new.join(", ")),
            };
            return Err(Error::new(ErrorCode::Conflict, message));
        }
        for (call, agent) in self.calls_with(addon)? {
            self.end_call(agent.id, call);
        }
        let mut left: Vec<String> = vec![];
        let done = |left: &[String], e: Error| match left.is_empty() {
            true => e,
            false => {
                Error::new(e.code, format!("{e} It is out of these projects already: {}", left.join(", ")))
            }
        };
        let mut projects = self.projects_with(addon)?;
        // An agent also runs on in a project that lost the addon before.
        for agent in self.agents()?.into_iter().filter(|agent| agent.provider == addon) {
            if self.agent_runner(agent.id).is_some() && !projects.iter().any(|p| p.id == agent.project) {
                projects.push(self.project(agent.project)?);
            }
        }
        for project in projects {
            self.leave_project(project.id, addon).await.map_err(|e| done(&left, e))?;
            left.push(project.name);
        }
        // Its slow actions for the computer end, and no new one starts.
        let _alone = self.project_alone(COMPUTER).await;
        self.setups.lock().unwrap().retain(|page| !page.close_if_of(addon));
        self.messages.end_speech(addon).await;
        let end = Instant::now() + LET_GO;
        loop {
            let id = addon.to_owned();
            match self.on_disk(move |daemon| daemon.uninstall_addon(&id)).await {
                // What was stopped just now can still hold its files.
                Err(e) if e.code == ErrorCode::StillRunning && Instant::now() < end => {
                    sleep(Duration::from_millis(50)).await;
                }
                result => return result.map_err(|e| done(&left, e)),
            }
        }
    }

    async fn leave_project(self: &Arc<Self>, project: ProjectId, addon: &str) -> Result<()> {
        // No agent of it starts meanwhile.
        let _alone = self.project_alone(project).await;
        for agent in self.agents()?.into_iter().filter(|a| a.project == project && a.provider == addon) {
            self.stop_agent(agent.id).await?;
        }
        self.change(project, |settings| {
            settings.addons.remove(addon);
            Ok(())
        })
    }

    pub fn addons(&self, project: ProjectId) -> Result<Vec<String>> {
        Ok(self.settings(project)?.addons.into_iter().collect())
    }

    pub async fn project_on(self: &Arc<Self>, id: ProjectId) -> Result<Project> {
        let _alone = self.project_alone(id).await;
        self.settings(id)?;
        self.db.lock().unwrap().set_off(id, false).map_err(internal)?;
        self.start_soon(self.team(id)?, crate::agent::FIRST_SIZE);
        self.project(id)
    }

    pub async fn project_off(self: &Arc<Self>, id: ProjectId) -> Result<Project> {
        let _alone = self.project_alone(id).await;
        self.stop_project(id).await
    }

    /// Stops the project, moves its folder to the Trash if asked, and forgets it. A failure before the
    /// forget forgets nothing.
    pub async fn delete_project(self: &Arc<Self>, id: ProjectId, trash: bool) -> Result<String> {
        if self.drafts.lock().unwrap().contains_key(&id) {
            let message = "it is the project of a draft, delete the draft";
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        let _alone = self.project_alone(id).await;
        let Project { name, root, .. } = self.stop_project(id).await?;
        let there = fs::symlink_metadata(&root).is_ok();
        if trash && there {
            to_trash(&root).await?;
        }
        for agent in self.agents()?.into_iter().filter(|agent| agent.project == id) {
            self.forget_message(agent.id);
        }
        self.db.lock().unwrap().forget_project(id).map_err(internal)?;
        let folder = match (there, trash) {
            (false, _) => "Its folder was gone already.".to_owned(),
            (true, true) => "Its folder is in the Trash.".to_owned(),
            (true, false) => format!("Its folder stays in {}.", root.display()),
        };
        Ok(format!("Deleted the project {name:?}. {folder}"))
    }

    /// The caller has the write lock of the project.
    async fn stop_project(self: &Arc<Self>, id: ProjectId) -> Result<Project> {
        let project = self.project(id)?;
        let mut stopped = vec![];
        let mut reasons = vec![];
        let mut ends = JoinSet::new();
        for runner in self.live(id) {
            if let Some(guard) = runner.guard() {
                guard.stop();
                stopped.push(guard.agent);
            }
            ends.spawn(async move {
                let gone = runner.kill().await.is_ok();
                (!gone).then(|| format!("terminal {} did not end, its program may still run", runner.id()))
            });
        }
        while let Some(end) = ends.join_next().await {
            reasons.extend(end.map_err(internal)?);
        }
        let off = match reasons.is_empty() {
            true => self
                .settle_agents(id)
                .and_then(|()| self.db.lock().unwrap().set_off(id, true).map_err(internal)),
            false => {
                let message = format!("project {:?} stays on:\n  {}", project.name, reasons.join("\n  "));
                Err(Error::new(ErrorCode::StillRunning, message))
            }
        };
        // The project stays on without them.
        if let Err(e) = &off {
            stopped.iter().for_each(|agent| self.start_failed(*agent, e));
        }
        off.map(|()| Project { state: ProjectState::Off, ..project })
    }
}

/// Of all files in a folder. One that goes meanwhile does not count.
fn bytes(folder: &Path) -> u64 {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let size = |entry: fs::DirEntry| match entry.metadata() {
        Ok(data) if data.is_dir() => bytes(&entry.path()),
        Ok(data) => data.len(),
        Err(_) => 0,
    };
    entries.map(size).sum()
}

async fn to_trash(folder: &Path) -> Result<()> {
    let path = folder.to_owned();
    let moved = tokio::task::spawn_blocking(move || sw8_platform::trash(&path)).await.map_err(internal)?;
    moved.map_err(|e| internal(format!("{} did not go to the Trash: {e}", folder.display())))
}

/// `None`: the home folder of the daemon's user.
pub fn list_folder(path: Option<PathBuf>) -> Result<Folder> {
    let path = path.or_else(std::env::home_dir).ok_or_else(|| internal("this user has no home folder"))?;
    let wrong = |e: io::Error| {
        let code =
            if e.kind() == io::ErrorKind::NotFound { ErrorCode::NotFound } else { ErrorCode::InvalidRequest };
        Error::new(code, format!("{}: {e}", path.display()))
    };
    let path = sw8_platform::canonical(&path).map_err(wrong)?;
    let mut entries = vec![];
    // Nothing looks into a child: macOS asks the user before Desktop or Downloads can be read, and a
    // child can be a volume that does not answer.
    for entry in fs::read_dir(&path).map_err(wrong)?.flatten() {
        // JSON carries only UTF-8.
        let Ok(name) = entry.file_name().into_string() else { continue };
        let Ok(kind) = entry.file_type() else { continue };
        let folder = kind.is_dir() || kind.is_symlink() && path.join(&name).is_dir();
        entries.push(FolderEntry { name, folder });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let truncated = entries.len() > MOST_ENTRIES;
    entries.truncate(MOST_ENTRIES);
    let project = path.join(".sw8shop/project.json").is_file();
    Ok(Folder { parent: path.parent().map(Path::to_path_buf), path, project, entries, truncated })
}
