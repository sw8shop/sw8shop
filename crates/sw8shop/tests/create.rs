//! A project from a draft, whose setup agent is the robot of `agent_life`: no login, no network and no
//! real CLI. Its home is the private one of the instance, also for the default folder.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    time::Duration,
};
use sw8_protocol::{
    DraftId, Size,
    client::{
        AddonSelection, Agent, AgentState, AttachMode, Choice, Draft, DraftState, Error, ErrorCode, Hello,
        HelloFrom, Model, Project, ProjectState, ProposalText, Reply, Request,
    },
    frame::{self, Frame},
};
use sw8_tests::{Instance, Wire, code, sw8shop, wait_for};

const ROBOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/robot");

struct Mac {
    sw8: Instance,
    stream: UnixStream,
}

impl Mac {
    fn new() -> Mac {
        let sw8 = Instance::new();
        sw8.ok(&["project", "ls"]);
        sw8.ok(&["addon", "install", "--yes", ROBOT]);
        let hello = sw8.home().0.join("source-hello");
        fs::create_dir(&hello).unwrap();
        let manifest =
            "id = \"hello\"\nname = \"Hello\"\nversion = \"1.0.0\"\ndescription = \"Says hello\"\n";
        fs::write(hello.join("sw8shop-addon.toml"), manifest).unwrap();
        sw8.ok(&["addon", "install", "--yes", hello.to_str().unwrap()]);
        let stream = connect(&sw8);
        Mac { sw8, stream }
    }

    fn call(&mut self, request: Request) -> Result<Reply, Error> {
        call(&mut self.stream, &request)
    }

    fn draft(&mut self, request: Request) -> Draft {
        match self.call(request).unwrap() {
            Reply::Draft(draft) => draft,
            other => panic!("{other:?}"),
        }
    }

    fn save(&mut self, draft: DraftId, text: &str, model: Option<&str>) -> Draft {
        let (provider, model, text) = ("robot".into(), model.map(Into::into), text.into());
        self.draft(Request::DraftSave { draft, provider, model, effort: None, text })
    }

    fn read(&mut self, draft: DraftId) -> Draft {
        self.draft(Request::DraftRead { draft })
    }

    /// Opens the draft as the window does, and waits for the terminal of its setup agent.
    fn open(&mut self, draft: DraftId) -> Agent {
        let agent = self.read(draft).agent.unwrap();
        let size = Size { cols: 80, rows: 24 };
        let started = self.call(Request::AgentStart { agent: agent.id, size, new: false }).unwrap();
        assert!(matches!(started, Reply::Agent(Agent { terminal: Some(_), .. })), "{started:?}");
        self.read(draft).agent.unwrap()
    }

    /// A proposal from the setup agent, as its CLI would send it.
    fn propose(&self, agent: &Agent, proposal: Value) -> Result<Reply, Error> {
        let mut stream = UnixStream::connect(self.sw8.home().daemon_socket()).unwrap();
        call(&mut stream, &HelloFrom { hello: Hello::default(), terminal: agent.terminal }).unwrap();
        call(&mut stream, &Request::DraftPropose { draft: None, proposal })
    }

    fn projects(&self) -> Vec<Project> {
        self.sw8.json(&["project", "ls"])
    }

    /// Wide enough for a command line with the path of the CLI.
    fn attach(&self, agent: &Agent) -> Wire {
        let mut wire = Wire::connect(&self.sw8.home().daemon_socket());
        wire.send(&Hello::default());
        let _: Reply = wire.message();
        let size = Size { cols: 200, rows: 24 };
        wire.send(&Request::Attach { terminal: agent.terminal.unwrap(), mode: AttachMode::Take, size });
        let _: Reply = wire.message();
        wire
    }
}

fn connect(sw8: &Instance) -> UnixStream {
    let mut stream = UnixStream::connect(sw8.home().daemon_socket()).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    call(&mut stream, &Hello::default()).unwrap();
    stream
}

fn call(stream: &mut UnixStream, message: &impl serde::Serialize) -> Result<Reply, Error> {
    frame::write(stream, &Frame::json(message)).unwrap();
    match frame::read(stream).unwrap().unwrap().parse().unwrap() {
        Reply::Error(e) => Err(e),
        reply => Ok(reply),
    }
}

fn invoices() -> Value {
    json!({
        "name": "Invoices", "folder": "invoices", "folders": ["web", "notes/plans"],
        "agents": [
            {"name": "lead", "owns": "planning", "options": {"loud": "yes"}},
            {"name": "web", "owns": "web/ and a|b"},
        ],
        "addons": [{"id": "hello", "reason": "It greets."}],
        "workflow": "The lead reviews.", "rules": ["Tests pass before a merge"],
        "first_task": "Create one invoice", "summary": "Invoices for a shop.",
    })
}

/// What the robot's adapter got last, in the draft's folder.
fn last_ask(folder: &Path) -> Value {
    let all = fs::read_to_string(folder.join("asks")).unwrap();
    serde_json::from_str(all.lines().last().unwrap()).unwrap()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_draft_is_a_setup_agent_that_proposes_until_the_user_approves() {
    let mut mac = Mac::new();
    let home = mac.sw8.home();
    let Reply::Planners(planners) = mac.call(Request::Planners).unwrap() else { panic!() };
    let robot = planners.iter().find(|p| p.provider == "robot").unwrap();
    let fast = Model {
        id: "fast".into(),
        name: "Fast".into(),
        efforts: vec![Choice { id: "low".into(), name: "Low".into() }],
    };
    assert_eq!(
        (&robot.models[..], &robot.efforts[..]),
        (&[fast][..], &[][..]),
        "each model with its efforts"
    );

    let id = DraftId::new_v4();
    let saved = mac.save(id, "An invoice tool", None);
    let agent = saved.agent.clone().unwrap();
    assert_eq!(
        (&saved.title[..], saved.state, &saved.unsent[..]),
        ("New project", DraftState::Idle, "An invoice tool")
    );
    assert_eq!((agent.state, agent.terminal), (AgentState::Stopped, None), "nothing starts by itself");
    let folder = home.drafts().join(id.to_string());
    assert_eq!((mode(&folder), mode(&home.drafts().join(format!("{id}.json")))), (0o700, 0o600));
    assert!(mac.projects().is_empty(), "no list shows the project of a draft");
    let open = mac.sw8.run(&["--json", "project", "open", folder.to_str().unwrap()]);
    assert_eq!(code(&open), "no_project");

    let started = mac.open(id);
    let launch = last_ask(&folder);
    assert_eq!((&launch["draft"]["title"], &launch["agent"]["model"]), (&json!("New project"), &Value::Null));
    let hello = json!({"id": "hello", "name": "Hello", "description": "Says hello"});
    assert!(launch["draft"]["addons"].as_array().unwrap().contains(&hello), "{launch}");
    assert_eq!(mac.read(id).state, DraftState::Running);

    // The setup agent proposes with the CLI in its own terminal, in any folder, and learns at once all
    // that it must fix.
    let mut wire = mac.attach(&started);
    let mut bad = invoices();
    bad["folder"] = json!("../invoices");
    bad["tasks"] = json!([]);
    bad["agents"][1]["name"] = json!("lead");
    bad["agents"][1]["role"] = json!("web");
    fs::write(folder.join("bad.json"), bad.to_string()).unwrap();
    fs::write(folder.join("proposal.json"), invoices().to_string()).unwrap();
    let cli = sw8shop();
    wire.input(&format!(
        "run cd / && {} draft propose {}\r",
        cli.display(),
        folder.join("bad.json").display()
    ));
    wire.see("CODE=1");
    let output = fs::read_to_string(folder.join("output")).unwrap();
    for problem in [
        "folder \"../invoices\"",
        "unknown field \"tasks\"",
        "agents[1]: unknown field \"role\"",
        "agents[1].name \"lead\": another agent has it",
    ] {
        assert!(output.contains(problem), "{problem}: {output}");
    }
    wire.input(&format!("run {} draft propose proposal.json\r", cli.display()));
    wire.see("CODE=0");
    let proposed = mac.read(id);
    let proposal = proposed.proposal.clone().unwrap();
    assert_eq!((&proposed.title[..], &proposal.root), ("Invoices", &home.projects().join("invoices")));
    assert!(!home.projects().exists(), "nothing is written before the approval");
    let (name, provider) = ("w".into(), "robot".into());
    let add = Request::AgentAdd {
        project: id,
        name,
        provider,
        model: None,
        effort: None,
        folder: None,
        conversation: None,
    };
    assert_eq!(mac.call(add).unwrap_err().code, ErrorCode::InvalidRequest, "a draft has no teammates");
    let delete = Request::ProjectDelete { project: id, trash: false };
    assert_eq!(mac.call(delete).unwrap_err().code, ErrorCode::InvalidRequest, "DraftDelete ends a draft");

    // Another model: the same conversation goes on with it.
    mac.save(id, "", Some("fast"));
    let again = wait_for("the restart", || {
        Some(mac.read(id).agent.unwrap()).filter(|a| a.terminal.is_some() && a.terminal != started.terminal)
    });
    let starts = wait_for("its second start", || {
        let starts = fs::read_to_string(folder.join("starts")).ok()?;
        (starts.lines().count() > 1).then_some(starts)
    });
    assert!(starts.lines().nth(1).unwrap().starts_with("resume "), "{starts}");
    assert_eq!(mac.read(id).model.as_deref(), Some("fast"));
    assert_eq!(last_ask(&folder)["agent"]["model"], "fast");
    let (provider, text) = ("hello".into(), String::new());
    let other = mac.call(Request::DraftSave { draft: id, provider, model: None, effort: None, text });
    assert!(other.unwrap_err().message.contains("cannot propose projects"));

    // The user edits the saved version. A model of its own for one agent, not that of the setup agent.
    let mut text = proposal.text();
    text.agents[1].model = Some("fast".into());
    text.agents[1].effort = Some("high".into());
    let edit = |revision, proposal| Request::DraftEdit { draft: id, revision, proposal };
    let answer = |revision, accept| Request::DraftSuggestion { draft: id, revision, accept };
    // The agent proposed again while the user edited the older one: both stay.
    mac.propose(&again, invoices()).unwrap();
    let both = mac.draft(edit(proposal.revision, text.clone()));
    let edited = both.proposal.unwrap();
    assert!(edited.edited && edited.revision != proposal.revision && edited.agents[0].model.is_none());
    assert!(both.suggestion.is_some_and(|newer| !newer.edited && newer.agents[1].model.is_none()));
    // A new proposal of the setup agent waits for the user's yes, and it can see the user's version.
    let mut wire = mac.attach(&again);
    wire.input(&format!("run {} draft propose proposal.json\r", cli.display()));
    wire.see("CODE=0");
    let output = fs::read_to_string(folder.join("output")).unwrap();
    assert!(output.contains("waits for the user's yes"), "{output}");
    let waiting = mac.read(id);
    let suggestion = waiting.suggestion.unwrap();
    assert_eq!((waiting.proposal.as_ref(), suggestion.edited), (Some(&edited), false));
    wire.input(&format!("run {} draft show\r", cli.display()));
    // The screen still has the code of the proposal.
    let shown: ProposalText = wait_for("the saved version", || {
        serde_json::from_str(&fs::read_to_string(folder.join("output")).ok()?).ok()
    });
    assert_eq!(shown.agents[1].model.as_deref(), Some("fast"));
    let declined = mac.draft(answer(suggestion.revision, false));
    assert_eq!((declined.proposal.as_ref(), declined.suggestion), (Some(&edited), None));
    let stale = mac.call(edit(proposal.revision, text.clone())).unwrap_err();
    assert_eq!(stale.code, ErrorCode::Conflict, "the saved version is the user's own");
    mac.propose(&again, invoices()).unwrap();

    // Nobody reads the draft, and its setup agent runs on until it is off. A restart of the daemon
    // starts it again in its conversation, also with a new state.db.
    mac.sw8.ok(&["daemon", "stop"]);
    fs::rename(home.database(), home.0.join("old.db")).unwrap();
    mac.sw8.ok(&["project", "ls"]);
    mac.stream = connect(&mac.sw8);
    let all = wait_for("it runs again", || {
        let Reply::Drafts(all) = mac.call(Request::Drafts).unwrap() else { panic!() };
        (all[0].state == DraftState::Running).then_some(all)
    });
    assert_eq!((all.len(), &all[0].title[..], all[0].proposal), (1, "Invoices", true));
    assert_eq!(all[0].agent, Some(again.id));
    let starts = fs::read_to_string(folder.join("starts")).unwrap();
    assert!(starts.lines().last().unwrap().starts_with("resume "), "{starts}");
    mac.call(Request::AgentStop { agent: again.id }).unwrap();
    let now = mac.read(id);
    let stopped = now.agent.unwrap();
    assert_eq!(
        (stopped.id, stopped.state, now.proposal.as_ref()),
        (again.id, AgentState::Stopped, Some(&edited))
    );
    let suggestion = now.suggestion.expect("it stays through a restart");
    let accepted = mac.draft(answer(suggestion.revision, true)).proposal.unwrap();
    assert!(accepted.edited && accepted.revision == suggestion.revision, "the user's now, like an edit");
    let older = mac.call(edit(edited.revision, text.clone())).unwrap_err();
    assert_eq!(older.code, ErrorCode::Conflict, "an older window does not replace it");
    let agent = mac.open(id);
    mac.propose(&agent, invoices()).unwrap();
    let later = mac.read(id);
    assert_eq!(later.proposal.as_ref(), Some(&accepted), "a later proposal waits for the user's yes");
    // A kill of its terminal turns the draft off, as the window's switch does.
    let killed = mac.sw8.ok(&["terminal", "kill", &agent.terminal.unwrap().to_string()]);
    assert!(killed.contains("The draft is off"), "{killed}");
    assert_eq!(mac.read(id).agent.unwrap().state, AgentState::Stopped);
    let newer = later.suggestion.unwrap();
    let both = mac.draft(edit(accepted.revision, text));
    let proposal = both.proposal.unwrap();
    assert_eq!((proposal.agents[1].model.as_deref(), both.suggestion), (Some("fast"), Some(newer)));

    // A proposal follows the folder of new projects that the user chooses after it.
    let chosen = home.0.join("chosen");
    mac.sw8.ok(&["settings", "projects-folder", chosen.to_str().unwrap()]);
    let moved = mac.call(Request::DraftCreate { draft: id, revision: proposal.revision }).unwrap_err();
    assert!(moved.message.contains("new projects go to"), "{moved:?}");
    let proposal = mac.read(id).proposal.unwrap();
    assert_eq!(proposal.root, chosen.join("invoices"));

    // The approval creates the saved version, ends the draft and starts the team. Here their first
    // launch fails.
    fs::write(home.0.join("fail-launch"), "").unwrap();
    let created = mac.draft(Request::DraftCreate { draft: id, revision: proposal.revision });
    let project = created.project.clone().unwrap();
    assert_eq!(
        (created.state, &created.agent, mac.projects()),
        (DraftState::Created, &None, vec![project.clone()])
    );
    let root = chosen.join("invoices");
    assert_eq!(project.root, root.canonicalize().unwrap());
    assert!(root.join("web").is_dir() && root.join("notes/plans").is_dir() && !root.join(".git").exists());
    let guide = fs::read_to_string(root.join("AGENTS.md")).unwrap();
    let team = "| lead (lead) | planning |\n| web | web/ and a\\|b |\n";
    assert!(guide.starts_with("# Invoices\n\nInvoices for a shop.\n\n## Team\n"), "{guide}");
    assert!(guide.contains(team) && guide.ends_with("\n\n- Tests pass before a merge\n"), "{guide}");
    assert!(guide.contains("\nThe lead reviews.\n\n## Rules\n") && !guide.contains("{"), "{guide}");
    assert_eq!(fs::read_to_string(root.join("CLAUDE.md")).unwrap(), "@AGENTS.md\n");
    let agents: Vec<Agent> = mac.sw8.json(&["agent", "ls"]);
    assert_eq!((agents.len(), created.lead), (2, Some(agents[0].id)));
    let launches = || {
        let all = fs::read_to_string(root.join("asks")).unwrap_or_default();
        let all = all.lines().map(|line| serde_json::from_str::<Value>(line).unwrap());
        all.filter(|ask| ask["verb"] == json!(["launch"])).collect::<Vec<_>>()
    };
    let team = |done: &dyn Fn(&Agent) -> bool| {
        let all: Vec<Agent> = mac.sw8.json(&["agent", "ls"]);
        all.iter().all(done).then_some(())
    };
    let failed = |a: &Agent| {
        a.state == AgentState::Stopped
            && a.problem.as_ref().is_some_and(|p| p.contains("robot cannot start now"))
    };
    wait_for("the failed starts", || team(&failed));
    let first = launches();
    assert_eq!(first.len(), 2, "nothing tries again by itself");
    // Only the first launch says that sw8shop made this folder, also when it fails.
    assert!(first.iter().all(|ask| ask["new_folder"] == json!(true)), "{first:?}");
    fs::remove_file(home.0.join("fail-launch")).unwrap();
    mac.sw8.ok(&["project", "off", "Invoices"]);
    mac.sw8.ok(&["project", "on", "Invoices"]);
    wait_for("the team runs", || team(&|a| a.state == AgentState::Running && a.problem.is_none()));
    let all = launches();
    assert!(all.len() == 4 && all[2..].iter().all(|ask| ask.get("new_folder").is_none()), "{all:?}");
    let file = fs::read_to_string(root.join(".sw8shop/project.json")).unwrap();
    assert!(!file.contains("loud"), "the settings of a provider stay on the computer");
    assert_eq!(
        agents.iter().map(|a| (a.model.as_deref(), a.effort.as_deref())).collect::<Vec<_>>(),
        [(None, None), (Some("fast"), Some("high"))]
    );
    let ask = all.iter().rfind(|ask| ask["agent"]["id"] == json!(agents[1].id)).unwrap();
    assert_eq!((&ask["agent"]["model"], &ask["agent"]["effort"]), (&json!("fast"), &json!("high")));
    assert!(ask.get("draft").is_none(), "{ask}");
    let add = ["agent", "add", "tester", "--project", "Invoices", "--provider", "robot", "--model", "fast"];
    let tester: Agent = mac.sw8.json(&add);
    assert_eq!((tester.model.as_deref(), tester.effort), (Some("fast"), None));
    let used: Vec<AddonSelection> = mac.sw8.json(&["addon", "ls", "--project", "Invoices"]);
    assert!(used.len() == 2 && used.iter().all(|s| s.problem.is_none()), "{used:?}");
    assert!(stopped.native_session.is_some() && !home.0.join("forgotten").exists(), "the approval keeps it");
    assert_eq!(fs::read_dir(home.drafts()).unwrap().count(), 0, "nothing of the draft is left");
    assert_eq!(mac.draft(Request::DraftCreate { draft: id, revision: proposal.revision }), created);
}

#[test]
fn a_deleted_draft_ends_its_setup_agent_and_an_old_one_stays_untouched() {
    let mut mac = Mac::new();
    let home = mac.sw8.home();
    let old = home.drafts().join(format!("{}.json", DraftId::new_v4()));
    fs::create_dir_all(home.drafts()).unwrap();
    fs::write(&old, r#"{"format": 1, "messages": []}"#).unwrap();
    mac.sw8.ok(&["daemon", "stop"]);
    mac.sw8.ok(&["project", "ls"]);
    mac.stream = connect(&mac.sw8);
    let id = DraftId::new_v4();
    mac.save(id, "", None);
    let agent = mac.open(id);
    let empty = mac.propose(&agent, json!({"name": "x"})).unwrap_err().message;
    assert!(empty.contains("folder \"\"") && empty.contains("agents: none"), "{empty}");
    let mut extra = invoices();
    extra["agents"][0]["remote_control"] = json!("on");
    assert!(mac.propose(&agent, extra).unwrap_err().message.contains("remote_control"));
    // Another conversation opened in its CLI later is not one that the draft began.
    let began = wait_for("its conversation", || mac.read(id).agent.unwrap().native_session);
    let mut wire = mac.attach(&agent);
    wire.input("clear\r");
    wire.see("CLEARED");
    wait_for("the other conversation", || {
        mac.read(id).agent.unwrap().native_session.filter(|now| *now != began).map(drop)
    });
    let Reply::Text(said) = mac.call(Request::DraftDelete { draft: id }).unwrap() else { panic!() };
    assert_eq!(said.text, "The draft and its conversation are deleted.");
    assert_eq!(fs::read_to_string(home.0.join("forgotten")).unwrap(), format!("{began}\n"));
    assert!(mac.sw8.json::<Vec<Agent>>(&["agent", "ls"]).is_empty());
    wait_for("its terminal ends", || {
        mac.sw8.json::<Vec<Value>>(&["terminal", "ls"]).is_empty().then_some(())
    });
    assert_eq!(mac.call(Request::DraftRead { draft: id }).unwrap_err().code, ErrorCode::NotFound);
    let Reply::Drafts(all) = mac.call(Request::Drafts).unwrap() else { panic!() };
    assert!(all.is_empty());
    let left: Vec<PathBuf> = fs::read_dir(home.drafts()).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(left, [old], "a draft of another format is neither continued nor deleted");

    // A CLI that cannot delete it: the user learns that the conversation stays.
    fs::write(home.0.join("forget-fails"), "").unwrap();
    let id = DraftId::new_v4();
    mac.save(id, "", None);
    mac.open(id);
    wait_for("its conversation", || mac.read(id).agent.unwrap().native_session);
    let Reply::Text(said) = mac.call(Request::DraftDelete { draft: id }).unwrap() else { panic!() };
    assert!(
        said.text.starts_with("The draft is deleted. Its conversation stays")
            && said.text.contains("cannot delete")
    );
    let Reply::Text(said) = mac.call(Request::DraftDelete { draft: id }).unwrap() else { panic!() };
    assert_eq!(said.text, "The draft is deleted.");

    // A running draft whose file is gone, as after a crash in its approval: its setup agent stays off.
    let id = DraftId::new_v4();
    mac.save(id, "", None);
    mac.open(id);
    mac.sw8.ok(&["daemon", "stop"]);
    fs::remove_file(home.drafts().join(format!("{id}.json"))).unwrap();
    mac.sw8.ok(&["project", "ls"]);
    assert!(mac.sw8.json::<Vec<Agent>>(&["agent", "ls"]).is_empty());
}

#[test]
fn another_provider_gets_a_new_setup_agent_without_the_old_conversation() {
    let mut mac = Mac::new();
    // The same robot under another id.
    let other = mac.sw8.home().0.join("source-robot2");
    let copied = std::process::Command::new("cp").args(["-R", ROBOT]).arg(&other).status().unwrap();
    assert!(copied.success());
    let manifest = fs::read_to_string(other.join("sw8shop-addon.toml")).unwrap();
    fs::write(other.join("sw8shop-addon.toml"), manifest.replace("id = \"robot\"", "id = \"robot2\""))
        .unwrap();
    mac.sw8.ok(&["addon", "install", "--yes", other.to_str().unwrap()]);
    let id = DraftId::new_v4();
    mac.save(id, "", None);
    mac.open(id);
    let first = wait_for("its conversation", || {
        Some(mac.read(id).agent.unwrap()).filter(|a| a.native_session.is_some())
    });

    let (provider, text) = ("robot2".into(), String::new());
    mac.draft(Request::DraftSave { draft: id, provider, model: None, effort: None, text });
    let now = wait_for("the restart", || Some(mac.read(id).agent.unwrap()).filter(|a| a.terminal.is_some()));
    assert_ne!(now.id, first.id);
    assert_eq!(now.provider, "robot2");
    assert_ne!(
        now.native_session, first.native_session,
        "it does not resume the conversation of the other CLI"
    );
}

#[test]
fn a_draft_runs_until_the_user_turns_it_off() {
    let mut mac = Mac::new();
    let id = DraftId::new_v4();
    mac.save(id, "", None);
    let first = mac.open(id);
    mac.call(Request::AgentPrompt { agent: first.id, text: "hello".into(), paths: vec![] }).unwrap();
    let wait = Request::AgentWait {
        agent: first.id,
        until: vec!["done".into()],
        after_turn: Some(first.turns),
        timeout_ms: 20_000,
    };
    mac.call(wait).unwrap();
    let began = mac.read(id).agent.unwrap().native_session.unwrap();
    mac.call(Request::AgentStop { agent: first.id }).unwrap();
    let Reply::Drafts(all) = mac.call(Request::Drafts).unwrap() else { panic!() };
    assert_eq!((all[0].state, all[0].agent), (DraftState::Idle, Some(first.id)), "off, and it stays");
    let again = mac.open(id);
    assert_eq!((again.id, again.state), (first.id, AgentState::Running));
    assert_eq!(again.native_session, Some(began), "on again, the same conversation");
}

/// The switch that turns a draft off while its setup agent restarts wins.
#[test]
fn a_draft_turned_off_during_a_restart_stays_off() {
    let mut mac = Mac::new();
    let id = DraftId::new_v4();
    mac.save(id, "", None);
    // It ends only by SIGKILL, so the restart's stop takes a while.
    fs::write(mac.sw8.home().drafts().join(id.to_string()).join("mode"), "stubborn").unwrap();
    let agent = mac.open(id);
    let sw8 = &mac.sw8;
    std::thread::scope(|s| {
        s.spawn(|| call(&mut connect(sw8), &Request::AgentRestart { agent: agent.id }));
        std::thread::sleep(Duration::from_millis(500));
        call(&mut connect(sw8), &Request::AgentStop { agent: agent.id }).unwrap();
    });
    let Reply::Drafts(all) = mac.call(Request::Drafts).unwrap() else { panic!() };
    assert_eq!(all[0].state, DraftState::Idle, "off");
    assert_eq!(mac.read(id).agent.unwrap().state, AgentState::Stopped);
}

/// Also while another model restarts it, and the model is saved.
#[test]
fn a_draft_turned_off_during_a_model_change_stays_off() {
    let mut mac = Mac::new();
    let id = DraftId::new_v4();
    mac.save(id, "", None);
    fs::write(mac.sw8.home().drafts().join(id.to_string()).join("mode"), "stubborn").unwrap();
    let agent = mac.open(id);
    let sw8 = &mac.sw8;
    let saved = std::thread::scope(|s| {
        let save = s.spawn(|| {
            let (provider, model, text) = ("robot".into(), Some("fast".into()), String::new());
            call(&mut connect(sw8), &Request::DraftSave { draft: id, provider, model, effort: None, text })
        });
        std::thread::sleep(Duration::from_millis(500));
        call(&mut connect(sw8), &Request::AgentStop { agent: agent.id }).unwrap();
        save.join().unwrap()
    });
    let Reply::Draft(saved) = saved.unwrap() else { panic!() };
    assert_eq!(saved.model.as_deref(), Some("fast"));
    let Reply::Drafts(all) = mac.call(Request::Drafts).unwrap() else { panic!() };
    assert_eq!(all[0].state, DraftState::Idle, "off");
    assert_eq!(mac.read(id).agent.unwrap().state, AgentState::Stopped);
}

#[test]
fn open_takes_only_a_sw8shop_project() {
    let mut mac = Mac::new();
    let home = mac.sw8.home();
    let plain = home.0.join("code");
    fs::create_dir_all(plain.join("web")).unwrap();
    fs::write(plain.join("AGENTS.md"), "mine").unwrap();
    let open =
        |sw8: &Instance, folder: &Path| sw8.run(&["--json", "project", "open", folder.to_str().unwrap()]);
    let refused = open(&mac.sw8, &plain);
    assert_eq!(code(&refused), "no_project");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("sw8shop project create"), "{refused:?}");
    assert_eq!(code(&open(&mac.sw8, &plain.join("AGENTS.md"))), "invalid_request");
    let mut names: Vec<_> = fs::read_dir(&plain).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["AGENTS.md", "web"], "open never sets anything up");
    assert!(mac.projects().is_empty());

    let id = DraftId::new_v4();
    mac.save(id, "", None);
    let agent = mac.open(id);
    mac.propose(&agent, invoices()).unwrap();
    let revision = mac.read(id).proposal.unwrap().revision;
    let root = mac.draft(Request::DraftCreate { draft: id, revision }).project.unwrap().root;
    // A project moves stopped: its agents write .sw8shop while they run.
    mac.sw8.ok(&["daemon", "stop"]);

    // Another Mac knows only what it opens, also in its default folder.
    let two = Mac::new();
    let all = two.sw8.home().projects();
    fs::create_dir(&all).unwrap();
    let elsewhere = two.sw8.home().0.join("elsewhere");
    for target in [&all.join("invoices"), &elsewhere] {
        let copied = std::process::Command::new("/bin/cp").arg("-Rp").args([&root, target]).status();
        assert!(copied.unwrap().success());
    }
    assert!(two.projects().is_empty());
    let opened: Project = two.sw8.json(&["project", "open", elsewhere.to_str().unwrap()]);
    assert_eq!(opened.root, elsewhere.canonicalize().unwrap());
    assert_eq!(two.projects(), [opened]);

    // Only create makes one, off, in a folder with files, in a new one, or by its name in the default folder.
    let create = |args: &[&str]| two.sw8.run(&[&["--json", "project", "create"], args].concat());
    let path = plain.to_str().unwrap();
    let made: Project = serde_json::from_slice(&create(&["Code", "--path", path]).stdout).unwrap();
    assert_eq!(
        (&made.name[..], made.state, &made.root),
        ("Code", ProjectState::Off, &plain.canonicalize().unwrap())
    );
    assert_eq!(fs::read_to_string(plain.join("AGENTS.md")).unwrap(), "mine");
    let again = create(&["Code", "--path", path]);
    assert_eq!(code(&again), "invalid_request");
    assert!(String::from_utf8_lossy(&again.stderr).contains("open already"), "{again:?}");
    let deep = two.sw8.home().0.join("new/deep");
    let taken = create(&["Code", "--path", deep.to_str().unwrap()]);
    assert!(String::from_utf8_lossy(&taken.stderr).contains("already named Code"), "{taken:?}");
    assert!(!deep.exists(), "a refusal makes no folder");
    assert!(create(&["Deep", "--path", deep.to_str().unwrap()]).status.success());
    let shop: Project = serde_json::from_slice(&create(&["shop"]).stdout).unwrap();
    assert_eq!(shop.root, all.join("shop").canonicalize().unwrap());
    // An agent's CLI may trust the folder that create made itself, and not one that the user named.
    for (project, new) in [("shop", json!(true)), ("Deep", Value::Null)] {
        two.sw8.ok(&["addon", "enable", "robot", "--project", project]);
        two.sw8.ok(&["agent", "add", "x", "--project", project, "--provider", "robot"]);
        two.sw8.ok(&["project", "on", project]);
        let root = if project == "shop" { &shop.root } else { &deep };
        let launch = wait_for("its first start", || {
            let asks = fs::read_to_string(root.join("asks")).ok()?;
            let mut asks = asks.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok());
            asks.find(|ask| ask["verb"] == json!(["launch"]))
        });
        assert_eq!(launch["new_folder"], new, "{project}: {launch}");
    }
    for name in ["a/b", "..", ""] {
        assert_eq!(code(&create(&[name])), "invalid_request", "{name}");
    }

    // Git gets the project without its conversations, unless it has them already.
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(&plain).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let ignore = plain.join(".sw8shop/.gitignore");
    fs::create_dir_all(plain.join(".sw8shop/data/robot")).unwrap();
    fs::write(plain.join(".sw8shop/data/robot/chat"), "private").unwrap();
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    let added = git(&["ls-files"]);
    assert!(added.contains(".sw8shop/project.json") && !added.contains("data"), "{added}");
    let restart = || {
        two.sw8.ok(&["daemon", "stop"]);
        two.sw8.ok(&["project", "ls"]);
    };
    fs::remove_file(&ignore).unwrap();
    restart();
    wait_for("the file for an existing project", || ignore.exists().then_some(()));
    fs::write(&ignore, "").unwrap();
    git(&["add", "-A"]);
    restart();
    assert_eq!(fs::read_to_string(&ignore).unwrap(), "", "it is the user's");
    fs::remove_file(&ignore).unwrap();
    restart();
    assert!(!ignore.exists(), "git has the conversations already");

    // A folder whose project file is gone has no project any more.
    fs::remove_dir_all(plain.join(".sw8shop")).unwrap();
    assert_eq!(code(&open(&two.sw8, &plain)), "no_project");
    assert_eq!(create(&["Code", "--path", path]).status.code(), Some(0));
}

#[test]
fn a_folder_with_old_conversations_becomes_a_project_whose_agents_continue_them() {
    let mut mac = Mac::new();
    let home = mac.sw8.home();
    let shop = home.0.join("shop");
    fs::create_dir_all(shop.join("api")).unwrap();
    let shop = shop.canonicalize().unwrap();
    fs::write(shop.join("AGENTS.md"), "# Shop\n\nMine.\n").unwrap();
    fs::write(shop.join("CLAUDE.md"), "Also mine").unwrap();
    let old = home.0.join("robot-cli");
    fs::create_dir(&old).unwrap();
    for (id, folder) in [("first", &shop), ("open", &shop.join("api")), ("broken", &shop), ("far", &home.0)] {
        fs::write(old.join(id), format!("word-{id}")).unwrap();
        fs::write(old.join(format!("{id}.folder")), folder.to_str().unwrap()).unwrap();
    }
    let path = shop.to_str().unwrap();
    let listed = mac.sw8.ok(&["project", "conversations", path]);
    assert!(
        listed.contains("About first") && listed.contains("open now") && !listed.contains("far"),
        "{listed}"
    );

    let id = DraftId::new_v4();
    mac.save(id, "", None);
    let agent = mac.open(id);
    let proposal = |second: &str| {
        json!({
            "name": "Shop", "folder": path, "folders": ["web"],
            "agents": [
                {"name": "lead", "owns": "planning", "conversation": "first"},
                {"name": "api", "owns": "api/", "conversation": second},
            ],
            "rules": ["Be kind"], "summary": "A shop.",
        })
    };
    let wrong = mac.propose(&agent, proposal("far")).unwrap_err().message;
    assert!(wrong.contains("agents[1].conversation") && wrong.lines().count() == 1, "{wrong}");

    // A failed import leaves the folder as it was.
    mac.propose(&agent, proposal("broken")).unwrap();
    let revision = mac.read(id).proposal.unwrap().revision;
    let failed = mac.call(Request::DraftCreate { draft: id, revision }).unwrap_err();
    assert!(failed.message.contains("robot cannot read this one"), "{failed:?}");
    assert!(!shop.join(".sw8shop").exists() && !shop.join("web").exists());

    let Reply::Text(told) = mac.propose(&agent, proposal("open")).unwrap() else { panic!() };
    assert!(told.text.contains("open in another program"), "{}", told.text);
    let shown = mac.read(id).proposal.unwrap();
    assert_eq!(
        (&shown.root, &shown.changes[..]),
        (&shop, &["AGENTS.md".to_string(), "CLAUDE.md".into()][..])
    );
    assert_eq!(shown.creates, [".sw8shop/", "web/"]);
    let edit = Request::DraftEdit { draft: id, revision: shown.revision, proposal: shown.text() };
    let revision = mac.draft(edit).proposal.unwrap().revision;
    let project = mac.draft(Request::DraftCreate { draft: id, revision }).project.unwrap();
    assert_eq!(project.root, shop);
    let guide = fs::read_to_string(shop.join("AGENTS.md")).unwrap();
    assert!(guide.starts_with("# Shop\n\nMine.\n\n## Team\n") && guide.ends_with("- Be kind\n"), "{guide}");
    assert_eq!(fs::read_to_string(shop.join("CLAUDE.md")).unwrap(), "Also mine\n\n@AGENTS.md\n");

    // Each goes on in a copy with its own id, where its conversation began.
    let continued = |name: &str, word: &str, folder: Option<&str>| {
        let agent = wait_for(name, || {
            let all: Vec<Agent> = mac.sw8.json(&["agent", "ls"]);
            all.into_iter().find(|a| a.name == name && a.state == AgentState::Running)
        });
        assert_eq!(agent.folder.as_deref(), folder);
        assert!(!["first", "open"].contains(&agent.native_session.as_deref().unwrap()));
        let mut wire = mac.attach(&agent);
        wire.input("recall\r");
        wire.see(&format!("WORD={word}"));
    };
    continued("lead", "word-first", None);
    continued("api", "word-open", Some("api"));
    let add = ["agent", "add", "third", "--provider", "robot", "--continue", "first", "--project", "Shop"];
    mac.sw8.ok(&add);
    continued("third", "word-first", None);
    assert_eq!(fs::read_to_string(old.join("first")).unwrap(), "word-first");
}

/// The setup agent names the draft, and a name of the user counts more, also for the project.
#[test]
fn a_draft_has_the_name_of_the_user_else_of_its_setup_agent() {
    let mut mac = Mac::new();
    let id = DraftId::new_v4();
    mac.save(id, "", None);
    let agent = mac.open(id);
    let socket = mac.sw8.home().daemon_socket();
    let called = |title: &str| {
        let mut stream = UnixStream::connect(&socket).unwrap();
        call(&mut stream, &HelloFrom { hello: Hello::default(), terminal: agent.terminal }).unwrap();
        match call(&mut stream, &Request::DraftTitle { draft: None, title: title.into() }) {
            Ok(Reply::Draft(draft)) => Ok(draft.title),
            other => Err(format!("{other:?}")),
        }
    };
    let named = |title: &str| Request::DraftTitle { draft: Some(id), title: title.into() };
    let names =
        |draft: Draft| (draft.title, draft.proposal.map(|p| p.name), draft.suggestion.map(|s| s.name));
    let some = |name: &str| Some(name.to_owned());

    assert_eq!(called("Bills").unwrap(), "Bills");
    assert!(called("").is_err());
    mac.propose(&agent, invoices()).unwrap();
    assert_eq!(names(mac.read(id)), ("Invoices".into(), some("Invoices"), None));
    assert_eq!(called("Money").unwrap(), "Money");

    // The user's name goes into the proposal, which still changes without the user's yes.
    let renamed = mac.draft(named("Shop"));
    assert!(!renamed.proposal.as_ref().unwrap().edited);
    assert_eq!(names(renamed), ("Shop".into(), some("Shop"), None));
    assert_eq!(called("Money").unwrap(), "Shop");
    let Reply::Text(told) = mac.propose(&agent, invoices()).unwrap() else { panic!() };
    assert!(told.text.contains("named the draft \"Shop\""), "{}", told.text);
    assert_eq!(names(mac.read(id)), ("Shop".into(), some("Shop"), None));

    // A name in the edited proposal is the user's too.
    let shown = mac.read(id).proposal.unwrap();
    let proposal = ProposalText { name: "Store".into(), ..shown.text() };
    mac.draft(Request::DraftEdit { draft: id, revision: shown.revision, proposal });
    mac.propose(&agent, invoices()).unwrap();
    assert_eq!(names(mac.read(id)), ("Store".into(), some("Store"), some("Store")));
    assert_eq!(names(mac.draft(named(""))), ("Invoices".into(), some("Store"), some("Store")));
}

#[test]
fn a_draft_leaves_what_others_have() {
    let mut mac = Mac::new();
    let home = mac.sw8.home();
    let shop = home.0.join("shop");
    let kept = shop.join(".sw8shop/data/robot/mine");
    fs::create_dir_all(kept.parent().unwrap()).unwrap();
    fs::write(&kept, "mine").unwrap();
    let old = home.0.join("robot-cli");
    fs::create_dir(&old).unwrap();
    for id in ["first", "broken"] {
        fs::write(old.join(id), "word").unwrap();
        fs::write(old.join(format!("{id}.folder")), shop.to_str().unwrap()).unwrap();
    }
    for (name, folder) in [("Shop", "one"), ("shop", "two")] {
        let path = home.0.join(folder);
        mac.sw8.ok(&["project", "create", name, "--path", path.to_str().unwrap()]);
    }
    let id = DraftId::new_v4();
    mac.save(id, "", None);
    let agent = mac.open(id);
    let mut proposal = json!({
        "name": "Shop", "folder": shop.to_str().unwrap(), "summary": "A shop.",
        "agents": [
            {"name": "lead", "owns": "planning", "conversation": "first"},
            {"name": "api", "owns": "api/", "conversation": "broken"},
        ],
    });
    mac.propose(&agent, proposal.clone()).unwrap();
    let revision = mac.read(id).proposal.unwrap().revision;
    mac.call(Request::DraftCreate { draft: id, revision }).unwrap_err();
    let left = fs::read_dir(kept.parent().unwrap()).unwrap().map(|e| e.unwrap().path());
    assert_eq!(
        left.collect::<Vec<_>>(),
        std::slice::from_ref(&kept),
        "only the copy of the failed import goes"
    );
    assert_eq!(fs::read_to_string(&kept).unwrap(), "mine");

    proposal["agents"][1].as_object_mut().unwrap().remove("conversation");
    mac.propose(&agent, proposal).unwrap();
    let revision = mac.read(id).proposal.unwrap().revision;
    let project = mac.draft(Request::DraftCreate { draft: id, revision }).project.unwrap();
    assert_eq!(project.name, "shop-2", "Shop and shop are the names of others");
    assert!(kept.exists() && kept.with_file_name("first").exists());
}
