//! The versions of the providers' CLIs: the addon checks and installs, the daemon restarts the agents.

use crate::{
    Daemon, Result,
    action::{Group, LONGEST_RUN},
    agent::Runner,
    create::Scratch,
    internal,
    package::Release,
};
use semver::Version;
use std::{
    collections::{BTreeMap, HashMap},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use sw8_contract::agent::{CliVersion, InstallLine, Update};
use sw8_protocol::{
    AgentId,
    client::{BusyAgent, Cli, CliState, CliWhen, Error, ErrorCode, OldAgent, Reply},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::{OwnedRwLockReadGuard, RwLock},
    time::{sleep, timeout},
};
use uuid::Uuid;

const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const LONGEST_INSTALL: Duration = Duration::from_secs(15 * 60);
/// How often a waiting update looks if its agents are idle.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// It is read whole into memory.
const MOST_LINES: u64 = 1 << 20;

#[derive(Default)]
pub struct Clis {
    known: Mutex<BTreeMap<String, Known>>,
    /// For each provider: shared by the starts of its agents, alone for an install. Taken before the lock of
    /// a project or an agent, so a stop never waits for an install.
    gates: Mutex<HashMap<String, Arc<RwLock<()>>>>,
}

#[derive(Default)]
struct Known {
    /// `None`: no check has worked yet.
    version: Option<CliVersion>,
    state: Option<CliState>,
    /// The user no longer wants to wait for the agents that work.
    now: bool,
    /// Counts the updates and their ends, so that a cancelled one sees that it is over.
    run: u64,
}

struct Running {
    agent: AgentId,
    name: String,
    runner: Runner,
}

impl Running {
    fn version(&self) -> Option<String> {
        self.runner.guard().and_then(|guard| guard.version())
    }
}

fn newer(version: &CliVersion) -> bool {
    let (Some(installed), Some(newest)) = (&version.installed, &version.newest) else { return false };
    is_newer(newest, installed).unwrap_or(newest != installed)
}

/// `None`: one of them has another form than `1.2.3`.
fn is_newer(version: &str, than: &str) -> Option<bool> {
    Some(Version::parse(version).ok()? > Version::parse(than).ok()?)
}

fn open(idle: &[Running]) {
    idle.iter().filter_map(|one| one.runner.guard()).for_each(|guard| guard.go_on());
}

impl Daemon {
    /// Closes the input of those that lose nothing in a restart, and says why the others do.
    async fn close(&self, all: Vec<Running>) -> (Vec<Running>, Vec<Running>, Vec<BusyAgent>) {
        let (mut idle, mut working, mut busy) = (vec![], vec![], vec![]);
        for one in all {
            match self.may_restart(one.agent, &one.runner).await {
                Ok(()) => idle.push(one),
                Err(why) => {
                    busy.push(BusyAgent { agent: one.agent, name: one.name.clone(), why });
                    working.push(one);
                }
            }
        }
        (idle, working, busy)
    }

    fn cli_gate(&self, provider: &str) -> Arc<RwLock<()>> {
        self.clis.gates.lock().unwrap().entry(provider.into()).or_default().clone()
    }

    /// Waits until no install of this CLI runs. The caller keeps it until its CLI has started.
    pub async fn cli_ready(&self, provider: &str) -> OwnedRwLockReadGuard<()> {
        self.cli_gate(provider).read_owned().await
    }

    /// `cli_ready` without waiting.
    pub fn cli_ready_now(&self, provider: &str) -> Option<OwnedRwLockReadGuard<()>> {
        self.cli_gate(provider).try_read_owned().ok()
    }

    pub fn updates_a_cli(&self) -> bool {
        let known = self.clis.known.lock().unwrap();
        known.values().any(|known| matches!(known.state, Some(CliState::Running { .. })))
    }

    fn running_agents(&self, provider: &str) -> Vec<Running> {
        let runners: Vec<_> = self.runners.lock().unwrap().iter().map(|(id, r)| (*id, r.clone())).collect();
        let live = runners.into_iter().filter(|(_, runner)| !runner.ended());
        let of_provider = live.filter(|(id, _)| self.agent(*id).is_ok_and(|r| r.agent.provider == provider));
        let mut all: Vec<_> = of_provider
            .map(|(agent, runner)| {
                let started = self.started_as.lock().unwrap().get(&agent).map(|s| s.names.clone());
                Running { agent, name: started.unwrap_or_else(|| agent.to_string()), runner }
            })
            .collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all
    }

    /// From the last check. A CLI can also update itself since then, and an agent that starts after that
    /// reports the version that is installed now.
    fn cli_version(&self, provider: &str) -> Option<CliVersion> {
        let runs: Vec<_> = self.running_agents(provider).iter().filter_map(Running::version).collect();
        let mut known = self.clis.known.lock().unwrap();
        let version = known.get_mut(provider)?.version.as_mut()?;
        for runs in runs {
            if version.installed.as_ref().is_some_and(|installed| is_newer(&runs, installed) == Some(true)) {
                version.installed = Some(runs);
            }
        }
        Some(version.clone())
    }

    fn describe_cli(&self, provider: &str) -> Option<Cli> {
        let version = self.cli_version(provider)?;
        let old = self.agents_to_restart(provider, &version, false).into_iter();
        let old: Vec<_> = old
            .filter_map(|one| Some(OldAgent { agent: one.agent, version: one.version()?, name: one.name }))
            .collect();
        Some(Cli {
            provider: provider.into(),
            outdated: newer(&version) || !old.is_empty(),
            title: version.title,
            installed: version.installed,
            newest: version.newest,
            command: version.command,
            outside: version.outside,
            old,
            state: self.clis.known.lock().unwrap().get(provider)?.state.clone(),
        })
    }

    /// See `Request::Clis`.
    pub async fn clis(self: &Arc<Self>, check: bool) -> Vec<Cli> {
        if check {
            self.check_clis(true).await;
        } else {
            // A client polls this, so it does not wait for an addon that is new here.
            let daemon = self.clone();
            tokio::spawn(async move { daemon.check_clis(false).await });
        }
        let ids: Vec<_> = self.clis.known.lock().unwrap().keys().cloned().collect();
        ids.iter().filter_map(|id| self.describe_cli(id)).collect()
    }

    pub async fn check_clis_by_itself(self: Arc<Self>) {
        loop {
            self.check_clis(true).await;
            sleep(CHECK_EVERY).await;
        }
    }

    /// `all`: also those that were checked already.
    async fn check_clis(self: &Arc<Self>, all: bool) {
        let mut releases = self.offered();
        releases.retain(|release| release.manifest.agent.as_ref().is_some_and(|agent| agent.update));
        {
            let mut known = self.clis.known.lock().unwrap();
            known.retain(|id, one| one.state.is_some() || releases.iter().any(|r| r.manifest.id == *id));
            releases.retain(|release| all || !known.contains_key(&release.manifest.id));
            for release in &releases {
                known.entry(release.manifest.id.clone()).or_default();
            }
        }
        let mut checks = tokio::task::JoinSet::new();
        for release in releases {
            let daemon = self.clone();
            checks.spawn(async move {
                let provider = &release.manifest.id;
                // During an install the answer would be old before it comes.
                let Some(_ready) = daemon.cli_ready_now(provider) else { return };
                let answer = daemon.ask_alone(&release, &["update"], &Update::Check, LONGEST_RUN).await;
                match answer.and_then(|answer| serde_json::from_value::<CliVersion>(answer).map_err(internal))
                {
                    Ok(version) => {
                        if let Some(known) = daemon.clis.known.lock().unwrap().get_mut(provider) {
                            known.version = Some(version);
                        }
                    }
                    Err(e) => eprintln!("the version of the CLI of {provider} is not known: {}", e.message),
                }
            });
        }
        while checks.join_next().await.is_some() {}
    }

    /// See `Request::CliUpdate`.
    pub async fn update_cli(self: &Arc<Self>, provider: &str, when: Option<CliWhen>) -> Result<Reply> {
        let conflict = |message: String| Error::new(ErrorCode::Conflict, message);
        let not_known = || {
            let message =
                format!("the version of the CLI of {provider:?} is not known, see: sw8shop agent update-cli");
            Error::new(ErrorCode::NotFound, message)
        };
        let version = self.cli_version(provider).ok_or_else(not_known)?;
        let answer = |started, busy| {
            let cli = self.describe_cli(provider).ok_or_else(not_known)?;
            Ok(Reply::CliUpdate { cli, started, busy })
        };
        if self.joins_update(provider, when) {
            return answer(true, vec![]);
        }
        let install = newer(&version);
        if let Some(command) = version.command.as_ref().filter(|_| install) {
            let message = format!("sw8shop cannot update this install of {}, run: {command}", version.title);
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        let agents = self.agents_to_restart(provider, &version, install);
        if !install && agents.is_empty() {
            return Err(conflict(format!("{} is up to date", version.title)));
        }
        if when.is_none() {
            let (idle, _, busy) = self.close(agents).await;
            open(&idle);
            if !busy.is_empty() || install && version.outside.is_some() {
                return answer(false, busy);
            }
        }
        let offered = self.offered().into_iter().find(|release| release.manifest.id == provider);
        let release = offered.ok_or_else(not_known)?;
        // Another client can have started it meanwhile.
        if self.joins_update(provider, when) {
            return answer(true, vec![]);
        }
        let run = {
            let mut known = self.clis.known.lock().unwrap();
            let known = known.get_mut(provider).ok_or_else(not_known)?;
            known.run += 1;
            known.now = when == Some(CliWhen::Now);
            known.state = Some(CliState::Running { step: None });
            known.run
        };
        let (daemon, of) = (self.clone(), version.clone());
        tokio::spawn(async move {
            let failed = daemon.run_cli_update(&release, of, run, install).await.err();
            let state = failed.map(|problem| CliState::Failed { problem });
            daemon.set_cli_state(&release.manifest.id, run, state);
        });
        answer(true, vec![])
    }

    /// `true`: an update of this CLI is on its way, and `Now` ends its waiting.
    fn joins_update(&self, provider: &str, when: Option<CliWhen>) -> bool {
        let mut known = self.clis.known.lock().unwrap();
        let Some(known) = known.get_mut(provider) else { return false };
        let on_its_way = matches!(known.state, Some(CliState::Running { .. } | CliState::Waiting { .. }));
        known.now |= on_its_way && when == Some(CliWhen::Now);
        on_its_way
    }

    pub fn cancel_cli(&self, provider: &str) -> Result<()> {
        let mut known = self.clis.known.lock().unwrap();
        let Some(known) = known.get_mut(provider) else { return Ok(()) };
        if let Some(CliState::Running { .. }) = known.state {
            return Err(Error::new(ErrorCode::Conflict, "the update runs already and ends by itself"));
        }
        known.run += 1;
        known.state = None;
        Ok(())
    }

    /// `false`: this run was cancelled.
    fn set_cli_state(&self, provider: &str, run: u64, state: Option<CliState>) -> bool {
        let mut known = self.clis.known.lock().unwrap();
        let Some(known) = known.get_mut(provider).filter(|known| known.run == run) else { return false };
        known.state = state;
        true
    }

    fn update_now(&self, provider: &str) -> bool {
        self.clis.known.lock().unwrap().get(provider).is_some_and(|known| known.now)
    }

    /// `all`: with an install, which every running agent is older than.
    fn agents_to_restart(&self, provider: &str, version: &CliVersion, all: bool) -> Vec<Running> {
        let mut agents = self.running_agents(provider);
        let old = |runs: &str| {
            version.installed.as_ref().is_some_and(|installed| is_newer(installed, runs) == Some(true))
        };
        agents.retain(|one| all || one.version().is_some_and(|runs| old(&runs)));
        agents
    }

    async fn run_cli_update(
        self: &Arc<Self>,
        release: &Release,
        mut version: CliVersion,
        run: u64,
        install: bool,
    ) -> std::result::Result<(), String> {
        let provider = &release.manifest.id[..];
        let step = |step: &str| Some(CliState::Running { step: Some(step.into()) });
        if install {
            let mut stopped = vec![];
            let alone = loop {
                let alone = self.cli_gate(provider).write_owned().await;
                if !version.stops {
                    break alone;
                }
                let (mut idle, working, busy) = self.close(self.running_agents(provider)).await;
                let ready = busy.is_empty() || self.update_now(provider);
                let state = if ready { CliState::Running { step: None } } else { CliState::Waiting { busy } };
                let goes_on = self.set_cli_state(provider, run, Some(state));
                if ready && goes_on {
                    idle.extend(working);
                    stopped = idle;
                    break alone;
                }
                open(&idle);
                if !goes_on {
                    return Ok(());
                }
                drop(alone);
                sleep(LOOK_AGAIN).await;
            };
            let mut again = vec![];
            for one in &stopped {
                again.extend(self.stop_for_update(one).await.then_some((one.agent, one.runner.size())));
            }
            let installed = self.install_cli(release, run).await;
            drop(alone);
            // Also after a failure: the old version still works.
            for (agent, size) in again {
                self.start_soon(vec![agent], size);
            }
            version.installed = installed?.or(version.newest.clone());
            if let Some(known) = self.clis.known.lock().unwrap().get_mut(provider) {
                known.version = Some(version.clone());
            }
            if version.stops {
                return Ok(());
            }
        }
        // Each one once: a CLI that comes back in the old version must not restart without an end.
        let mut left = self.agents_to_restart(provider, &version, install);
        loop {
            left.retain(|one| {
                let now = self.agent_runner(one.agent);
                !one.runner.ended() && now.is_some_and(|runner| runner.same(&one.runner))
            });
            if left.is_empty() {
                return Ok(());
            }
            let (mut idle, mut working, busy) = self.close(left).await;
            if self.update_now(provider) {
                idle.append(&mut working);
            }
            let state = match working.is_empty() {
                true => step("Restarting agents"),
                false => Some(CliState::Waiting { busy }),
            };
            if !self.set_cli_state(provider, run, state) {
                open(&idle);
                return Ok(());
            }
            for one in &idle {
                if self.stop_for_update(one).await {
                    // By itself: a stop by the user that comes meanwhile holds.
                    self.start_soon(vec![one.agent], one.runner.size());
                }
            }
            left = working;
            if !left.is_empty() {
                sleep(LOOK_AGAIN).await;
            }
        }
    }

    /// `false`: it did not stop, or the user stopped or restarted it meanwhile.
    async fn stop_for_update(&self, one: &Running) -> bool {
        let lock = self.agent_lock(one.agent);
        let _only_one = lock.lock().await;
        if !self.agent_runner(one.agent).is_some_and(|now| now.same(&one.runner)) {
            return false;
        }
        let stopped = self.stop_running(one.agent).await;
        stopped.inspect_err(|e| eprintln!("agent {}: it did not stop: {}", one.agent, e.message)).is_ok()
    }

    /// The caller holds the gate alone. Answers with the new version.
    async fn install_cli(&self, release: &Release, run: u64) -> std::result::Result<Option<String>, String> {
        let provider = &release.manifest.id[..];
        let start = || {
            let adapter = release.manifest.agent.as_ref().ok_or_else(|| internal("it has no agents"))?;
            let empty = Scratch::new(self.home.plans().join(Uuid::new_v4().to_string()))?;
            let mut command = self.addon_command(release, &adapter.command, &empty.0)?;
            command.arg("update");
            let mut command = tokio::process::Command::from(command);
            command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
            let child = command.spawn().map_err(|e| Error::new(ErrorCode::SpawnFailed, e))?;
            Result::Ok((empty, Group::of(&child)?, child))
        };
        let (_empty, group, mut child) = start().map_err(|e| e.message)?;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("the program has no pipes".into());
        };
        let work = async {
            let ask = serde_json::to_vec(&Update::Install).map_err(|e| e.to_string())?;
            // A program does not have to read it.
            let _ = stdin.write_all(&ask).await;
            drop(stdin);
            let mut lines = BufReader::new(stdout.take(MOST_LINES)).lines();
            while let Some(line) = lines.next_line().await.map_err(|e| e.to_string())? {
                match serde_json::from_str(&line).map_err(|e| format!("it gave a wrong answer: {e}"))? {
                    InstallLine::Step { step } => {
                        self.set_cli_state(provider, run, Some(CliState::Running { step: Some(step) }));
                    }
                    InstallLine::Installed { problem: Some(problem), .. } => return Err(problem),
                    InstallLine::Installed { installed, .. } => return Ok(installed),
                }
            }
            Err("the install ended without a result".into())
        };
        let done = timeout(LONGEST_INSTALL, work).await;
        // Before the wait: only then can nobody else have the pid.
        drop(group);
        let _ = child.wait().await;
        done.unwrap_or_else(|_| Err("the install did not end in 15 minutes, so it was stopped".into()))
    }
}
