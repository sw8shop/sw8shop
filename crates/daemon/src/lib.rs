//! The per-machine daemon.

mod action;
mod adapter;
mod agent;
mod call;
mod caller;
mod catalog;
mod chat;
mod cli;
mod context;
mod create;
mod db;
mod devices;
mod files;
mod history;
mod lan;
mod login_item;
mod logins;
mod machine;
mod memory;
mod message;
mod notices;
mod official;
mod package;
mod portable;
mod process;
mod project;
pub mod relay;
mod resume;
mod search;
mod setup;
mod speech;
mod terminal;
mod update;
mod usage;
mod voice;

pub use adapter::skill;
use agent::{Guard, Start};
use caller::Caller;
use catalog::Catalog;
use db::Db;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{DirBuilder, File, OpenOptions, TryLockError},
    future::pending,
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use sw8_platform::{Private, Stream};
use sw8_protocol::{
    AgentId, CLIENT_PROTOCOL, Home, OLDEST_PROTOCOL, ProjectId, Size, TerminalId,
    client::{self, AddonForeign, Error, ErrorCode, HelloFrom, Publisher, Reply, Request},
    frame::{self, Frame, HEADER},
};
use sw8_terminal::Spawn;
use terminal::{Terminal, usable};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::Notify,
    task::JoinSet,
    time::sleep,
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, Error>;

/// The longest path that `bind` accepts on macOS.
const MAX_SOCKET_PATH: usize = 103;

/// Variables of the daemon's starter that a terminal must not see: an agent in it would believe
/// that it runs inside another tool.
const HIDDEN_ENV: [&str; 6] = ["HERDR_", "HC_", "CLAUDE", "CODEX_", "TMUX", "SW8SHOP_"];

/// What the first ask of a launch gave its CLI.
#[derive(Clone)]
struct Started {
    launch: TerminalId,
    /// See `Agent::runs_as`.
    names: String,
    /// See `Agent::folder`.
    folder: Option<String>,
}

struct Daemon {
    home: Home,
    /// Those of `Ask::free` that every project has.
    free: Vec<Vec<String>>,
    catalog: Mutex<Catalog>,
    db: Arc<Mutex<Db>>,
    generation: u64,
    /// The live ones, oldest first.
    terminals: Mutex<Vec<Arc<Terminal>>>,
    /// What runs each agent that runs.
    runners: Mutex<HashMap<AgentId, agent::Runner>>,
    /// For each agent, its last launch.
    started_as: Mutex<HashMap<AgentId, Started>>,
    /// Agents whose CLI runs in a terminal and not alone in its chat. `true`: the user took it there.
    taken: Mutex<HashMap<AgentId, bool>>,
    /// The daemon ends its terminals and starts no new one.
    stopping: AtomicBool,
    /// What the addon reported for an agent whose last start failed.
    failed_launches: Mutex<HashMap<AgentId, adapter::Events>>,
    /// Why an agent of a project that is on does not run.
    start_problems: Mutex<HashMap<AgentId, String>>,
    /// The folder that the approval of their project created, until their first start, also one that
    /// fails.
    new_folders: Mutex<HashMap<AgentId, PathBuf>>,
    /// The folders that `ProjectCreate` made itself, in the default folder.
    made_folders: Mutex<HashSet<PathBuf>>,
    /// Each start that is on its way, also one that has no terminal yet.
    queued: Mutex<Vec<AgentId>>,
    /// For one start or stop of an agent at a time.
    agent_locks: Mutex<HashMap<AgentId, Arc<tokio::sync::Mutex<()>>>>,
    /// Shared by starts, alone for a change of the project. Always taken before an agent's lock.
    project_locks: Mutex<HashMap<ProjectId, Arc<tokio::sync::RwLock<()>>>>,
    /// Ends the slow actions of a project.
    slow_ends: Mutex<HashMap<ProjectId, Arc<Notify>>>,
    /// Says to the LAN that this computer runs sw8shop.
    lan: Mutex<Option<sw8_discovery::Discovery>>,
    /// Computers on the LAN that say that they run sw8shop.
    peers: Mutex<Vec<client::Peer>>,
    /// For one project folder at a time that is opened or created. Taken before `db`.
    folders: Mutex<()>,
    /// For one change of the index of machines at a time.
    machine_file: Mutex<()>,
    /// Taken before `folders` and `catalog`.
    drafts: Mutex<HashMap<Uuid, create::Live>>,
    /// The open pages of addons for this computer.
    setups: Mutex<Vec<Arc<setup::Page>>>,
    chats: chat::Chats,
    usage: Arc<usage::Usages>,
    /// The agents whose compact or clear waits or runs, which of the two, and whether it runs.
    pending: Mutex<HashMap<Uuid, (&'static str, bool)>>,
    relimit: Mutex<HashMap<Uuid, context::Relimit>>,
    calls: Mutex<call::Calls>,
    notices: notices::Notices,
    messages: message::Messages,
    clis: cli::Clis,
    update: Mutex<update::Checked>,
    /// Of the addons with `memory = true`, and their questions for the user. Never on disk.
    memory: Mutex<memory::Memory>,
    marks: Mutex<HashMap<memory::Slot, memory::Mark>>,
    /// One action at a time of each such addon.
    memory_turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    stop: Notify,
}

pub use logins::{end_links, let_phone_in, shut_out};
pub use official::entry as addon_entry;
pub use package::digest as addon_digest;

/// Runs the daemon in the foreground until it is told to stop. `home` must be absolute.
/// `free`: the first words of the commands that an agent runs without a question.
pub fn run(home: &Home, free: Vec<Vec<String>>) -> Result<()> {
    if home.daemon_socket().as_os_str().len() > MAX_SOCKET_PATH {
        return Err(internal(format!("SW8SHOP_HOME is too long for a socket path: {}", home.0.display())));
    }
    create_folders(home).map_err(|e| internal(format!("cannot create {}: {e}", home.0.display())))?;
    let lock = lock(home)?;
    let daemon = Daemon::open(home, free)?;
    let runtime = tokio::runtime::Runtime::new().map_err(internal)?;
    let result = runtime.block_on(serve(daemon)).map_err(internal);
    // Before the runtime closes the connections: `daemon stop` waits for that, and then the
    // next daemon must be able to start.
    drop(lock);
    result
}

/// A command that runs this executable apart from its starter: own session, output in `log`, and
/// no inherited descriptors.
pub fn detached(home: &Home, args: &[&str], log: &str) -> io::Result<Command> {
    create_folders(home)?;
    let log = OpenOptions::new().create(true).append(true).open(home.logs().join(log))?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(args).env("SW8SHOP_HOME", &home.0).current_dir("/");
    cmd.stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    sw8_platform::apart(&mut cmd);
    Ok(cmd)
}

fn create_folders(home: &Home) -> io::Result<()> {
    let mut dir = DirBuilder::new();
    dir.recursive(true).private();
    dir.create(home.launches())?;
    dir.create(home.packages())?;
    dir.create(home.logs())
}

fn lock(home: &Home) -> Result<File> {
    let path = home.daemon_lock();
    let file =
        OpenOptions::new().create(true).write(true).truncate(false).open(&path).map_err(|e| at(&path, e))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::new(
            ErrorCode::AlreadyRunning,
            format!("a daemon already runs for {}", home.0.display()),
        )),
        Err(TryLockError::Error(e)) => Err(at(&path, e)),
    }
}

/// Removes the socket file of a dead process. A live one is an error.
fn remove_stale_socket(path: &Path) -> io::Result<()> {
    let gone = |e: io::Error| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) };
    match sw8_platform::UnixStream::connect(path) {
        Ok(_) => Err(io::Error::new(io::ErrorKind::AddrInUse, "another process listens on it")),
        // Windows refuses also where no file is.
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => std::fs::remove_file(path).or_else(gone),
        Err(e) => gone(e),
    }
}

async fn serve(daemon: Arc<Daemon>) -> io::Result<()> {
    let asked_to_end = sw8_platform::asked_to_end()?;
    tokio::pin!(asked_to_end);

    let update = daemon.update_runs();
    if update.is_none() {
        daemon.start_projects();
    }

    daemon.tell_of_old_logins();
    daemon.renew_start_at_login();

    let path = daemon.home.daemon_socket();
    let in_context = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", path.display()));
    remove_stale_socket(&path).map_err(in_context)?;
    let listener = sw8_platform::listen(&path).map_err(in_context)?;
    eprintln!("daemon {} generation {} listens", std::process::id(), daemon.generation);
    if let Some(lock) = update {
        tokio::spawn(daemon.clone().start_after_update(lock));
    }
    tokio::spawn(daemon.clone().update_by_itself());
    tokio::spawn(daemon.clone().check_clis_by_itself());
    daemon.work_on_recordings();
    tokio::spawn(daemon.clone().continue_after_limits());
    let lan = tokio::task::spawn_blocking({
        let daemon = daemon.clone();
        move || daemon.look_around()
    });

    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let daemon = daemon.clone();
                    tokio::spawn(async move {
                        // A client that goes away is normal.
                        let _ = client(stream, &daemon).await;
                    });
                }
                Err(e) => {
                    eprintln!("accept: {e}");
                    sleep(Duration::from_millis(100)).await;
                }
            },
            () = daemon.stop.notified() => break,
            () = &mut asked_to_end => break,
        }
    }
    eprintln!("daemon {} stops", std::process::id());
    // It can be gone already.
    let _ = std::fs::remove_file(&path);
    drop(listener);
    daemon.stop_terminals().await;
    let _ = lan.await;
    drop(daemon.lan.lock().unwrap().take());
    Ok(())
}

async fn client(mut stream: Stream, daemon: &Arc<Daemon>) -> io::Result<()> {
    let Some(first) = read_frame(&mut stream).await? else { return Ok(()) };
    let claimed = match first.parse::<HelloFrom>() {
        Ok(HelloFrom { hello, terminal })
            if hello.protocol <= CLIENT_PROTOCOL
                && hello.newest.unwrap_or(hello.protocol) >= OLDEST_PROTOCOL =>
        {
            terminal
        }
        Ok(HelloFrom { hello, .. }) => {
            let text = sw8_protocol::other_version(hello.protocol, CLIENT_PROTOCOL);
            let error = Error::new(ErrorCode::UnsupportedProtocol, text);
            return reply(&mut stream, Reply::Error(error)).await;
        }
        Err(e) => {
            let error = Error::new(ErrorCode::InvalidRequest, format!("expected hello: {e}"));
            return reply(&mut stream, Reply::Error(error)).await;
        }
    };
    let caller = match daemon.caller(claimed) {
        Ok(caller) => caller,
        Err(error) => return reply(&mut stream, Reply::Error(error)).await,
    };
    reply(&mut stream, daemon.status(&caller)).await?;

    while let Some(frame) = read_frame(&mut stream).await? {
        let request = frame.parse::<Request>().map_err(client::not_understood);
        let result = match request {
            Err(e) => Err(e),
            Ok(Request::DaemonStop) => {
                reply(&mut stream, Reply::Done).await?;
                daemon.stop.notify_one();
                // The end of the process closes the connection. The client waits for that.
                pending().await
            }
            Ok(Request::Attach { terminal, mode, size }) => match daemon.terminal(terminal) {
                Err(e) => Err(e),
                Ok(terminal) => match terminal.attach(&mut stream, mode, size).await {
                    Err(e) => Err(e),
                    Ok(()) => return Ok(()),
                },
            },
            Ok(Request::CallSound { agent, id }) => match daemon.call_sound(&mut stream, agent, id).await {
                Err(e) => Err(e),
                Ok(()) => return Ok(()),
            },
            Ok(Request::FileCopy { agent, id, name, size }) => {
                daemon.copy_file(&mut stream, agent, id, &name, size).await.map(|()| Reply::Done)
            }
            // A slow action ends with its caller. A client sends nothing before it has its answer.
            Ok(Request::AddonRun { project, addon, action, release, input })
                if daemon.is_slow(project, &addon, &action) =>
            {
                let request = Request::AddonRun { project, addon, action, release, input };
                tokio::select! {
                    result = daemon.handle(request, &caller) => result,
                    _ = stream.read_u8() => return Ok(()),
                }
            }
            // The form can be cancelled, and then nothing may be saved.
            Ok(request @ Request::MachineConnect { .. }) => tokio::select! {
                result = daemon.handle(request, &caller) => result,
                _ = stream.read_u8() => return Ok(()),
            },
            Ok(request) => daemon.handle(request, &caller).await,
        };
        reply(&mut stream, result.unwrap_or_else(Reply::Error)).await?;
    }
    Ok(())
}

impl Daemon {
    /// The folders exist and the caller has the lock.
    fn open(home: &Home, free: Vec<Vec<String>>) -> Result<Arc<Daemon>> {
        let mut catalog = Catalog::default();
        let db = Db::open(&home.database())?;
        db.store_all_sessions()?;
        package::load(home, &mut catalog, &db).map_err(|e| at(&home.packages(), e))?;
        // Of a daemon that did not end well.
        let _ = std::fs::remove_dir_all(home.plans());
        let _ = std::fs::remove_dir_all(home.setups());
        let generation = db.next_generation().map_err(internal)?;
        let daemon = Arc::new(Daemon {
            home: home.clone(),
            free,
            catalog: Mutex::new(catalog),
            db: Arc::new(Mutex::new(db)),
            generation,
            terminals: Mutex::default(),
            runners: Mutex::default(),
            started_as: Mutex::default(),
            taken: Mutex::default(),
            stopping: AtomicBool::new(false),
            failed_launches: Mutex::default(),
            start_problems: Mutex::default(),
            new_folders: Mutex::default(),
            made_folders: Mutex::default(),
            queued: Mutex::default(),
            agent_locks: Mutex::default(),
            project_locks: Mutex::default(),
            slow_ends: Mutex::default(),
            lan: Mutex::default(),
            peers: Mutex::default(),
            folders: Mutex::default(),
            machine_file: Mutex::default(),
            drafts: Mutex::new(create::load(home)),
            setups: Mutex::default(),
            chats: Mutex::default(),
            usage: Arc::new(usage::Usages::load(home)),
            pending: Mutex::default(),
            relimit: Mutex::default(),
            notices: notices::Notices::load(home),
            messages: message::Messages::load(home),
            clis: cli::Clis::default(),
            calls: Mutex::default(),
            update: Mutex::default(),
            memory: Mutex::default(),
            marks: Mutex::default(),
            memory_turns: Mutex::default(),
            stop: Notify::new(),
        });
        Ok(daemon)
    }

    fn status(&self, caller: &Caller) -> Reply {
        Reply::Daemon(client::Daemon {
            protocol: CLIENT_PROTOCOL,
            version: env!("CARGO_PKG_VERSION").into(),
            pid: std::process::id(),
            generation: self.generation,
            projects: self.projects_folder(),
            notifications: self.notifications(),
            discovery: self.discovery(),
            start_at_login: self.start_at_login(),
            own_project: match caller {
                Caller::User => None,
                Caller::Agent { project, .. } => Some(*project),
            },
        })
    }

    async fn handle(self: &Arc<Self>, request: Request, caller: &Caller) -> Result<Reply> {
        let mut reply = self.answer(request, caller).await?;
        // Every project that leaves has its setting, so that two answers about one are the same.
        match &mut reply {
            Reply::Project(project) => self.fill(project),
            Reply::Projects(all) => all.iter_mut().for_each(|project| self.fill(project)),
            Reply::Draft(draft) => draft.project.iter_mut().for_each(|project| self.fill(project)),
            _ => {}
        }
        Ok(reply)
    }

    async fn answer(self: &Arc<Self>, request: Request, caller: &Caller) -> Result<Reply> {
        Ok(match request {
            Request::DaemonStatus => self.status(caller),
            Request::UpdateStatus => Reply::Update(self.update_status()),
            Request::UpdateCheck => Reply::Update(self.check_update().await?),
            Request::UpdateInstall { version, when } => Reply::Update(self.install_update(&version, when)?),
            Request::UpdateCancel => {
                self.update.lock().unwrap().when_idle = false;
                Reply::Update(self.update_status())
            }
            Request::UpdateAuto { on } => Reply::Update(self.set_auto_update(on)?),
            Request::Clis { check } => Reply::Clis(self.clis(check).await),
            Request::CliUpdate { provider, when } => self.update_cli(&provider, when).await?,
            Request::CliCancel { provider } => {
                self.cancel_cli(&provider)?;
                Reply::Done
            }
            Request::ProjectCreate { name, path } => {
                Reply::Project(self.on_disk(|daemon| daemon.create_project(name, path)).await?)
            }
            Request::ProjectList => Reply::Projects(self.marked_projects()?),
            Request::ProjectsFolder { path } => {
                self.choose_projects_folder(&path)?;
                self.status(caller)
            }
            Request::Notifications { on } => {
                self.set_notifications(on)?;
                self.status(caller)
            }
            Request::Discovery { on } => {
                let daemon = self.clone();
                self.on_disk(move |_| daemon.set_discovery(on)).await?;
                self.status(caller)
            }
            Request::StartAtLogin { on } => {
                self.set_start_at_login(on, caller)?;
                self.status(caller)
            }
            Request::Notify { text, image } => {
                let picture = image.map(|path| self.on_disk(move |_| notices::picture(&path)));
                let picture = match picture {
                    Some(read) => Some(read.await?),
                    None => None,
                };
                self.notify(text, picture, caller).await?
            }
            Request::Notices { after } => self.read_notices(after).await,
            Request::NoticeImage { id } => self.notice_image(id).await?,
            Request::ProjectOpen { path } => {
                Reply::Project(self.on_disk(move |daemon| daemon.open_project(&path)).await?)
            }
            Request::FolderList { path } => {
                Reply::Folder(self.on_disk(|_| project::list_folder(path)).await?)
            }
            Request::Planners => Reply::Planners(self.planners().await?),
            Request::Conversations { folder } => Reply::Conversations(self.conversations(&folder).await?),
            Request::Drafts => Reply::Drafts(self.drafts()),
            Request::DraftSave { draft, provider, model, effort, text } => {
                Reply::Draft(self.save_draft(draft, provider, model, effort, text).await?)
            }
            Request::DraftRead { draft } => Reply::Draft(self.draft(draft)?),
            Request::DraftTitle { draft, title } => Reply::Draft(self.title_draft(draft, title, caller)?),
            Request::DraftPropose { draft, proposal } => {
                Reply::Text(client::Text { text: self.propose_draft(draft, caller, proposal).await? })
            }
            Request::DraftShow { draft } => {
                Reply::Text(client::Text { text: self.show_draft(draft, caller)? })
            }
            Request::DraftEdit { draft, revision, proposal } => {
                Reply::Draft(self.edit_draft(draft, revision, proposal).await?)
            }
            Request::DraftSuggestion { draft, revision, accept } => {
                Reply::Draft(self.answer_suggestion(draft, revision, accept)?)
            }
            Request::DraftDelete { draft } => {
                Reply::Text(client::Text { text: self.delete_draft(draft).await? })
            }
            Request::DraftCreate { draft, revision } => {
                Reply::Draft(self.create_draft(draft, revision).await?)
            }
            Request::ProjectRename { project, name } => Reply::Project(self.rename_project(project, name)?),
            Request::ProjectOff { project } => Reply::Project(self.project_off(project).await?),
            Request::ProjectDelete { project, trash } => {
                Reply::Text(client::Text { text: self.delete_project(project, trash).await? })
            }
            Request::ProjectOn { project } => Reply::Project(self.project_on(project).await?),
            Request::AddonUse { addon } => {
                Reply::AddonUse(self.on_disk(move |daemon| daemon.addon_use(&addon)).await?)
            }
            Request::AddonUninstall { addon, everywhere } => {
                match everywhere {
                    Some(seen) => self.uninstall_everywhere(&addon, seen).await?,
                    None => {
                        if self.projects_with(&addon)?.is_empty() {
                            self.messages.end_speech(&addon).await;
                        }
                        self.uninstall_addon(&addon)?
                    }
                }
                Reply::Done
            }
            Request::AddonInstall { path, agreed, addon } => {
                let (home, source) = (self.home.clone(), path.clone());
                let staged = tokio::task::spawn_blocking(move || {
                    package::Staged::copy(&home, &source, addon.as_deref())
                });
                let staged = staged.await.map_err(internal)??;
                if self.is_foreign(&staged)? {
                    // The mode of an agent's CLI can answer its question, and then no user has agreed.
                    if let Caller::Agent { .. } = caller {
                        let message = format!(
                            "Only the user can install an addon that is not from sw8shop, because it runs with \
                             all their rights. Ask the user to run this in a terminal of their own: sw8shop \
                             addon install '{}'",
                            path.display().to_string().replace('\'', "'\\''")
                        );
                        return Err(Error::new(ErrorCode::InvalidRequest, message));
                    }
                    if agreed.as_ref() != Some(&staged.digest) {
                        let package::Manifest { id, name, version, .. } = staged.manifest.clone();
                        let replaces =
                            self.catalog.lock().unwrap().packages().into_iter().find(|a| a.id == id);
                        let digest = staged.digest.clone();
                        return Ok(Reply::AddonForeign(AddonForeign {
                            replaces: replaces.map(|a| match a.publisher {
                                Publisher::Official => format!("the official {} {}", a.name, a.version),
                                _ => format!("{} {}", a.name, a.version),
                            }),
                            id,
                            name,
                            version,
                            folder: path,
                            digest,
                        }));
                    }
                }
                Reply::AddonPackage(self.install(staged).await?)
            }
            Request::AddonOfficial => Reply::OfficialAddons(self.official_addons().await?),
            Request::AddonDownload { addon } => Reply::AddonPackage(self.download_addon(&addon).await?),
            Request::AddonUpdate => Reply::AddonPackages(self.update_addons().await?),
            Request::AddonPackages => Reply::AddonPackages(self.catalog.lock().unwrap().packages()),
            Request::AddonUi { project, addon } => Reply::AddonUi(self.release_for(project, &addon)?.ui()?),
            Request::AddonSetupOpen { addon, local } => Reply::AddonSetup(self.open_setup(&addon, local)?),
            Request::AddonSetupRead { session } => Reply::AddonSetup(self.setup(session)?.info()),
            Request::AddonSetupSend { session, answer } => {
                let page = self.setup(session)?;
                page.send(answer)?;
                Reply::AddonSetup(page.info())
            }
            Request::AddonSetupClose { session } => {
                self.close_setup(session);
                Reply::Done
            }
            Request::AddonSelections { project } => Reply::AddonSelections(self.selections(project)?),
            Request::AddonSelect {} => {
                let message = "Every project uses the newest version of an addon now. Update this sw8shop.";
                return Err(Error::new(ErrorCode::InvalidRequest, message));
            }
            Request::AddonRun { project, addon, action, release, input } => {
                let run = self.run_action(project, &addon, &action, release.as_deref(), input, caller).await;
                // Also after a failure: a part of its work can be done.
                if let Some(project) = project {
                    self.attention_changed(project, &addon);
                }
                Reply::AddonOutput(run?)
            }
            Request::AddonAdd { project, addon } => {
                let found = self.catalog.lock().unwrap().find(&addon);
                found.map_err(|e| Error::new(ErrorCode::InvalidRequest, e))?;
                Reply::Addons(
                    self.on_disk(move |daemon| {
                        daemon.add_addon(project, &addon)?;
                        daemon.addons(project)
                    })
                    .await?,
                )
            }
            Request::AddonRemove { project, addon } => {
                Reply::Addons(self.remove_addon(project, &addon).await?)
            }
            Request::AgentAdd { project, name, provider, model, effort, folder, conversation } => {
                if self.drafts.lock().unwrap().contains_key(&project) {
                    let only = "a draft has only its setup agent";
                    return Err(Error::new(ErrorCode::InvalidRequest, only));
                }
                let conversation = match conversation {
                    Some(id) => {
                        let release = self.release_of(project, &provider)?;
                        Some(self.import(&release, &self.project(project)?.root, &id).await?)
                    }
                    None => None,
                };
                let mut agent =
                    self.add_agent(project, name, provider, [model, effort], folder, conversation)?;
                if self.keeps_up(project) {
                    self.start_soon(vec![agent.id], agent::FIRST_SIZE);
                    agent.state = client::AgentState::Starting;
                }
                Reply::Agent(agent)
            }
            Request::AgentList => {
                // The setup agents of drafts belong to no project that a list shows.
                let drafts = self.drafts.lock().unwrap().keys().copied().collect::<HashSet<_>>();
                let agents = self.agents()?.into_iter().filter(|a| !drafts.contains(&a.project));
                let agents: Vec<_> = agents.collect();
                self.look_at_voices(agents.iter().map(|agent| agent.project).collect());
                Reply::Agents(agents)
            }
            Request::AgentProviders { project } => Reply::Providers(self.providers(project)?),
            Request::AgentStart { agent, size, new } => {
                Reply::Agent(self.start_agent(agent, size, agent::Run::ByHand { new }).await?)
            }
            Request::AgentRestart { agent } => {
                let size = self.agent_runner(agent).map_or(agent::FIRST_SIZE, |runner| runner.size());
                Reply::Agent(self.start_agent(agent, size, agent::Run::Restart).await?)
            }
            Request::AgentTake { agent, size } => Reply::Terminal(self.take_agent(agent, size).await?),
            Request::AgentRelease { agent } => Reply::Agent(self.release_agent(agent).await?),
            Request::AgentAnswer { agent, question, answers } => {
                self.answer_question(agent, &question, &answers).await?;
                Reply::Done
            }
            Request::AgentStop { agent } => Reply::Agent(self.end_agent(agent).await?),
            Request::AgentArchive { agent } => Reply::Agent(self.archive_agent(agent).await?),
            Request::AgentUnarchive { agent, name } => Reply::Agent(self.unarchive_agent(agent, name).await?),
            Request::AgentRename { agent, name } => Reply::Agent(self.rename_agent(agent, &name)?),
            Request::AgentFavorite { agent, favorite } => Reply::Agent(self.favorite_agent(agent, favorite)?),
            Request::AgentMove { agent, before } => Reply::Agent(self.move_agent(agent, before)?),
            Request::AgentFolder { agent, folder } => {
                Reply::Agent(self.set_folder(agent, folder.as_deref())?)
            }
            Request::AgentRemove { agent } => {
                self.remove_agent(agent).await?;
                Reply::Done
            }
            Request::AgentPrompt { agent, text, paths } => {
                let from = match caller {
                    Caller::User => None,
                    Caller::Agent { id, project, .. } => {
                        // This command asks nobody, so it must not carry out what the agent itself cannot read.
                        self.check_inside(*project, &paths)?;
                        let name = self.agent(*id)?.agent.name;
                        Some(match self.agent(agent)?.agent.project == *project {
                            true => name,
                            false => format!("{}/{name}", self.project(*project)?.name),
                        })
                    }
                };
                Reply::Agent(self.prompt_agent(agent, &text, paths, from.as_deref()).await?)
            }
            Request::AgentKeys { agent, input } => {
                self.type_in_agent(agent, input).await?;
                Reply::Done
            }
            Request::AgentRead { agent, lines } => Reply::Text(self.read_agent(agent, lines).await?),
            Request::ChatRead { agent, after } => {
                let chat = self.chat(agent, after.map(|mark| mark.chat)).await?;
                let mut read = chat.read(after).await;
                read.cleared = self.cleared(agent);
                read.message_box = self.message_box(agent, chat.project, after.is_none()).await;
                Reply::Chat(read)
            }
            Request::ChatHistory { agent, before, count, around, after } => {
                let (items, more, later) = self.chat_history(agent, before, count, around, after).await?;
                Reply::ChatItems { items, more, later }
            }
            Request::AgentSearch { project, agents, text, tools, skip, count } => {
                self.search(project, agents, text, tools, skip, count).await?
            }
            Request::ProjectContinue { project, on } => {
                Reply::Project(self.set_continue(project, on, caller)?)
            }
            Request::ChatFile { agent, path } => {
                let chat = self.chat(agent, None).await?;
                let picture = self.picture(agent, &path).ok().flatten();
                let known = picture.is_some() || self.has_file(agent, &path);
                let (size, data) = chat.file(&picture.unwrap_or(path), known).await?;
                Reply::File { size, data }
            }
            Request::ChatSend { agent, id, text, files, revision } => {
                let _restarted = self.take_limit(agent).await?;
                let chat = self.chat(agent, None).await?;
                // Sent again after an answer that got lost.
                if !chat.has(&id) {
                    chat.send(id, text.clone(), self.ready_files(agent, &files)?)?;
                }
                if !files.is_empty() {
                    self.sent_files(agent, &files).await?;
                }
                if let Some(revision) = revision {
                    self.sent_message(agent, revision, &text).await?;
                }
                Reply::Done
            }
            Request::MessageSave { agent, revision, text } => {
                Reply::MessageBox(self.save_message(agent, revision, &text).await?)
            }
            Request::FileAdd { agent, id, path } => Reply::MessageBox(self.add_file(agent, id, path).await?),
            Request::FileRemove { agent, id } => Reply::MessageBox(self.remove_file(agent, id).await?),
            Request::DictateReady { agent } => {
                self.agent(agent)?;
                self.queue_recording(agent, None);
                Reply::Done
            }
            Request::Dictate { agent, id, audio } => {
                self.dictate(agent, id, &audio).await?;
                Reply::Done
            }
            Request::DictateRetry { agent, id } => {
                self.retry_recording(agent, id).await?;
                Reply::Done
            }
            Request::DictateDiscard { agent, id } => {
                self.discard_recording(agent, id).await?;
                Reply::Done
            }
            Request::ChatInterrupt { agent, send_now } => {
                if send_now && !self.agent_now(agent)?.sends_now {
                    let name = self.agent(agent)?.agent.name;
                    let message = format!("the CLI of {name} cannot send the waiting messages now");
                    return Err(Error::new(ErrorCode::InvalidRequest, message));
                }
                Reply::Withdrawn(self.chat(agent, None).await?.interrupt(send_now).await?)
            }
            Request::CallStart { agent, id, offer } => {
                Reply::CallAnswer { answer: self.start_call(agent, id, offer).await? }
            }
            Request::CallRead { agent, id, after } => Reply::Call(self.read_call(agent, id, after).await?),
            Request::CallEnd { agent, id } => {
                self.end_call(agent, id);
                Reply::Done
            }
            Request::AgentCompact { agent, instructions } => {
                self.compact_agent(agent, instructions, caller).await?
            }
            Request::AgentClear { agent, back } => self.clear_agent(agent, back, caller).await?,
            Request::AgentClone { agent, name } => self.clone_agent(agent, name, caller)?,
            Request::Usage => Reply::Usage(self.account_usage().await),
            Request::ChatSet { agent, model, effort, permission, auto_compact } => {
                if let (Caller::Agent { .. }, Some(permission)) = (caller, &permission) {
                    self.check_agent_may_set(agent, permission).await?;
                }
                Reply::Set { now: self.set_chat(agent, model, effort, permission, auto_compact).await? }
            }
            Request::AgentWait { agent, until, after_turn, timeout_ms } => {
                Reply::Agent(self.wait_for_agent(agent, &until, after_turn, timeout_ms).await?)
            }
            Request::AgentControl { agent, control, size } => {
                match self.control_agent(agent, &control, size).await? {
                    Some(terminal) => Reply::Terminal(terminal),
                    None => Reply::Agent(
                        self.agents()?
                            .into_iter()
                            .find(|a| a.id == agent)
                            .ok_or_else(|| Error::new(ErrorCode::NotFound, format!("no agent {agent}")))?,
                    ),
                }
            }
            Request::Peers => Reply::Peers(self.peers.lock().unwrap().clone()),
            Request::Devices => Reply::Devices(self.devices().await?),
            Request::MachineList => Reply::Machines(self.machines()?),
            Request::MachineAdd { ssh, name } => Reply::Machine(self.add_machine(&ssh, name, None)?),
            Request::MachineRename { id, name } => Reply::Machine(self.rename_machine(id, name)?),
            Request::Reach => self.reach().await,
            Request::MachineReach { id, name, hosts } => {
                Reply::Machine(self.reach_machine(id, &name, hosts)?)
            }
            Request::MachineRemove { id } => {
                self.remove_machine(id)?;
                Reply::Done
            }
            Request::MachineConnect { target, expects } => {
                // The sw8shop there names itself in the list from which the user opens a computer.
                if let Caller::Agent { .. } = caller {
                    let message = format!(
                        "Only the user can connect computers. Ask the user to run this in a terminal of their \
                         own: sw8shop machine connect {target}"
                    );
                    return Err(Error::new(ErrorCode::InvalidRequest, message));
                }
                Reply::Connect(self.connect_machine(&target, expects).await?)
            }
            Request::Logins => self.logins()?,
            Request::LoginRemove { key } => Reply::Notes(self.remove_login(&key, false).await?),
            Request::LoginLeave { key } => Reply::Notes(self.remove_login(&key, true).await?),
            Request::TerminalStart { project, argv, size } => {
                let _permit = self.may_start(project).await?;
                let id = Uuid::new_v4();
                let started = self.start_terminal(id, project, argv, size, BTreeMap::new(), None).await?;
                Reply::Terminal(started.info())
            }
            Request::TerminalList => {
                Reply::Terminals(self.terminals.lock().unwrap().iter().map(|t| t.info()).collect())
            }
            Request::TerminalKill { terminal } => {
                let terminal = self.terminal(terminal)?;
                if let Some(guard) = &terminal.guard {
                    let agent = self.agent(guard.agent)?.agent;
                    // A draft's setup agent has no name to stop it by: its terminal goes like the
                    // window's switch turns the draft off.
                    let draft = self.drafts.lock().unwrap().contains_key(&agent.project);
                    if draft {
                        self.end_agent(agent.id).await?;
                        let text = "The draft is off and keeps its conversation. The window turns it on.";
                        return Ok(Reply::Text(client::Text { text: text.into() }));
                    }
                    let (name, word) = (&agent.name, agent.word());
                    let message =
                        format!("it is the terminal of {name}, end it with: sw8shop agent stop {word}");
                    return Err(Error::new(ErrorCode::InvalidRequest, message));
                }
                terminal.kill().await?;
                Reply::Done
            }
            Request::DaemonStop
            | Request::Attach { .. }
            | Request::CallSound { .. }
            | Request::FileCopy { .. } => {
                unreachable!("the connection handles them")
            }
        })
    }

    fn terminal(&self, id: TerminalId) -> Result<Arc<Terminal>> {
        let found = self.terminals.lock().unwrap().iter().find(|t| t.id == id).cloned();
        found.ok_or_else(|| Error::new(ErrorCode::NotFound, format!("no live terminal {id}")))
    }

    /// The record of an agent's start comes first: if we die after it, the next daemon finds the events of
    /// this start.
    async fn start_terminal(
        self: &Arc<Self>,
        id: TerminalId,
        project: ProjectId,
        argv: Vec<String>,
        size: Size,
        extra_env: BTreeMap<String, String>,
        agent: Option<Start>,
    ) -> Result<Arc<Terminal>> {
        let invalid = |m| Error::new(ErrorCode::InvalidRequest, m);
        let size = usable(size).ok_or_else(|| invalid("the size is empty"))?;
        if argv.first().is_none_or(|program| program.is_empty()) {
            return Err(invalid("the command is empty"));
        }
        if self.stopping.load(Ordering::SeqCst) {
            return Err(Error::new(ErrorCode::NotReady, "the daemon stops"));
        }
        let mut cwd = self.project(project)?.root;
        let guard = match &agent {
            Some(start) => {
                self.db.lock().unwrap().start(id, start).map_err(internal)?;
                // After the record: the row has what this start must open.
                let row = self.agent(start.agent)?;
                cwd = self.start_folder(&row.agent)?;
                Some(Guard::new(&row, self.db.clone(), start.release.clone()))
            }
            None => None,
        };
        let mut env = child_env(&self.home, id, own_env());
        env.extend(extra_env);
        let spawn = Spawn { argv, env, cwd, size };
        let (terminal, mut output) = Terminal::start(id, project, spawn, guard)
            .map_err(|e| Error::new(ErrorCode::SpawnFailed, e.to_string()))?;
        self.terminals.lock().unwrap().push(terminal.clone());
        if let Some(guard) = &terminal.guard {
            let runner = agent::Runner::Terminal(terminal.clone());
            self.runners.lock().unwrap().insert(guard.agent, runner.clone());
            let daemon = self.clone();
            tokio::spawn(async move { daemon.watch_events(&runner).await });
        }
        let (daemon, t) = (self.clone(), terminal.clone());
        tokio::spawn(async move {
            let exit = t.follow(&mut output).await;
            daemon.terminals.lock().unwrap().retain(|other| other.id != t.id);
            daemon.session_ended(t.id);
            t.end(exit);
            let runner = agent::Runner::Terminal(t.clone());
            if let Some(guard) = &t.guard {
                let mut runners = daemon.runners.lock().unwrap();
                if runners.get(&guard.agent).is_some_and(|now| now.same(&runner)) {
                    runners.remove(&guard.agent);
                }
            }
            t.set_gone();
            daemon.ended(&runner);
        });
        // A stop that began meanwhile did not see this terminal.
        if self.stopping.load(Ordering::SeqCst) {
            terminal.kill().await?;
            return Err(Error::new(ErrorCode::NotReady, "the daemon stops"));
        }
        Ok(terminal)
    }

    /// No agent may run without the daemon. The next daemon starts them again.
    async fn stop_terminals(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        // First, while their programs can still tell the provider.
        self.end_calls().await;
        let mut ends = JoinSet::new();
        for runner in self.all_live() {
            ends.spawn(async move { (runner.id(), runner.kill().await) });
        }
        while let Some(end) = ends.join_next().await {
            if let Ok((id, Err(e))) = end {
                eprintln!("terminal {id}: {}", e.message);
            }
        }
    }

    /// The canonical path of an existing folder.
    fn folder_at(path: &Path) -> Result<PathBuf> {
        let invalid = |m: &str| Error::new(ErrorCode::InvalidRequest, format!("{}: {m}", path.display()));
        if !path.is_absolute() {
            return Err(invalid("the path must be absolute"));
        }
        let root = sw8_platform::canonical(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => {
                Error::new(ErrorCode::NotFound, format!("{}: no such folder", path.display()))
            }
            _ => invalid(&e.to_string()),
        })?;
        if !root.is_dir() {
            return Err(invalid("not a folder"));
        }
        if root.to_str().is_none() {
            return Err(invalid("the path is not UTF-8"));
        }
        Ok(root)
    }
}

/// Our own environment without what a child must not see, and with our sw8shop first in its PATH.
fn clean_env(home: &Home, own: impl Iterator<Item = (String, String)>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<_, _> = own
        .filter(|(name, _)| !HIDDEN_ENV.iter().any(|prefix| name.to_ascii_uppercase().starts_with(prefix)))
        .collect();
    env.insert("SW8SHOP_HOME".into(), home.0.to_string_lossy().into_owned());
    // So that a terminal or an addon's program finds the sw8shop that it belongs to.
    if let Some(folder) = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_owned())) {
        // Windows names it Path.
        let name =
            env.keys().find(|name| name.eq_ignore_ascii_case("PATH")).cloned().unwrap_or("PATH".into());
        let path = env.get(&name).cloned().unwrap_or_else(|| "/usr/bin:/bin".into());
        let rest = std::env::split_paths(&path).filter(|one| *one != folder);
        if let Ok(path) = std::env::join_paths([folder.clone()].into_iter().chain(rest)) {
            env.insert(name, path.to_string_lossy().into_owned());
        }
    }
    env
}

fn own_env() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
}

fn child_env(
    home: &Home,
    id: TerminalId,
    own: impl Iterator<Item = (String, String)>,
) -> BTreeMap<String, String> {
    let mut env = clean_env(home, own);
    env.extend(
        [
            ("TERM", "xterm-256color".to_owned()),
            ("COLORTERM", "truecolor".to_owned()),
            ("TERM_PROGRAM", "sw8shop".to_owned()),
            ("SW8SHOP_TERMINAL", id.to_string()),
        ]
        .map(|(name, value)| (name.to_owned(), value)),
    );
    env
}

/// The async twin of `frame::read`. Not cancel safe.
async fn read_frame(r: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<Frame>> {
    let mut header = [0; HEADER];
    if r.read(&mut header[..1]).await? == 0 {
        return Ok(None);
    }
    r.read_exact(&mut header[1..]).await?;
    let (kind, len) = frame::parse_header(header)?;
    let mut payload = vec![0; len];
    r.read_exact(&mut payload).await?;
    Ok(Some(Frame { kind, payload }))
}

async fn reply(w: &mut (impl AsyncWrite + Unpin), reply: Reply) -> io::Result<()> {
    w.write_all(&Frame::json(&reply).encode()).await
}

fn internal(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Internal, e)
}

fn not_answering(id: TerminalId) -> Error {
    let message = format!("terminal {id} does not answer");
    Error::new(ErrorCode::NotAnswering, message)
}

fn at(path: &Path, e: io::Error) -> Error {
    internal(format!("{}: {e}", path.display()))
}
