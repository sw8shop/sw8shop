//! The page that an addon has for this computer, with a fake login and without any project.
//! Its programs are shell scripts, so it runs on macOS only.
#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt};
use sw8_protocol::client::{
    AddonPackage, AddonSetup, ErrorCode, Hello, Project, Reply, Request, SetupAnswer, Tone,
};
use sw8_tests::{Instance, Wire, alive, wait_for};
use uuid::Uuid;

const MANIFEST: &str = r#"
id = "bank"
name = "Bank"
version = "1.0.0"

[setup]
title = "Bank account"
command = ["bin/login"]
"#;

/// The child would hold a login open after the page.
const LOGIN: &str = r#"#!/usr/bin/python3
import json, os, subprocess, sys
home = os.environ['SW8SHOP_HOME']
hello = json.loads(sys.stdin.readline())
child = subprocess.Popen(['/bin/sleep', '600'])
open(home + '/login', 'w').write(json.dumps({**hello, 'pid': os.getpid(), 'child': child.pid, 'cwd': os.getcwd(), 'files': os.listdir('.')}))
def show(**state): print(json.dumps(state), flush=True)
show(text='Not signed in', tone='attention', buttons=[{'id': 'sign_in', 'title': 'Sign in'}])
for line in sys.stdin:
    said = json.loads(line)
    if said.get('button') == 'sign_in':
        show(text='Sign in there', link={'title': 'Open', 'url': 'https://bank.invalid/login'}, input={'id': 'code', 'label': 'Code'}, buttons=[{'id': 'bad', 'title': 'Bad'}])
    elif said.get('input') == 'code' and said['text'] == 'secret-code': show(text='Signed in', tone='ok', choice={'id': 'keep', 'label': 'Keep', 'options': [{'id': '30', 'title': '30 seconds'}, {'id': '60', 'title': '1 minute'}], 'value': '30'})
    elif said.get('choice') == 'keep': show(text='Keeps ' + said['option'], tone='ok')
    elif said.get('button') == 'bad': show(text='secret-address', link={'title': 'x', 'url': 'http://bank.invalid'})
"#;

struct Client(Wire);

impl Client {
    fn new(sw8: &Instance) -> Client {
        let mut wire = Wire::connect(&sw8.home().daemon_socket());
        wire.send(&Hello::default());
        let Reply::Daemon(daemon) = wire.message() else { panic!("no daemon") };
        assert_eq!(daemon.projects, sw8.home().projects());
        Client(wire)
    }

    fn ask(&mut self, request: &Request) -> Reply {
        self.0.send(request);
        self.0.message()
    }

    fn page(&mut self, request: &Request) -> AddonSetup {
        match self.ask(request) {
            Reply::AddonSetup(page) => page,
            other => panic!("{other:?}"),
        }
    }

    fn open(&mut self) -> AddonSetup {
        self.page(&Request::AddonSetupOpen { addon: "bank".into(), local: true })
    }

    fn until(&mut self, session: Uuid, text: &str) -> AddonSetup {
        wait_for(text, || {
            let page = self.page(&Request::AddonSetupRead { session });
            page.state.as_ref().is_some_and(|state| state.text == text).then_some(page)
        })
    }

    fn fails(&mut self, request: &Request) -> ErrorCode {
        match self.ask(request) {
            Reply::Error(e) => e.code,
            other => panic!("{other:?}"),
        }
    }
}

fn button(session: Uuid, id: &str) -> Request {
    Request::AddonSetupSend { session, answer: SetupAnswer::Button { button: id.into() } }
}

#[test]
fn an_addon_has_a_page_for_the_computer_without_a_project() {
    let sw8 = Instance::new();
    let home = sw8.home().0;
    let folder = home.join("bank");
    fs::create_dir_all(folder.join("bin")).unwrap();
    fs::write(folder.join("sw8shop-addon.toml"), MANIFEST).unwrap();
    fs::write(folder.join("bin/login"), LOGIN.replace("os.environ['SW8SHOP_HOME']", &format!("{home:?}")))
        .unwrap();
    fs::set_permissions(folder.join("bin/login"), fs::Permissions::from_mode(0o755)).unwrap();
    sw8.ok(&["project", "ls"]);
    let package: AddonPackage = sw8.json(&["addon", "install", "--yes", folder.to_str().unwrap()]);
    assert_eq!(package.setup.as_deref(), Some("Bank account"));
    assert!(sw8.json::<Vec<Project>>(&["project", "ls"]).is_empty());

    let mut window = Client::new(&sw8);
    let wrong = Request::AddonSetupOpen { addon: "other".into(), local: true };
    assert_eq!(window.fails(&wrong), ErrorCode::NotFound);
    let opened = window.open();
    let (session, release) = (opened.session, opened.release);
    assert_eq!((&opened.addon[..], &opened.title[..], release), ("bank", "Bank account", package.release));
    let page = window.until(session, "Not signed in");
    assert_eq!(page.state.unwrap().tone, Tone::Attention);
    let login: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.join("login")).unwrap()).unwrap();
    assert_eq!((&login["contract"], &login["local"]), (&1.into(), &true.into()));
    assert!(login["cwd"].as_str().unwrap().contains("run/setup/") && login["files"] == serde_json::json!([]));
    let programs = [&login["pid"], &login["child"]].map(|pid| pid.as_u64().unwrap() as u32);
    assert!(programs.iter().all(|pid| alive(*pid)));

    // Another window has the same login, also after the first one lost its connection.
    let mut second = Client::new(&sw8);
    assert_eq!(second.open().session, session);
    drop(window);
    assert_eq!(second.fails(&button(session, "other")), ErrorCode::Conflict);
    second.page(&button(session, "sign_in"));
    let state = second.until(session, "Sign in there").state.unwrap();
    assert_eq!(state.link.unwrap().url, "https://bank.invalid/login");
    let answer = SetupAnswer::Input { input: "code".into(), text: "secret-code".into() };
    assert!(!format!("{answer:?}").contains("secret"));
    second.page(&Request::AddonSetupSend { session, answer });
    second.until(session, "Signed in");
    let pick = |option: &str| {
        let answer = SetupAnswer::Choice { choice: "keep".into(), option: option.into() };
        Request::AddonSetupSend { session, answer }
    };
    assert_eq!(second.fails(&pick("90")), ErrorCode::Conflict);
    second.page(&pick("60"));
    second.until(session, "Keeps 60");

    // Nothing of it stays.
    assert_eq!(second.ask(&Request::AddonSetupClose { session }), Reply::Done);
    assert_eq!(second.fails(&Request::AddonSetupRead { session }), ErrorCode::NotFound);
    wait_for("the end of both programs", || (!programs.iter().any(|pid| alive(*pid))).then_some(()));
    wait_for("the folder is gone", || {
        (fs::read_dir(sw8.home().setups()).unwrap().count() == 0).then_some(())
    });

    // An address that is not https ends the page, and nobody repeats what the addon said.
    let session = second.open().session;
    second.until(session, "Not signed in");
    second.page(&button(session, "sign_in"));
    second.until(session, "Sign in there");
    second.page(&button(session, "bad"));
    let why = wait_for("the end", || second.page(&Request::AddonSetupRead { session }).ended);
    assert!(why.contains("not https") && !why.contains("secret"), "{why}");
    assert_eq!(second.fails(&button(session, "sign_in")), ErrorCode::Conflict);
    let third = second.open().session;
    assert_ne!(third, session);
    second.until(third, "Not signed in");

    let login: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.join("login")).unwrap()).unwrap();
    let child = login["child"].as_u64().unwrap() as u32;
    sw8.ok(&["daemon", "stop"]);
    wait_for("the daemon ended it", || (!alive(child)).then_some(()));
    for log in fs::read_dir(sw8.home().logs()).unwrap() {
        let log = fs::read_to_string(log.unwrap().path()).unwrap();
        assert!(!log.contains("secret") && !log.contains("bank.invalid"), "{log}");
    }
}
