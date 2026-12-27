//! Updates of sw8shop on this computer. The daemon downloads the signed release of its target. Then the
//! new program installs itself with the hidden `sw8shop install`: it stops this daemon and starts the next
//! one, so it runs apart from the daemon, and each daemon reads the last run from its log.

use crate::{
    Daemon, Result,
    agent::Runner,
    create::Scratch,
    internal,
    official::{self, Release, fetch, sha256, sum},
    package,
};
use semver::Version;
use std::{
    collections::HashSet,
    fs::{self, DirBuilder, File, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use sw8_platform::{Private, TARGET};
use sw8_protocol::{
    client::{BusyAgent, CliWhen, Error, ErrorCode, Update},
    own_build,
};
use tokio::time::sleep;
use uuid::Uuid;

/// A run whose log did not change for this long ended without its last line.
const SILENT_RUN: Duration = Duration::from_secs(20 * 60);
/// Of automatic checks, and the wait after an install that failed.
const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// After a check that failed, for example without a network.
const CHECK_AGAIN: Duration = Duration::from_secs(60 * 60);
/// Of an install that waits until nobody works.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// While an update runs, for the end of its lock.
const UPDATE_LOOK: Duration = Duration::from_millis(200);
/// The last line of a run says how it ended, see `sw8shop install --log`.
const END: &str = "exit ";

/// What this daemon learned at its last check.
#[derive(Default)]
pub struct Checked {
    available: Option<String>,
    protocol: Option<u32>,
    at: Option<u64>,
    /// See `Update::when_idle`.
    pub when_idle: bool,
}

struct Run {
    running: bool,
    failed: bool,
    result: Option<String>,
    age: Duration,
}

impl Daemon {
    fn update_folder(&self) -> PathBuf {
        self.home.0.join("update")
    }

    /// The run of an update holds it, and so does everything that the run starts but the daemon, until
    /// they end. The system releases it then, also after a crash.
    fn update_lock(&self) -> io::Result<File> {
        let folder = self.update_folder();
        DirBuilder::new().recursive(true).private().create(&folder)?;
        File::options().create(true).truncate(false).write(true).open(folder.join("lock"))
    }

    /// Held while an update runs: it updates the official addons through this daemon before it ends.
    pub fn update_runs(&self) -> Option<File> {
        let lock = self.update_lock().ok()?;
        match lock.try_lock() {
            Ok(()) => None,
            Err(_) => Some(lock),
        }
    }

    /// `None`: there was no run.
    fn last_run(&self) -> Option<Run> {
        let log = self.update_folder().join("log");
        let text = fs::read_to_string(&log).ok()?;
        let changed = fs::metadata(&log).and_then(|info| info.modified()).ok();
        let age = changed.and_then(|at| at.elapsed().ok()).unwrap_or_default();
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
        Some(match lines.split_last() {
            Some((last, before)) if last.starts_with(END) => Run {
                running: false,
                failed: last[END.len()..] != *"0",
                result: before.last().map(|line| line.to_string()),
                age,
            },
            _ if age < SILENT_RUN => Run { running: true, failed: false, result: None, age },
            _ => Run {
                running: false,
                failed: true,
                result: Some("The update ended without a result.".into()),
                age,
            },
        })
    }

    /// Work that the automatic mode waits for, because a restart of the daemon would end it: an agent in a
    /// turn or a dialog, a setup agent, a plain terminal, an addon page of this computer, the update of a
    /// CLI and a call. Agents of projects come back in their conversations.
    fn busy(&self) -> bool {
        let drafts: HashSet<Uuid> = self.drafts.lock().unwrap().keys().copied().collect();
        let works = |runner: &Runner| match runner.guard() {
            Some(guard) => !guard.waits() || drafts.contains(&runner.project()),
            None => true,
        };
        self.all_live().iter().any(|runner| !runner.ended() && works(runner))
            || !self.setups.lock().unwrap().is_empty()
            || self.updates_a_cli()
            || self.in_a_call()
    }

    /// The agents that a restart would interrupt.
    fn busy_agents(&self) -> Vec<BusyAgent> {
        let runners: Vec<_> = self.runners.lock().unwrap().iter().map(|(id, r)| (*id, r.clone())).collect();
        let why = |agent, runner: &Runner| match runner.guard() {
            _ if runner.ended() => None,
            _ if self.open_call(agent).is_some() => Some("it is in a call"),
            Some(guard) if !guard.waits() => Some("it works or shows a dialog"),
            _ => None,
        };
        let busy = runners.iter().filter_map(|(agent, runner)| {
            let why = why(*agent, runner)?.into();
            let started = self.started_as.lock().unwrap().get(agent).map(|s| s.names.clone());
            Some(BusyAgent { agent: *agent, name: started.unwrap_or_else(|| agent.to_string()), why })
        });
        let mut busy: Vec<_> = busy.collect();
        busy.sort_by(|a, b| a.name.cmp(&b.name));
        busy
    }

    pub fn update_status(&self) -> Update {
        let (available, protocol, checked, when_idle) = {
            let checked = self.update.lock().unwrap();
            (checked.available.clone(), checked.protocol, checked.at, checked.when_idle)
        };
        let run = self.last_run();
        let running = run.as_ref().is_some_and(|run| run.running);
        let auto = self.auto();
        Update {
            version: env!("CARGO_PKG_VERSION").into(),
            waiting: auto && available.is_some() && !running && self.busy(),
            busy: if available.is_some() && !running { self.busy_agents() } else { vec![] },
            available,
            protocol,
            checked,
            when_idle,
            running,
            failed: run.as_ref().is_some_and(|run| run.failed),
            result: run.and_then(|run| run.result),
            auto,
            own_build: own_build(),
        }
    }

    /// Never in an own build, also where an official install before it turned the switch on.
    fn auto(&self) -> bool {
        !own_build() && self.update_folder().join("auto").exists()
    }

    /// The newest signed release at the source of updates of this computer, when it is newer than this one.
    /// An older one could bring back what a newer one fixed.
    async fn newer(&self, folder: &Path) -> Result<Option<Release>> {
        let release = self.release(folder).await?;
        let version = |v: &str| Version::parse(v).map_err(|e| internal(format!("the version {v}: {e}")));
        Ok((version(&release.version)? > version(env!("CARGO_PKG_VERSION"))?).then_some(release))
    }

    /// Asks the source of updates of this computer. Nothing changes.
    pub async fn check_update(&self) -> Result<Update> {
        let scratch = Scratch::new(package::unfinished(&self.home))?;
        let newer = self.newer(&scratch.0).await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(internal)?.as_secs();
        let mut checked = self.update.lock().unwrap();
        checked.at = Some(now);
        checked.protocol = newer.as_ref().and_then(|release| release.protocol);
        checked.available = newer.map(|release| release.version);
        drop(checked);
        Ok(self.update_status())
    }

    /// See `Request::UpdateInstall`.
    pub fn install_update(self: &Arc<Self>, version: &str, when: Option<CliWhen>) -> Result<Update> {
        let conflict = |message: String| Error::new(ErrorCode::Conflict, message);
        let mut checked = self.update.lock().unwrap();
        if self.last_run().is_some_and(|run| run.running) {
            return Err(conflict("an update runs already".into()));
        }
        if checked.available.as_deref() != Some(version) {
            return Err(conflict(format!("{version} is not the version to install now, check again")));
        }
        match when {
            Some(CliWhen::Idle) => checked.when_idle = true,
            None if !self.busy_agents().is_empty() => {}
            None | Some(CliWhen::Now) => self.start_update(&mut checked)?,
        }
        drop(checked);
        self.install_by_itself()?;
        Ok(self.update_status())
    }

    /// Decides under the lock, so that `UpdateAuto` and the work that it waits for count up to the start.
    fn install_by_itself(self: &Arc<Self>) -> Result<()> {
        let mut checked = self.update.lock().unwrap();
        let last = self.last_run();
        let asked = checked.when_idle && self.busy_agents().is_empty() && !self.updates_a_cli();
        // After a run that failed it waits a day, so that a broken release does not run again and again.
        let failed = last.as_ref().is_some_and(|run| run.failed && run.age < CHECK_EVERY);
        let auto = || self.auto() && !failed && !self.busy();
        if last.is_some_and(|run| run.running) || !(asked || auto()) {
            return Ok(());
        }
        self.start_update(&mut checked)
    }

    /// The download holds the lock, then the install step takes it over.
    fn start_update(self: &Arc<Self>, checked: &mut Checked) -> Result<()> {
        checked.when_idle = false;
        // It stays, so that a run that failed can be tried again.
        let Some(version) = checked.available.clone() else { return Ok(()) };
        let lock = self.update_lock().map_err(internal)?;
        lock.try_lock().map_err(|_| Error::new(ErrorCode::Conflict, "an update runs already"))?;
        let mut log = File::create(self.update_folder().join("log")).map_err(internal)?;
        writeln!(log, "downloading sw8shop {version}").map_err(internal)?;
        let daemon = self.clone();
        tokio::spawn(async move {
            if let Err(e) = daemon.download(&version, &log).await {
                let _ = writeln!(log, "sw8shop: {}\n{END}1", e.message);
            }
            drop(lock);
        });
        Ok(())
    }

    /// Unpacks the files of this target beside the installed program, so that each one moves by a rename,
    /// and starts their install step.
    async fn download(&self, version: &str, log: &File) -> Result<()> {
        let scratch = Scratch::new(package::unfinished(&self.home))?;
        let Some(release) = self.newer(&scratch.0).await?.filter(|release| release.version == version) else {
            return Err(Error::new(ErrorCode::Conflict, "the source changed, check again"));
        };
        let user = std::env::home_dir().ok_or_else(|| internal("this user has no home folder"))?;
        let mut names = vec![format!("sw8shop-{version}-{TARGET}.tar.gz")];
        // Only macOS has an app apart from the command line tool, and only one that is there is updated.
        if user.join("Applications/sw8shop.app").exists() {
            names.push(format!("sw8shop-app-{version}-{TARGET}.tar.gz"));
        }
        let source = official::source(&self.home);
        let files: Vec<_> =
            names.iter().map(|name| (format!("{source}/{name}"), scratch.0.join(name))).collect();
        fetch(&files).await?;
        let new = user.join(".local/bin").join(format!(".sw8shop-{}", Uuid::new_v4()));
        let unpacked = new.clone();
        tokio::task::spawn_blocking(move || {
            fs::create_dir_all(&unpacked).map_err(internal)?;
            for (name, (_, file)) in names.iter().zip(files) {
                if sha256(&file).map_err(internal)?.as_str() != sum(&release.sums, name).unwrap_or_default() {
                    return Err(internal(format!("{name} is not the signed file")));
                }
                let tar =
                    sw8_platform::system("tar").arg("-xzf").arg(&file).arg("-C").arg(&unpacked).output();
                let tar = tar.map_err(internal)?;
                if !tar.status.success() {
                    return Err(internal(format!("{name}: {}", String::from_utf8_lossy(&tar.stderr).trim())));
                }
            }
            Ok(())
        })
        .await
        .map_err(internal)??;
        let program = sw8_platform::program(&new.join("sw8shop"))
            .ok_or_else(|| internal(format!("sw8shop {version} has no program for {TARGET}")))?;
        let mut command = Command::new(program);
        command.args(["install", "--log"]).arg(&new).env("SW8SHOP_HOME", &self.home.0);
        // Not in the folder that it removes: Windows keeps a working folder.
        command.current_dir(&user).stdin(Stdio::null());
        command.stdout(log.try_clone().map_err(internal)?).stderr(log.try_clone().map_err(internal)?);
        let mut child =
            sw8_platform::apart(&mut command).spawn().map_err(|e| Error::new(ErrorCode::SpawnFailed, e))?;
        // It goes on after this daemon stops. Until then, it must not stay a zombie.
        std::thread::spawn(move || child.wait());
        Ok(())
    }

    pub fn set_auto_update(&self, on: bool) -> Result<Update> {
        if on && own_build() {
            let message = "this is an own build of sw8shop, which does not update itself";
            return Err(Error::new(ErrorCode::InvalidRequest, message));
        }
        let checked = self.update.lock().unwrap();
        let file = self.update_folder().join("auto");
        let changed = match on {
            true => DirBuilder::new()
                .recursive(true)
                .private()
                .create(self.update_folder())
                .and_then(|()| File::create(&file).map(drop)),
            false => fs::remove_file(&file)
                .or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
        };
        changed.map_err(internal)?;
        drop(checked);
        Ok(self.update_status())
    }

    /// So that each agent starts once after an update, on the new addons. A blocking wait would keep a
    /// stopped daemon from ending until the update ends.
    pub async fn start_after_update(self: Arc<Self>, lock: File) {
        while matches!(lock.try_lock(), Err(TryLockError::WouldBlock)) {
            sleep(UPDATE_LOOK).await;
        }
        self.start_projects();
    }

    /// Checks at the start and each day. With `update/auto` it also installs when nothing is `busy`, and the
    /// official addons update at each check.
    pub async fn update_by_itself(self: Arc<Self>) {
        let (mut next_check, mut was_auto) = (Instant::now(), false);
        loop {
            let auto = self.auto();
            // Turned on after the last check, it does not wait a day for the addons.
            if Instant::now() >= next_check || auto && !was_auto {
                let checked = self.check_update().await;
                next_check = Instant::now() + if checked.is_ok() { CHECK_EVERY } else { CHECK_AGAIN };
                if let Err(e) = checked {
                    eprintln!("the check for an update failed: {e}");
                }
                // An addon install stops nothing, so it waits for nobody.
                if auto && let Err(e) = self.update_addons().await {
                    eprintln!("automatic update of the official addons: {e}");
                }
            }
            was_auto = auto;
            if let Err(e) = self.install_by_itself() {
                eprintln!("the update did not start: {e}");
            }
            sleep(LOOK_EVERY).await;
        }
    }
}
