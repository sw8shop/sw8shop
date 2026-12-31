//! The client in its real window, with real daemons, a fake provider and a fake `ssh`.
//! `SW8SHOP_BIN=../target/debug/sw8shop cargo test`. It needs a GUI session.
//! `SW8_FLOW_HOLD=<seconds>` keeps the example's result on the screen, to look at and to measure.
//! `SW8_FLOW_SHOTS=<folder>` saves pictures of the window there.

use objc2::{msg_send, runtime::AnyObject};
use objc2_app_kit::NSWindow;
use objc2_foundation::NSString;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader},
    net::{TcpListener, UdpSocket},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use sw8_client::{Event, View};
use sw8_protocol::{
    Home, Size,
    client::{AttachMode, Hello, Reply, Request},
    frame::{self, Frame},
    local_id,
};
use tao::{dpi::LogicalSize, event_loop::EventLoopProxy, platform::macos::WindowExtMacOS, window::Window};

/// Lets the test start actions, and shows which result each call got.
const PROBE_UI: &str = r#"
function mount(root, { runAction, renderMarkdown, partUrl, reveal, edit, browse, openIn, picture }) {
  Object.assign(window, { runAction, renderMarkdown, partUrl, reveal, edit, browse, openIn, picture });
  window.start = (action) => runAction(action).then(
    (text) => { root.textContent = "ok " + text; },
    (error) => { root.textContent = "error " + error.message; });
  root.textContent = "ready";
  return { open: (path) => { root.textContent = "opens " + path; }, leave: () => window.leaveWith ? { action: "keep", input: root.textContent } : null };
}
"#;
const PROBE_MANIFEST: &str = r#"
id = "probe"
name = "Probe <b>"
version = "0.1.0"
[[actions]]
id = "late"
title = "Late"
command = ["sh", "-c", "sleep 1; echo late; touch ran"]
[[actions]]
id = "later"
title = "Later"
command = ["sh", "-c", "sleep 2; echo later"]
[[actions]]
id = "count"
title = "Count"
command = ["sh", "-c", "echo x >> count; sleep 1"]
[[actions]]
id = "keep"
title = "Keep"
command = ["sh", "-c", "cat > kept"]
[[actions]]
id = "hang"
title = "Hang"
slow = true
command = ["sh", "-c", "sleep 25"]
[[actions]]
id = "part"
title = "A picture of one dot, as a part"
command = ["sh", "-c", "echo '{\"size\":70,\"next\":70}'; echo iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="]
"#;

/// A provider of agents that no part of sw8shop knows. No login and no network.
const ROBOT_MANIFEST: &str = r#"
id = "robot"
name = "Robot"
version = "1.0.0"
[agent]
command = ["./robot"]
plan = true
[[agent.controls]]
id = "sign_in"
title = "Sign in"
setup = true
[[agent.controls]]
id = "terminal"
title = "Sign in there"
[setup]
title = "Robot account"
command = ["./robot", "setup"]
"#;
const ROBOT: &str = r#"#!/usr/bin/env python3
import json, os, sys, uuid
# A setup agent takes input only after a moment, and proposes with the CLI of sw8shop.
PROGRAM = r"""
state() { printf '\033]7501;state=%s\033\\' "$1"; }
sleep "${WAIT:-0}"
printf '{"type":"session","id":"%s"}\n{"type":"signal","id":"login","label":"Login","text":"Needed","tone":"attention"}\n' "$ID" >> "$EVENTS"
state idle
echo "robot: $NAME"
while IFS= read -r line; do
  state working
  echo "robot got <$line>"
  if [ "$line" = block ]; then state blocked; IFS= read -r line; fi
  case "$line" in *propose*) printf '%s' "$PROPOSAL" | "$CLI" draft propose; echo "proposed $?" ;; esac
  # An addon action of its own, as an agent: its question comes to this agent's chat.
  if [ "$line" = lines ]; then seq -f 'line %03g' 1 200; fi
  # A question of the CLI that the window can answer. The answer command ends it.
  case "$line" in question|secret)
    printf '%s\n' "$(cat "$DIR/$line.json")" >> "$EVENTS"
    state blocked
    while [ ! -e "$DIR/answered" ]; do sleep 0.1; done
    rm "$DIR/answered"; answers=$((answers + 1)); echo "robot answered $answers" ;;
  esac
  # A full screen that asks for the wheel, as the fullscreen renderer of Claude Code.
  if [ "$line" = wheel ]; then
    stty -icanon -echo
    printf '\033[?1049h\033[?1000h\033[?1006hwheel here'
    IFS= read -r -d M got
    printf '\033[?1000l\033[?1006l\033[?1049l'
    stty icanon echo
    echo "robot wheel <${got#?}>"
  fi
  state done
done
"""
# Of the computer, so in the folder of its sw8shop. The test makes it.
signed_out = __file__.split("/h/")[0] + "/h/signed-out"
def say(text, tone, **more):
    print(json.dumps({"text": text, "tone": tone, **more}), flush=True)
def account():
    if os.path.exists(signed_out):
        say("Not signed in", "attention", buttons=[{"id": "sign_in", "title": "Sign in"}])
    else:
        say("Signed in", "ok")
def code(text):
    say(text, "busy", link={"title": "Open the sign-in page", "url": "https://robot.example/login?a=1&b=2"},
        input={"id": "code", "label": "Code from the browser"})
if sys.argv[1] == "setup":
    sys.stdin.readline()
    account()
    for line in iter(sys.stdin.readline, ""):
        answer = json.loads(line)
        if answer.get("button") == "sign_in":
            code("Sign in there and bring the code")
        elif answer.get("text") == "right":
            os.remove(signed_out)
            account()
        else:
            code("This code is wrong")
    sys.exit()
ask = json.load(sys.stdin)
if sys.argv[1:] == ["plan", "check"]:
    out = os.path.exists(signed_out)
    sys.exit(print(json.dumps({"problem": "Not signed in" if out else None, "setup": out,
        "models": [{"id": "small", "name": "Small"}, {"id": "big", "name": "Big", "efforts": [{"id": "high", "name": "High"}]}],
        "model": None,
        "efforts": [{"id": "low", "name": "Low"}, {"id": "high", "name": "High"}], "effort": None})))
if sys.argv[1] == "answer":
    if os.path.exists("$DIR/refuse"):
        sys.exit("This question was already answered in the terminal.")
    with open("$DIR/answers", "a") as answers:
        answers.write(json.dumps(ask["answers"], sort_keys=True) + "\n")
    with open(ask["events"], "a") as events:
        events.write(json.dumps({"type": "question_end", "id": ask["question"]}) + "\n")
    open("$DIR/answered", "w").close()
    sys.exit(print("{}"))
if sys.argv[1] == "launch":
    if os.path.exists("$DIR/no-start"):
        sys.exit("robot cannot start now")
    if os.path.exists("$DIR/missing") and ask["used"]:
        with open(ask["events"], "a") as events:
            events.write(json.dumps({"type": "conversation_missing"}) + "\n")
        sys.exit("robot cannot find its conversation")
    session = ask["session"] or str(uuid.uuid4())
    env = {"EVENTS": ask["events"], "ID": session, "NAME": ask["agent"]["name"], "CLI": "$BIN"}
    draft = ask.get("draft")
    if draft:
        with open("$DIR/plans", "a") as plans:
            plans.write(json.dumps({k: ask["agent"].get(k) for k in ["model", "effort"]} | {"session": session, "used": ask["used"]}) + "\n")
        env |= {"WAIT": "2", "PROPOSAL": json.dumps({
            "name": "Invoices <b>", "folder": "invoices", "folders": ["web", "api"],
            "agents": [{"name": "lead", "owns": "everything at once", "options": {"voice": "loud"}},
                       {"name": "web", "owns": "web/", "options": {}}],
            "workflow": "The lead reviews.", "rules": ["Tests pass before a merge"],
            "addons": [{"id": a["id"], "reason": "It may help."} for a in draft["addons"] if a["id"] != "robot"],
            "first_task": "Create and send one invoice", "summary": "Invoices for small shops."})}
    print(json.dumps({"argv": ["/bin/bash", "-c", PROGRAM], "env": env, "session": session}))
else:
    print(json.dumps({"terminal": {"argv": ["/bin/sh", "-c", "echo the official login; read x"]}}))
"#;

/// Questions of the robot's CLI, as an addon writes them into the events file.
const QUESTION: &str = r#"{"type":"question","id":"q1","header":"Run a command?","text":"`cargo test`\nin /repo","parts":[{"id":"decision","options":[{"id":"0","label":"Yes"},{"id":"2","label":"No"}]}]}"#;
const SECRET: &str = r#"{"type":"question","id":"q2","header":"Sign in to the server","link":"https://robot.example/device?code=1","parts":[{"id":"token","text":"Token","secret":true,"other":true},{"id":"keep","text":"Keep it?","options":[{"id":"y","label":"Yes"},{"id":"n","label":"No"}]}]}"#;

/// Says which size it has and what it reads, and shows no input.
const ECHO: &str = r#"stty -echo; printf 'ready \033[1;31mred\033[0m\n\033[6 q'
    while IFS= read -r line; do echo "got <$line> $(stty size)"; done"#;

const MESSAGE: &str = "document.querySelector('.composer-message')";
/// The group of this computer in the sidebar.
const HERE: &str = "#side [data-computer=\"\"]";
/// A right click. `true` from `dispatchEvent`: the WebView may show its own menu.
const RIGHT_CLICK: &str =
    "new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 40, clientY: 40 })";

/// In place of ssh, the first one in the PATH of this test. No network, no settings, no account.
/// Of a link only the first connection logs in, and the others need it. `studio` lacks one thing after the
/// other, until the test sets it up as the user would. `other` is another computer, and every other target
/// leads back to this one.
const SSH: &str = r#"#!/bin/sh
[ "$1" = -G ] && exec /usr/bin/ssh -F /dev/null "$@"
for last; do
  target=$before; before=$last
  case "$last" in ControlPath=*) control=${last#ControlPath=} ;; esac
done
echo "$*" >> "$DIR/ssh-args"
case "$*" in
*ControlMaster=yes*) echo $$ > "$control"; echo $$ >> "$DIR/ssh-pids" ;;
*ControlPath=*) kill -0 "$(cat "$control")" || exit 255 ;;
esac
on() {
  export HOME="$DIR/$1" SW8SHOP_HOME="$DIR/$1/h" PATH=/usr/bin:/bin:/usr/sbin:/sbin
  exec sh -c "$last"
}
case "$target" in
studio)
  [ -e "$DIR/offline" ] && { echo "ssh: connect to host studio port 22: Host is down" >&2; exit 255; }
  [ -e "$DIR/knows-studio" ] || { echo "No ED25519 host key is known for studio and you have requested strict checking.
Host key verification failed." >&2; exit 255; }
  [ -e "$DIR/key-studio" ] || { echo "me@studio: Permission denied (publickey,password)." >&2; exit 255; }
  on c ;;
other) on b ;;
*) on . ;;
esac
"#;

/// In place of `hostname`. Discovery announces only 60 characters of it.
const COMPUTER: &str = "a-hosted-mac-with-a-name-that-is-too-long-for-the-sidebar";

/// In place of the browser.
const OPEN: &str = "#!/bin/sh\necho \"$*\" >> \"$DIR/opened\"\n";

/// The login shell of the user. It notes that the window asked it to start the daemon.
const SHELL: &str = r#"#!/bin/sh
echo "$1" >> "$DIR/shell-args"
exec /bin/sh -c "$2"
"#;

struct Driver {
    app: EventLoopProxy<sw8_app::Event>,
    bin: PathBuf,
}

impl Driver {
    /// `None`: the view is not open.
    fn eval(&self, view: View, script: &str) -> Option<String> {
        let (answer, wait) = mpsc::channel();
        let probe = Event::Probe { view, script: format!("String({script})"), answer };
        assert!(self.app.send_event(probe.into()).is_ok(), "the window is gone");
        let json = match wait.recv_timeout(Duration::from_secs(5)) {
            Ok(answer) => answer?,
            // The page still loads, or the script failed.
            Err(mpsc::RecvTimeoutError::Disconnected) => return Some("(no answer)".into()),
            Err(e) => panic!("{view:?} {script}: {e}"),
        };
        Some(serde_json::from_str(&json).unwrap_or(json))
    }

    #[track_caller]
    fn until(&self, view: View, script: &str, wanted: &str) {
        self.until_in(30, view, script, wanted);
    }

    #[track_caller]
    fn until_in(&self, seconds: u64, view: View, script: &str, wanted: &str) {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        loop {
            let now = self.eval(view, script);
            if now.as_deref() == Some(wanted) {
                return;
            }
            assert!(Instant::now() < deadline, "{view:?} {script}: {now:?}, not {wanted:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn until_closed(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.eval(View::Panel, "1").is_some() {
            assert!(Instant::now() < deadline, "the panel is still open");
            thread::sleep(Duration::from_millis(5));
        }
        self.until(View::Host, "document.getElementById('empty').hidden", "false");
    }

    /// The tab of an addon's page.
    #[track_caller]
    fn page(&self, addon: &str) {
        let tab = format!("[data-page={addon}]");
        self.until(View::Host, &format!("!!document.querySelector('{tab}')"), "true");
        self.click(View::Host, &tab);
    }

    fn click(&self, view: View, selector: &str) {
        self.eval(view, &format!("document.querySelector({selector:?}).click()"));
    }

    /// Opens a group of the sidebar once it is there. All start closed.
    #[track_caller]
    fn unfold(&self, group: &str) {
        let fold = format!("document.querySelector('{group} > .head .fold')");
        self.until_in(30, View::Host, &format!("!!{fold}"), "true");
        self.eval(View::Host, &format!("{fold}.ariaExpanded === 'false' && {fold}.click()"));
        self.until(View::Host, &format!("{fold}.ariaExpanded"), "true");
    }

    /// A tab on the page of a computer.
    #[track_caller]
    fn computer_tab(&self, computer: &str, tab: &str) {
        self.click(View::Host, &format!("{computer} > .head .name"));
        let tab = format!("#sections [data-global={tab}]");
        self.until(View::Host, &format!("!!document.querySelector('{tab}')"), "true");
        self.click(View::Host, &tab);
        self.until(View::Host, &format!("document.querySelector('{tab}').ariaCurrent"), "true");
    }

    /// `+ Start new project` of a computer.
    #[track_caller]
    fn start(&self, computer: &str) {
        self.unfold(computer);
        let start = format!("{computer} .start");
        self.until(View::Host, &format!("!!document.querySelector('{start}')"), "true");
        self.click(View::Host, &start);
        self.until(View::Host, "document.getElementById('computers').hidden", "false");
    }

    #[track_caller]
    fn select(&self, project: &str) {
        self.select_in(HERE, project, &format!("{project} on this computer"));
    }

    #[track_caller]
    fn select_in(&self, list: &str, project: &str, title: &str) {
        self.unfold(list);
        let find = format!("[...document.querySelectorAll('{list} .group .name')]");
        self.eval(View::Host, &format!("{find}.find((b) => b.dataset.project === {project:?}).click()"));
        let now = "[['project', 'where'].map((id) => document.getElementById(id).textContent).join(' '), !!document.querySelector('.loading')]";
        self.until(View::Host, now, &format!("{title},false"));
    }

    #[track_caller]
    fn toggle(&self, addon: &str, on: bool) {
        self.click(View::Host, &format!("[data-addon={addon}] input"));
        // A row that still waits is locked.
        let row = format!("document.querySelector('[data-addon={addon}]')");
        let now = format!("[{row}.querySelector('input').disabled, {row}.querySelector('input').checked]");
        self.until(View::Host, &now, &format!("false,{on}"));
    }

    fn enabled(&self, project: &str) -> Vec<String> {
        self.selections(project).iter().map(|s| s["id"].as_str().unwrap().into()).collect()
    }

    /// What the daemon of this computer says.
    fn selections(&self, project: &str) -> Vec<Value> {
        match json(&self.bin, None, &["addon", "ls", "--project", project]) {
            Value::Array(all) => all,
            other => panic!("{other}"),
        }
    }

    fn selection(&self, project: &str, addon: &str) -> Value {
        self.selections(project).into_iter().find(|s| s["id"] == addon).unwrap()
    }
}

/// `home`: of another computer.
fn json(bin: &Path, home: Option<&Path>, args: &[&str]) -> Value {
    let mut command = Command::new(bin);
    command.arg("--json").args(args);
    if let Some(home) = home {
        command.env("SW8SHOP_HOME", home);
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap_or_default()
}

fn sw8shop(bin: &Path, args: &[&str]) {
    let output = Command::new(bin).args(args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

/// A computer that the user connects by its SSH destination. Its daemon announces itself on the
/// loopback network, and that alone gives no access.
fn over_ssh(d: &Driver, dir: &Path) {
    let home = Home(dir.join("c/h"));
    let there = |args: &[&str]| json(&d.bin, Some(&home.0), args);
    let calls = || std::fs::read_to_string(dir.join("ssh-args")).unwrap_or_default();
    let saved = || std::fs::read_to_string(dir.join("h/machines.json")).unwrap_or_default();
    for folder in ["b/alpha", "c/alpha", "c/new"] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
    }
    // Where ssh finds sw8shop on that computer, and on this one for the way back.
    for computer in ["b", "c", "."] {
        let bin = dir.join(computer).join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(&d.bin, bin.join("sw8shop")).unwrap();
    }
    // Only this computer has the addon `guest`. For `arrived`.
    let guest = dir.join("guest");
    std::fs::create_dir_all(guest.join("ui")).unwrap();
    std::fs::write(guest.join("sw8shop-addon.toml"), PROBE_MANIFEST.replace("\"probe\"", "\"guest\""))
        .unwrap();
    std::fs::write(guest.join("ui/mod.json"), r#"{"title":"Guest"}"#).unwrap();
    std::fs::write(guest.join("ui/main.js"), PROBE_UI).unwrap();
    let (alpha, guest) = (dir.join("b/alpha"), guest.to_str().unwrap().to_owned());
    for args in [
        &["project", "create", "alpha", "--path", alpha.to_str().unwrap()][..],
        &["project", "on", "alpha"],
        &["addon", "install", "--yes", &guest],
        &["addon", "enable", "guest", "--project", "alpha"],
    ] {
        json(&d.bin, Some(&dir.join("b/h")), args);
    }
    // With the HOME of that computer, because its updater installs there.
    let started = Command::new(&d.bin)
        .args(["project", "ls"])
        .env("SW8SHOP_HOME", &home.0)
        .env("HOME", dir.join("c"))
        // A test build counts as an own build, which does not update itself.
        .env("SW8SHOP_TEST_OFFICIAL", "1")
        .env("PATH", format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", dir.join("bin").display()))
        .output()
        .unwrap();
    assert!(started.status.success(), "{started:?}");
    let done = catch_unwind(AssertUnwindSafe(|| {
        std::fs::write(dir.join("c/h/signed-out"), "").unwrap();
        there(&["addon", "install", "--yes", dir.join("robot").to_str().unwrap()]);
        there(&["addon", "install", "--yes", dir.join("probe").to_str().unwrap()]);
        let id = local_id(&home.instance_id()).unwrap();
        let menu = format!("#side [data-computer=\"{id}\"]");
        let row = menu.clone();
        let text = format!("document.querySelector('{row}')?.textContent");
        let says =
            |words: &str| d.until_in(20, View::Host, &format!("!!{text}?.includes({words:?})"), "true");
        let names =
            format!("[...document.querySelectorAll('{menu} .group .name')].map((b) => b.dataset.project)");
        let press = |label: &str| {
            let find = format!(
                "[...document.querySelectorAll('{row} button')].find((b) => b.textContent === {label:?})"
            );
            d.eval(View::Host, &format!("{find}.click()"));
        };
        let answer = "document.getElementById('answer').textContent";
        let connect = |target: &str| {
            d.until_in(20, View::Host, "document.getElementById('target').disabled", "false");
            d.eval(
                View::Host,
                &format!("document.getElementById('target').value = {target:?}, document.getElementById('connect').click()"),
            );
        };

        // It is only discovered.
        d.unfold(&menu);
        says("Connect via SSH…");
        assert_eq!(d.eval(View::Host, &names).unwrap(), "");
        press("Connect via SSH…");
        d.until(View::Host, "document.getElementById('ssh').hidden", "false");
        assert_eq!(d.eval(View::Host, "document.getElementById('target').value").unwrap(), "");
        connect("-oProxyCommand=x");
        d.until(View::Host, &format!("{answer}.includes('is not an ssh target')"), "true");
        assert_eq!(calls(), "", "nothing starts ssh before the user gives a target");

        // Another computer than the chosen one answers there.
        connect("other");
        d.until_in(20, View::Host, "!!document.querySelector('#answer .answer')", "true");
        assert_eq!(saved(), "");

        // The form says what ssh lacks, one thing at a time, and the user sets it up.
        let sentence = "document.querySelector('#answer .guide b')?.textContent";
        connect("studio");
        d.until_in(20, View::Host, sentence, "This computer does not know studio yet.");
        assert_eq!(
            d.eval(View::Host, "document.querySelector('#answer code').textContent").unwrap(),
            "ssh studio"
        );
        d.eval(View::Host, "document.getElementById('target').dispatchEvent(new Event('input'))");
        assert_eq!(d.eval(View::Host, answer).unwrap(), "", "a change takes the guide away");
        std::fs::write(dir.join("knows-studio"), "").unwrap();
        connect("studio");
        d.until_in(
            20,
            View::Host,
            "document.querySelector('#answer .guide pre')?.textContent.includes('Permission denied')",
            "true",
        );
        assert_eq!(saved(), "", "nothing is saved yet");
        std::fs::write(dir.join("key-studio"), "").unwrap();
        connect("studio");
        // Its page opens.
        d.until_in(20, View::Host, "document.getElementById('ssh').hidden", "true");
        d.until(View::Host, "[world?.view, world?.computer].join()", &format!("settings,{id}"));
        assert!(!dir.join(".ssh/authorized_keys").exists());
        let act = |label: &str| {
            let find = format!(
                "[...document.querySelectorAll('#machine button')].find((b) => b.textContent === {label:?} && !b.disabled)"
            );
            d.until_in(20, View::Host, &format!("!!{find}"), "true");
            d.eval(View::Host, &format!("{find}.click()"));
        };

        // A login that an earlier version gave. The user sees it and ends it.
        std::fs::create_dir_all(dir.join(".ssh")).unwrap();
        std::fs::write(dir.join(".ssh/authorized_keys"), format!("ssh-ed25519 AAAA workshop sw8shop:{id}\n"))
            .unwrap();
        d.computer_tab(HERE, "settings");
        d.until_in(20, View::Host, "document.querySelector('#machine dd.logins').textContent.includes('Full ssh access, from an earlier version of sw8shop')", "true");
        act("Remove…");
        act("Remove");
        d.until_in(20, View::Host, "document.querySelector('#machine dd.logins').hidden", "true");
        assert!(!std::fs::read_to_string(dir.join(".ssh/authorized_keys")).unwrap().contains("sw8shop:"));

        // Its projects are beside the local ones, and each change stays with its owner.
        // Its addons and settings, and a sign-in there, before it has any project.
        d.start(&menu);
        signs_in(d, dir, &home.0);

        // A draft on that computer. Files of this computer mean nothing there, so its paths are typed.
        assert!(d.app.send_event(Event::Dropped(vec![dir.join("alpha")]).into()).is_ok());
        d.until(
            View::Host,
            "document.getElementById('error').textContent.includes(\"can't go to a draft on\")",
            "true",
        );
        write(d, "an app there");
        // Its files come from a browser of that computer, over its link.
        d.click(View::Host, "#draft-pick");
        d.until(View::Host, "!!document.querySelector('#pick-browse .at b')", "true");
        let c = serde_json::to_string(&dir.join("c")).unwrap();
        d.eval(View::Host, &format!("browse($('pick-browse'), creation.computer, true, {c})"));
        let new =
            "[...document.querySelectorAll('#pick-browse .folder')].find((b) => b.textContent === 'new')";
        d.until(View::Host, &format!("!!{new}"), "true");
        d.eval(View::Host, &format!("{new}.click()"));
        d.until(
            View::Host,
            "document.querySelector('#pick-browse .at b')?.textContent.endsWith('/c/new')",
            "true",
        );
        d.click(View::Host, "#pick-browse .at button");
        d.click(View::Host, "#pick-done");
        d.until(View::Host, &format!("{TEXT}.value.endsWith('/c/new ')"), "true");
        self::says(d);
        Terminals(d).shows("robot got <an app there");
        assert!(!drafts(&home.0).is_empty() && drafts(&dir.join("h")).is_empty());
        d.start(&menu);
        deletes(d, "New project");
        d.computer_tab(&menu, "addons");
        d.until(View::Host, "document.querySelectorAll('[data-tool]').length", "2");
        d.click(View::Host, "[data-tool=robot] .setup");
        d.until(View::Host, SHEET, "Signed in");
        d.click(View::Host, "#sheet-close");
        assert_eq!(there(&["project", "ls"]).as_array().unwrap().len(), 0);
        there(&["project", "create", "alpha", "--path", dir.join("c/alpha").to_str().unwrap()]);
        there(&["project", "on", "alpha"]);
        d.until_in(20, View::Host, &names, "alpha");
        assert!(saved().contains("studio") && saved().contains(&id.to_string()));
        // What that computer calls itself takes the place of its claim in the network.
        let called = || Some(serde_json::from_str::<Value>(&saved()).ok()?[0]["called"].as_str()?.to_owned());
        let called = called().expect("the name that the computer told after the connect");
        let title = format!("alpha on {called}");
        d.select_in(&menu, "alpha", &title);
        // For the review: two computers, only the other one open.
        let fold = format!("document.querySelector('{HERE} > .head .fold')");
        d.eval(View::Host, &format!("{fold}.click()"));
        d.until(View::Host, &format!("{fold}.ariaExpanded"), "false");
        shot(d, "computers");
        d.unfold(HERE);
        d.click(View::Host, "[data-section=addons]");
        d.toggle("probe", true);
        assert_eq!(there(&["addon", "ls", "--project", "alpha"])[0]["id"], "probe");
        assert!(d.enabled("alpha").is_empty());

        // A copied folder brings only the name of an addon. Its user installs the package there.
        copy(&dir.join("b/alpha"), &dir.join("c/moved"));
        there(&["project", "open", dir.join("c/moved").to_str().unwrap()]);
        let lacks = || there(&["addon", "ls", "--project", "moved"])[0]["missing"] == true;
        d.until_in(20, View::Host, &format!("{names}.includes('moved')"), "true");
        d.select_in(&menu, "moved", &format!("moved on {called}"));
        told(d, "guest");
        let command = "document.querySelector('[data-addon=guest] .there code')?.textContent";
        d.until(View::Host, command, "sw8shop addon install ./FOLDER");
        let offered = d.eval(View::Host, "!!document.querySelector('[data-addon=guest] .install')");
        assert_eq!(offered.unwrap(), "false", "only its own user installs there");
        assert!(lacks());
        there(&["addon", "install", "--yes", dir.join("guest").to_str().unwrap()]);
        d.until_in(20, View::Host, READY, "false");
        assert!(!lacks());
        d.select_in(&menu, "alpha", &title);
        d.click(View::Host, "[data-section=addons]");

        // Its addon page opens on a click, and its action runs there.
        d.page("probe");
        let root = "document.getElementById('root')?.textContent";
        d.until(View::Panel, root, "ready");
        assert_eq!(
            d.eval(View::Panel, &format!("document.body.dispatchEvent({RIGHT_CLICK})")).unwrap(),
            "false"
        );
        d.eval(View::Panel, "start('count')");
        d.until(View::Panel, root, "ok ");
        assert!(dir.join("c/alpha/count").exists() && !dir.join("alpha/count").exists());

        // A terminal there: keys, the composer, and the same screen after the connection broke.
        there(&["terminal", "start", "--project", "alpha", "--", "/bin/sh", "-c", ECHO]);
        d.click(View::Host, "[data-section=agents]");
        let t = Terminals(d);
        t.state("sh", "Running");
        t.open("sh");
        t.shows("ready");
        t.write("over ssh");
        d.click(View::Host, ".composer-send");
        t.shows("got <over ssh>");
        t.write("a draft there");
        std::fs::write(dir.join("offline"), "").unwrap();
        for pid in std::fs::read_to_string(dir.join("ssh-pids")).unwrap().lines() {
            // This test started them.
            let _ = Command::new("kill").arg(pid).stderr(Stdio::null()).status();
        }
        d.until_in(20, View::Host, &format!("{MESSAGE}.readOnly"), "true");
        let clicked = Instant::now();
        d.select("beta");
        assert!(clicked.elapsed() < Duration::from_secs(1), "local projects waited: {:?}", clicked.elapsed());
        std::fs::remove_file(dir.join("offline")).unwrap();
        d.click(View::Host, "#refresh");
        d.select_in(&menu, "alpha", &title);
        d.until_in(45, View::Host, &format!("{MESSAGE}.readOnly"), "false");
        t.shows("got <over ssh>");
        assert_eq!(t.count("got <over ssh>"), 1, "nothing is sent twice");
        d.until(View::Host, &format!("{MESSAGE}.value"), "a draft there");

        // Off ends what runs there, after a question.
        d.click(View::Host, "[data-section=settings]");
        power(d, false);
        assert_eq!(there(&["project", "ls"])[0]["state"], "off");
        assert_eq!(there(&["terminal", "ls"]).as_array().unwrap().len(), 0);
        power(d, true);
        assert_eq!(json(&d.bin, None, &["project", "ls"])[0]["state"], "on");

        // An ordinary folder there is no project, and nothing is written in it.
        let new = dir.join("c/new");
        std::fs::write(new.join("AGENTS.md"), "mine").unwrap();
        // Opening has a view of its own, without the composer of a new project.
        d.unfold(&menu);
        d.click(View::Host, &format!("{menu} .open-project"));
        let opening =
            "!document.getElementById('opening').hidden && document.getElementById('computers').hidden";
        d.until(View::Host, opening, "true");
        d.until(View::Host, "!!document.querySelector('#open-browse .at b')", "true");
        let path = serde_json::to_string(&new).unwrap();
        let submit = format!(
            "(f => {{ f.elements.path.value = {path}; f.requestSubmit(); }})(document.getElementById('open-form'))"
        );
        d.eval(View::Host, &submit);
        d.until(
            View::Host,
            "document.getElementById('error').textContent.includes('has no sw8shop project. Make one there with')",
            "true",
        );
        assert_eq!(std::fs::read_dir(&new).unwrap().count(), 1);
        assert_eq!(std::fs::read_to_string(new.join("AGENTS.md")).unwrap(), "mine");

        // Forget ends the connection, and the pairing on both computers.
        d.computer_tab(&menu, "settings");
        d.until(View::Host, "document.getElementById('machine-link').textContent", "Connected");
        let clicked = Instant::now();
        updates(d, dir);
        println!("updates: {:.1} s", clicked.elapsed().as_secs_f32());
        act("Forget…");
        act("Keep");
        assert!(saved().contains("studio"));
        act("Forget…");
        act("Forget");
        d.until(View::Host, &names, "");
        assert!(!saved().contains("studio"));
        assert_eq!(there(&["project", "ls"]).as_array().unwrap().len(), 2);
        d.select("alpha");
    }));
    for home in ["b/h", "c/h"] {
        json(&d.bin, Some(&dir.join(home)), &["daemon", "stop"]);
    }
    if let Err(panic) = done {
        std::panic::resume_unwind(panic);
    }
}

/// The settings of the selected project are open.
fn power(d: &Driver, on: bool) {
    d.until(View::Host, "document.getElementById('power').hidden", "false");
    d.click(View::Host, "#power");
    if !on {
        d.click(View::Host, "#power-off");
    }
    let label = if on { "Turn off" } else { "Turn on" };
    d.until(
        View::Host,
        "[...['textContent', 'disabled'].map((p) => document.getElementById('power')[p])]",
        &format!("{label},false"),
    );
}

/// The dialog for a folder is the one of macOS, so the test sends what comes out of it.
fn open_project(d: &Driver, folder: &Path) {
    let open = sw8_client::Command::ProjectOpen { computer: None, path: folder.into() };
    assert!(d.app.send_event(Event::Host(open).into()).is_ok());
}

const SHEET: &str = "document.getElementById('sheet-text').textContent";

/// The open page of the fake provider: the browser step, a wrong code and the right one.
fn brings_code(d: &Driver, dir: &Path) {
    let opens = || std::fs::read_to_string(dir.join("opened")).unwrap_or_default();
    let opened = opens().lines().count();
    let answer = |text: &str| {
        d.until(View::Host, "document.getElementById('sheet-input').disabled", "false");
        d.eval(View::Host, &format!("document.getElementById('sheet-input').value = {text:?}"));
        let masked = "document.getElementById('sheet-input').type";
        assert_eq!(d.eval(View::Host, masked).unwrap(), "password");
        d.click(View::Host, "#sheet-send");
        assert_eq!(d.eval(View::Host, "document.getElementById('sheet-input').value").unwrap(), "");
    };
    d.until(View::Host, "document.querySelector('[data-answer=sign_in]')?.disabled", "false");
    d.click(View::Host, "[data-answer=sign_in]");
    d.until(
        View::Host,
        "document.querySelector('#sheet-link:not([hidden]) b')?.textContent",
        "robot.example",
    );
    assert_eq!(opens().lines().count(), opened, "only a click opens the browser");
    let private = "document.getElementById('sheet').outerHTML.includes('login?a=1')";
    assert_eq!(d.eval(View::Host, private).unwrap(), "false", "a picture of it shows only the host");
    d.until(View::Host, "document.getElementById('sheet-open').disabled", "false");
    d.click(View::Host, "#sheet-open");
    answer("wrong");
    d.until(View::Host, SHEET, "This code is wrong");
    answer("right");
    d.until(View::Host, SHEET, "Signed in");
    assert_eq!(opens().lines().count(), opened + 1);
    let last = opens();
    assert_eq!(last.lines().last(), Some("https://robot.example/login?a=1&b=2"));
}

/// The page of the fake provider, from the message field of a new project and back to it. `home`: of
/// the chosen computer, where nobody is signed in.
fn signs_in(d: &Driver, dir: &Path, home: &Path) {
    let plans = turns(dir).len();
    let open = "document.getElementById('sheet').open";
    d.until(View::Host, "!!document.querySelector('#no-provider:not([hidden]) .setup')", "true");
    write(d, "my first app");

    // Opening it changes nothing, and a cancel neither.
    d.click(View::Host, "#no-provider .setup");
    d.until(View::Host, SHEET, "Not signed in");
    d.click(View::Host, "#sheet-close");
    d.until(View::Host, open, "false");
    assert!(home.join("signed-out").exists());

    d.until(View::Host, "!!document.querySelector('#no-provider:not([hidden]) .setup')", "true");
    d.click(View::Host, "#no-provider .setup");
    brings_code(d, dir);

    // Back at the same text and computer. Only the user sends it.
    d.click(View::Host, "#sheet-close");
    d.until(View::Host, open, "false");
    d.until(View::Host, "document.getElementById('no-provider').hidden", "true");
    d.until(View::Host, "document.getElementById('draft-send').disabled", "false");
    assert_eq!(d.eval(View::Host, &format!("{TEXT}.value")).unwrap(), "my first app");
    assert_eq!(turns(dir).len(), plans, "nothing was sent");
    // Emptied before its first message, the draft is gone.
    write(d, "");
}

const TEXT: &str = "document.getElementById('draft-text')";

/// Typed into a new draft just before its window closes.
const IDEA: &str = "an idea, typed at the last moment";

/// Into the message field of the open draft, as the user types.
fn write(d: &Driver, text: &str) {
    d.until(View::Host, &format!("!!{TEXT} && !{TEXT}.readOnly && !{TEXT}.disabled"), "true");
    d.eval(View::Host, &format!("({TEXT}.value = {text:?}, {TEXT}.dispatchEvent(new Event('input')))"));
}

/// The field starts blank, and the system suggests nothing in it. An older WebKit has no
/// `writingSuggestions` yet, so only its attribute says it there.
#[track_caller]
fn quiet(d: &Driver, field: &str) {
    let script = format!(
        "((f) => [f.value, f.placeholder, f.autocomplete, f.getAttribute('autocorrect'), f.spellcheck, f.getAttribute('writingsuggestions'), 'writingSuggestions' in f ? f.writingSuggestions : false].join('|'))({field})"
    );
    assert_eq!(d.eval(View::Host, &script).unwrap(), "||off|off|false|false|false");
}

/// The first message of a draft.
fn says(d: &Driver) {
    d.until_in(30, View::Host, "document.getElementById('draft-send').disabled", "false");
    d.click(View::Host, "#draft-send");
}

/// The starts of setup agents, one line each.
fn turns(dir: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(dir.join("plans")).unwrap_or_default();
    text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

/// A command as the page sends it. For what a native dialog or a drop gives.
fn host(d: &Driver, command: sw8_client::Command) {
    assert!(d.app.send_event(Event::Host(command).into()).is_ok());
}

/// The page as WebKit draws it, without the title bar, in `SW8_FLOW_SHOTS`.
/// WebKit's own picture, because a picture of the screen needs a permission of macOS.
fn shot(d: &Driver, name: &str) {
    let Ok(folder) = std::env::var("SW8_FLOW_SHOTS") else { return };
    let file = Path::new(&folder).join(format!("{name}.tiff"));
    let _ = std::fs::remove_file(&file);
    let path = file.to_str().unwrap().to_owned();
    let take = move |window: &Window| {
        let path = NSString::from_str(&path);
        let done = block2::RcBlock::new(move |image: *mut AnyObject, _error: *mut AnyObject| {
            // SAFETY: WebKit gives an NSImage or nil, on the main thread.
            unsafe {
                let data: *mut AnyObject = msg_send![image, TIFFRepresentation];
                let _: bool = msg_send![data, writeToFile: &*path, atomically: true];
            }
        });
        // SAFETY: tao runs this on the main thread, and its window is alive. The first child is the host page.
        unsafe {
            let window: &NSWindow = &*window.ns_window().cast();
            let content: *mut AnyObject = msg_send![window, contentView];
            let views: *mut AnyObject = msg_send![content, subviews];
            let host: *mut AnyObject = msg_send![views, firstObject];
            let all: *const AnyObject = std::ptr::null();
            let _: () = msg_send![host, takeSnapshotWithConfiguration: all, completionHandler: &*done];
        }
    };
    assert!(d.app.send_event(sw8_app::Event::WithWindow(Box::new(take))).is_ok());
    let start = Instant::now();
    while !file.exists() {
        assert!(start.elapsed() < Duration::from_secs(10), "no picture of {name}");
        thread::sleep(Duration::from_millis(100));
    }
}

/// If the view of a panel stands in the window, and if the page of the window has the keys. A panel lies
/// above that page.
fn panel_stands(d: &Driver) -> (bool, bool) {
    let (answer, wait) = mpsc::channel();
    let look = move |window: &Window| {
        // SAFETY: tao runs this on the main thread, and its window is alive. The first child is the host
        // page, and the last one the newest panel.
        let found = unsafe {
            let window: &NSWindow = &*window.ns_window().cast();
            let content: *mut AnyObject = msg_send![window, contentView];
            let views: *mut AnyObject = msg_send![content, subviews];
            let host: *mut AnyObject = msg_send![views, firstObject];
            let panel: *mut AnyObject = msg_send![views, lastObject];
            let hidden: bool = msg_send![panel, isHidden];
            let first: *mut AnyObject = msg_send![window, firstResponder];
            (panel != host && !hidden, first == host)
        };
        let _ = answer.send(found);
    };
    assert!(d.app.send_event(sw8_app::Event::WithWindow(Box::new(look))).is_ok());
    wait.recv_timeout(Duration::from_secs(5)).unwrap()
}

#[track_caller]
fn until_panel(d: &Driver, stands: bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while panel_stands(d).0 != stands {
        assert!(Instant::now() < deadline, "the panel stands: {}", !stands);
        thread::sleep(Duration::from_millis(5));
    }
}

/// The row of a draft in the sidebar, by its title. Its group opens first.
fn row(title: &str) -> String {
    format!(
        "(document.querySelectorAll('#side .drafts > .head .fold[aria-expanded=false]').forEach((b) => b.click()), [...document.querySelectorAll('#side [data-draft]')].find((r) => r.textContent.includes({title:?})))"
    )
}

/// Deletes a draft from the list. The user confirms it.
fn deletes(d: &Driver, title: &str) {
    d.until(View::Host, &format!("!!{}", row(title)), "true");
    d.eval(View::Host, &format!("{}.dispatchEvent({RIGHT_CLICK})", row(title)));
    d.eval(
        View::Host,
        "[...document.querySelectorAll('#side-menu button')].find((b) => b.textContent === 'Delete draft…').click()",
    );
    d.eval(View::Host, &format!("{}.querySelector('.delete-yes').click()", row(title)));
    d.until_in(20, View::Host, &format!("!!{}", row(title)), "false");
}

/// The drafts that the daemon of a home lists, as the window asks for them.
fn listed(home: &Path) -> Value {
    let mut socket = UnixStream::connect(Home(home.into()).daemon_socket()).unwrap();
    let mut ask = |request: Frame| {
        frame::write(&mut socket, &request).unwrap();
        frame::read(&mut socket).unwrap().unwrap().parse::<Reply>().unwrap()
    };
    ask(Frame::json(&Hello::default()));
    match ask(Frame::json(&Request::Drafts)) {
        Reply::Drafts(drafts) => serde_json::to_value(drafts).unwrap(),
        other => panic!("{other:?}"),
    }
}

/// The files of the drafts of a computer, by its home.
fn drafts(home: &Path) -> String {
    let files = std::fs::read_dir(home.join("drafts")).into_iter().flatten().map(|f| f.unwrap().path());
    files
        .filter(|f| f.extension().is_some_and(|e| e == "json"))
        .map(|f| std::fs::read_to_string(f).unwrap())
        .collect()
}

/// Until the daemon of `home` has saved `text` in a draft.
fn saved(home: &Path, text: &str) {
    let start = Instant::now();
    while !drafts(home).contains(text) {
        assert!(start.elapsed() < Duration::from_secs(20), "not saved: {text}");
        thread::sleep(Duration::from_millis(100));
    }
}

const PROPOSAL: &str = "document.getElementById('proposal')";

/// `script`: true at the end. Otherwise the test shows what the page says.
#[track_caller]
fn setup_until(d: &Driver, script: &str) {
    let done = catch_unwind(AssertUnwindSafe(|| d.until_in(30, View::Host, script, "true")));
    let shown = "document.getElementById('new').innerText + document.getElementById('error').textContent";
    assert!(done.is_ok(), "{}", d.eval(View::Host, shown).unwrap());
}

#[track_caller]
fn proposes(d: &Driver, text: &str) {
    setup_until(
        d,
        &format!("{PROPOSAL}.textContent.includes({text:?}) && !document.getElementById('approve').disabled"),
    );
}

const CREATED: &str =
    "document.querySelector('#side .name[aria-current=true]')?.textContent === 'Invoices <b>'";

/// The agents and terminals of the selected project, as the user sees them.
struct Terminals<'a>(&'a Driver);

const SCREEN: &str = "document.getElementById('screen').textContent";

impl Terminals<'_> {
    #[track_caller]
    fn shows(&self, text: &str) {
        self.0.until(View::Host, &format!("{SCREEN}.includes({text:?})"), "true");
    }
    fn count(&self, text: &str) -> usize {
        let count = format!("{SCREEN}.split({text:?}).length - 1");
        self.0.eval(View::Host, &count).unwrap().parse().unwrap()
    }
    fn tab(name: &str) -> String {
        format!("#side [data-tab][title^=\"{name},\"]")
    }
    fn open(&self, name: &str) {
        self.0.click(View::Host, &Self::tab(name));
    }
    #[track_caller]
    fn state(&self, name: &str, wanted: &str) {
        let title = format!("document.querySelector({:?})?.title", Self::tab(name));
        self.0.until(View::Host, &title, &format!("{name}, {wanted}"));
    }
    #[track_caller]
    fn write(&self, text: &str) {
        self.0.until(View::Host, &format!("{MESSAGE}.readOnly || {MESSAGE}.hidden"), "false");
        self.0.eval(
            View::Host,
            &format!("({MESSAGE}.value = {text:?}, {MESSAGE}.dispatchEvent(new Event('input')))"),
        );
    }
    #[track_caller]
    fn direct(&self, on: bool) {
        if on {
            self.0.until(View::Host, &format!("{MESSAGE}.readOnly"), "false");
            self.0.click(View::Host, "#screen");
        } else {
            let event = "new KeyboardEvent('keydown', { key: 'j', metaKey: true })";
            self.0.eval(View::Host, &format!("document.dispatchEvent({event})"));
        }
        self.0.until(View::Host, "document.getElementById('raw').disabled", &(!on).to_string());
    }
    fn key(&self, key: &str, code: &str) {
        let event =
            format!("new KeyboardEvent('keydown', {{ key: {key:?}, code: {code:?}, cancelable: true }})");
        self.0.eval(View::Host, &format!("document.getElementById('raw').dispatchEvent({event})"));
    }
}

/// A project with an agent and a shell, opened and used in the window.
fn terminals(d: &Driver, dir: &Path) {
    let t = Terminals(d);
    let cli = |args: &[&str]| json(&d.bin, None, args);
    let start = |script: &str, shell: &str| {
        let new = cli(&["terminal", "start", "--project", "work", "--", shell, "-c", script]);
        new["id"].as_str().unwrap().to_owned()
    };
    let send = || d.click(View::Host, ".composer-send");
    let over = "document.querySelector('.composer-notice:not([hidden])')?.textContent";

    std::fs::create_dir_all(dir.join("work")).unwrap();
    d.start(HERE);
    d.until(View::Host, "document.getElementById('no-provider').hidden", "false");
    cli(&["addon", "install", "--yes", dir.join("robot").to_str().unwrap()]);
    open_project(d, &dir.join("nowhere"));
    d.until(View::Host, "document.getElementById('error').hidden", "false");
    cli(&["project", "create", "work", "--path", dir.join("work").to_str().unwrap()]);
    cli(&["project", "on", "work"]);
    open_project(d, &dir.join("work"));
    d.until(View::Host, "document.querySelector('#side .name[aria-current=true]')?.textContent", "work");

    // The window adds an agent as 'sw8shop agent add' does, with what the project's addons run.
    d.click(View::Host, "[data-section=agents]");
    d.until(
        View::Host,
        "[document.querySelector('#blank p').textContent, document.querySelector('#blank button').hidden]",
        "No agents yet.,true",
    );
    let work = format!("{HERE} .group[data-project=work]");
    d.unfold(&work);
    let answer = "[document.querySelector('#create .answer').textContent, document.querySelector('#create .strong').disabled]";
    d.click(View::Host, &format!("{work} > .add-agent"));
    d.until(View::Host, answer, "No enabled addon of this project runs agents.,true");
    d.click(View::Host, "#create [data-cancel]");
    d.click(View::Host, "[data-section=addons]");
    d.toggle("robot", true);
    d.click(View::Host, &format!("{work} > .add-agent"));
    d.until(View::Host, "document.querySelector('#create').elements.provider.value", "robot");
    assert_eq!(d.eval(View::Host, "document.activeElement.name").unwrap(), "name");
    // Model and effort are the choices of its addon, after the CLI's own default.
    d.until(View::Host, "document.querySelector('#create').elements.model.options.length", "3");
    let fill = "Object.entries({ name: 'amy', model: 'big' }) \
        .forEach(([k, v]) => document.querySelector('#create').elements[k].value = v)";
    d.eval(View::Host, fill);
    // The efforts are those of the chosen model.
    let model = "document.querySelector('#create').elements.model";
    d.eval(View::Host, &format!("{model}.dispatchEvent(new Event('change', {{ bubbles: true }}))"));
    d.until(View::Host, "document.querySelector('#create').elements.effort.options.length", "2");
    d.click(View::Host, "#create .strong");
    let done = "[document.getElementById('create').hidden, document.querySelector('#create .answer').textContent].join('|')";
    d.until(View::Host, done, "true|");
    t.state("amy", "Idle");
    // It opens at once, and its message box starts blank, without suggestions.
    t.shows("robot: amy");
    quiet(d, MESSAGE);
    let agent = || cli(&["agent", "ls"])[0].clone();
    assert_eq!((agent()["state"].as_str(), agent()["provider"].as_str()), (Some("running"), Some("robot")));
    assert_eq!((&agent()["model"], &agent()["effort"]), (&serde_json::json!("big"), &Value::Null));

    // What its addon says and offers, in its own words. Its sign-in is the same page as without a
    // project. The agent goes on, and the draft stays.
    d.until(View::Host, "document.getElementById('signals').textContent", "Login: Needed");
    let press = |title: &str| {
        let all = "[...document.querySelectorAll('#controls button, #more-menu button')]";
        d.eval(View::Host, &format!("{all}.find((b) => b.textContent === {title:?}).click()"));
    };
    let running = agent()["terminal"].clone();
    std::fs::write(dir.join("h/signed-out"), "").unwrap();
    t.write("a draft for later");
    press("Sign in");
    brings_code(d, dir);
    d.click(View::Host, "#sheet-close");
    d.until(View::Host, "document.getElementById('sheet').open", "false");
    assert_eq!(d.eval(View::Host, &format!("{MESSAGE}.value")).unwrap(), "a draft for later");
    assert_eq!((t.count("robot got"), &agent()["terminal"]), (0, &running));
    assert_eq!(cli(&["terminal", "ls"]).as_array().unwrap().len(), 1, "no terminal for the sign-in");

    // A control without a page opens a terminal of its own.
    press("Sign in there");
    t.shows("the official login");
    let all = cli(&["terminal", "ls"]);
    let login = all.as_array().unwrap().iter().find(|t| t["id"] != running).unwrap();
    cli(&["terminal", "kill", login["id"].as_str().unwrap()]);
    t.open("amy");
    t.shows("robot: amy");
    d.until(View::Host, &format!("{MESSAGE}.value"), "a draft for later");

    // A question of the agent shows in its row and in the project menu. Keys answer it.
    t.write("block");
    send();
    t.state("amy", "Needs you");
    d.until(View::Host, "document.querySelector('#side .group[data-project=work] .count')?.textContent", "1");
    if let Ok(seconds) = std::env::var("SW8_FLOW_HOLD") {
        println!("pid {} shows the agent", std::process::id());
        thread::sleep(Duration::from_secs(seconds.parse().unwrap()));
    }
    t.direct(true);
    t.key("Enter", "Enter");
    t.direct(false);
    t.state("amy", "Done");

    // A question of its CLI is answered above its message box. It takes no keys, and the addon can
    // refuse an answer.
    std::fs::write(dir.join("question.json"), QUESTION).unwrap();
    std::fs::write(dir.join("secret.json"), SECRET).unwrap();
    std::fs::write(dir.join("refuse"), "").unwrap();
    let card = "document.querySelector('#asking .cli-question')";
    let yes =
        format!("[...{card}.querySelectorAll('.ends button')].find((b) => b.textContent === 'Yes').click()");
    t.write("question");
    send();
    d.until_in(30, View::Host, &format!("{card}?.querySelector('.title').textContent"), "Run a command?");
    t.state("amy", "Needs you");
    let second = format!("document.querySelector({:?} + ' .second')?.textContent", Terminals::tab("amy"));
    d.until(View::Host, &second, "Run a command?");
    assert_eq!(d.eval(View::Host, &format!("{card}.contains(document.activeElement)")).unwrap(), "false");
    d.eval(View::Host, &yes);
    let refused =
        format!("{card}.querySelector('.answer').textContent.includes('already answered in the terminal')");
    d.until(View::Host, &refused, "true");
    shot(d, "cli-refused");
    std::fs::remove_file(dir.join("refuse")).unwrap();
    d.eval(View::Host, &yes);
    t.shows("robot answered 1");
    d.until(View::Host, &format!("!!{card}"), "false");
    // Every part needs its answer. A secret is masked, goes with Enter, and stays nowhere.
    t.write("secret");
    send();
    d.until_in(
        30,
        View::Host,
        &format!("{card}?.querySelector('.title').textContent"),
        "Sign in to the server",
    );
    assert_eq!(
        d.eval(View::Host, &format!("{card}.querySelector('.link').textContent")).unwrap(),
        "Open robot.example"
    );
    let token = format!("{card}.querySelector('input[type=password]')");
    let ready = format!("!{card}.querySelector('.send').disabled");
    d.eval(View::Host, &format!("{card}.querySelector('input[type=radio][value=y]').click()"));
    assert_eq!(d.eval(View::Host, &ready).unwrap(), "false");
    d.eval(
        View::Host,
        &format!("({token}.value = 'dummy-token', {token}.dispatchEvent(new Event('input')))"),
    );
    assert_eq!(d.eval(View::Host, &ready).unwrap(), "true");
    shot(d, "cli-secret");
    d.eval(View::Host, &format!("{token}.dispatchEvent(new KeyboardEvent('keydown', {{ key: 'Enter' }}))"));
    assert_eq!(
        d.eval(View::Host, &format!("{card}?.querySelector('input[type=password]')?.value ?? ''")).unwrap(),
        ""
    );
    t.shows("robot answered 2");
    let answers = std::fs::read_to_string(dir.join("answers")).unwrap();
    assert_eq!(
        answers,
        "{\"decision\": {\"option\": \"0\"}}\n{\"keep\": {\"option\": \"y\"}, \"token\": {\"text\": \"dummy-token\"}}\n"
    );

    // An addon update restarts no agent. The user restarts it onto the new release, in its conversation.
    let session = agent()["native_session"].clone();
    let manifest = dir.join("robot/sw8shop-addon.toml");
    std::fs::write(&manifest, ROBOT_MANIFEST.replace("1.0.0", "1.1.0")).unwrap();
    cli(&["addon", "install", "--yes", dir.join("robot").to_str().unwrap()]);
    std::fs::write(&manifest, ROBOT_MANIFEST).unwrap();
    let next = "document.getElementById('signals').textContent.includes('robot 1.1.0 at its next start')";
    d.until(View::Host, next, "true");
    press("Restart");
    d.until(View::Host, next, "false");
    t.state("amy", "Idle");
    assert_eq!((&agent()["next_version"], &agent()["native_session"]), (&Value::Null, &session));

    // An agent runs while its project is on. A start that fails says why, and Try again opens the
    // same conversation.
    power(d, false);
    t.state("amy", "Stopped");
    assert_eq!(cli(&["terminal", "ls"]).as_array().unwrap().len(), 0);
    std::fs::write(dir.join("no-start"), "").unwrap();
    power(d, true);
    d.until_in(
        30,
        View::Host,
        "document.querySelector('#over span').textContent.includes('robot cannot start now')",
        "true",
    );
    d.until(View::Host, &format!("{second}.includes('robot cannot start now')"), "true");
    std::fs::remove_file(dir.join("no-start")).unwrap();
    d.click(View::Host, "#start");
    t.state("amy", "Idle");
    assert_eq!(agent()["native_session"], session);
    // The new launch asks with the same question id again, and the user can answer it.
    t.write("question");
    send();
    d.until_in(30, View::Host, &format!("{card}?.querySelector('.title').textContent"), "Run a command?");
    d.eval(View::Host, &yes);
    t.shows("robot answered 1");
    d.until(View::Host, &format!("!!{card}"), "false");

    // A conversation that its CLI cannot find starts again only new, and only by the user's click.
    power(d, false);
    t.state("amy", "Stopped");
    std::fs::write(dir.join("missing"), "").unwrap();
    power(d, true);
    d.until_in(
        30,
        View::Host,
        "document.querySelector('#over span').textContent.includes('robot cannot find its conversation')",
        "true",
    );
    let shown = "['start', 'start-new'].map((id) => document.getElementById(id).hidden).join()";
    assert_eq!(d.eval(View::Host, shown).unwrap(), "false,false");
    assert_eq!(agent()["native_session"], session);
    d.click(View::Host, "#start-new");
    t.state("amy", "Idle");
    let new = agent()["native_session"].clone();
    assert_ne!(new, session);
    let session = new;
    std::fs::remove_file(dir.join("missing")).unwrap();

    // The shell.
    let first = start(ECHO, "/bin/sh");
    t.state("sh", "Running");
    let clicked = Instant::now();
    t.open("sh");
    t.shows("ready red");
    println!("tab to screen: {} ms", clicked.elapsed().as_millis());
    let red =
        "[...document.querySelectorAll('#screen span')].find((s) => s.textContent.trim() === 'red').style";
    d.until(View::Host, &format!("{red}.fontWeight + ' ' + !!{red}.color"), "700 true");
    let cursor = "(() => { const [c, row] = ['#cursor.bar', '#screen > div'].map((s) => \
                  document.querySelector(s)?.getBoundingClientRect()); \
                  return !!c && c.height === row.height && c.width > 5 && c.width < 12; })()";
    d.until(View::Host, cursor, "true");
    let terminal = |id: &str| {
        cli(&["terminal", "ls"]).as_array().unwrap().iter().find(|t| t["id"] == id).unwrap().clone()
    };
    assert_eq!(terminal(&first)["controlled"], true);

    // The composer sends once, then it is empty. The program has the size of the view.
    t.write("hello from the composer");
    send();
    t.shows("got <hello from the composer>");
    d.until(View::Host, &format!("{MESSAGE}.value"), "");
    let size = &terminal(&first)["size"];
    t.shows(&format!("<hello from the composer> {} {}", size["rows"], size["cols"]));
    assert_eq!(t.count("got <"), 1);

    // Direct keys go to the program and not into the draft.
    t.write("a draft");
    t.key("x", "KeyX");
    t.direct(true);
    for (k, code) in [("o", "KeyO"), ("ğ", "KeyG"), ("Enter", "Enter")] {
        t.key(k, code);
    }
    t.shows("got <oğ>");
    t.direct(false);
    d.until(View::Host, &format!("{MESSAGE}.value"), "a draft");

    // This shell shows no input, like a question for a password. Nothing of it gets into the page.
    t.direct(true);
    for k in ["p", "a", "s", "s"] {
        t.key(k, "KeyP");
    }
    thread::sleep(Duration::from_millis(300));
    t.direct(false);
    assert_eq!(d.eval(View::Host, &format!("{MESSAGE}.value")).unwrap(), "a draft");
    let page = "document.body.innerText + [...document.querySelectorAll('textarea')].map((t) => t.value)";
    assert_eq!(d.eval(View::Host, &format!("({page}).includes('pass')")).unwrap(), "false");
    t.direct(true);
    t.key("Enter", "Enter");
    t.shows("got <pass>");
    t.direct(false);

    // A line that the terminal shows is in the composer too. Send adds only the Enter to it.
    let echo =
        start(r#"while printf 'name? ' && IFS= read -r line; do echo "got <$line>"; done"#, "/bin/bash");
    t.state("bash", "Running");
    t.open("bash");
    t.shows("name?");
    t.direct(true);
    t.key("a", "KeyA");
    t.key("b", "KeyB");
    d.until(View::Host, &format!("{MESSAGE}.value"), "ab");
    t.shows("name? ab");
    d.until(View::Host, "document.querySelector('.composer-send').disabled", "false");
    send();
    t.shows("got <ab>");
    d.until(View::Host, &format!("{MESSAGE}.value"), "");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(t.count("ab"), 2, "typed and answered once");

    // Direct mode ends with the change of the tab, so a late key reaches neither of them.
    t.open("sh");
    d.until(View::Host, "document.getElementById('raw').disabled", "true");
    t.key("z", "KeyZ");
    t.key("Enter", "Enter");
    d.until(View::Host, &format!("{MESSAGE}.value"), "a draft");
    cli(&["terminal", "kill", &echo]);
    t.shows("got <oğ>");
    assert_eq!(t.count("got <z>"), 0);

    // Nothing is attached next to the addons.
    d.click(View::Host, "[data-section=addons]");
    d.until(View::Host, "document.getElementById('shelf').hidden", "false");
    let deadline = Instant::now() + Duration::from_secs(3);
    while terminal(&first)["controlled"] != false {
        assert!(Instant::now() < deadline, "still attached next to the addons");
        thread::sleep(Duration::from_millis(20));
    }

    // The window that shows the terminal controls it. Somebody else takes it: this window only
    // looks, until the user takes it back.
    d.click(View::Host, "[data-section=agents]");
    d.until(View::Host, &format!("{MESSAGE}.readOnly"), "false");
    let home = Home(dir.join("h"));
    let mut other = UnixStream::connect(home.daemon_socket()).unwrap();
    let mut ask = |message: &dyn Fn() -> Frame| {
        frame::write(&mut other, &message()).unwrap();
        frame::read(&mut other).unwrap().unwrap().parse::<Reply>().unwrap()
    };
    ask(&|| Frame::json(&Hello::default()));
    let attach = Request::Attach {
        terminal: first.parse().unwrap(),
        mode: AttachMode::Take,
        size: Size { cols: 70, rows: 20 },
    };
    assert!(matches!(ask(&|| Frame::json(&attach)), Reply::Attached(_)));
    d.until(View::Host, over, "Watching only. Another window took the control.");
    assert_eq!(d.eval(View::Host, &format!("{MESSAGE}.readOnly")).unwrap(), "true");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(terminal(&first)["size"]["cols"], 70, "an observer never resizes");
    d.until(View::Host, "document.getElementById('attach').textContent", "Take control");
    d.click(View::Host, "#attach");
    d.until(View::Host, &format!("{MESSAGE}.readOnly"), "false");
    assert_ne!(terminal(&first)["size"]["cols"], 70);
    drop(other);

    // Each project keeps its section.
    d.click(View::Host, "[data-section=settings]");
    d.until(View::Host, "document.getElementById('settings').hidden", "false");
    d.until(
        View::Host,
        &format!("[...document.querySelectorAll('{HERE} .group .name')].map((b) => b.dataset.project)"),
        "alpha,beta,work",
    );
    let section = "document.querySelector('#sections [aria-current=true]')?.dataset.section";
    d.select("alpha");
    d.until(View::Host, section, "addons");
    d.select("work");
    d.until(View::Host, section, "settings");
    d.click(View::Host, "[data-section=agents]");
    t.shows("got <oğ>");

    // The end of a program keeps its last screen until the user leaves the tab.
    cli(&["terminal", "kill", &first]);
    t.state("sh", "Ended");
    t.shows("got <oğ>");
    t.open("amy");
    d.until(View::Host, &format!("!!document.querySelector({:?})", Terminals::tab("sh")), "false");

    // A daemon that restarts ends the terminals. The agent starts again in its conversation, and the
    // window attaches to its new terminal by itself. The unsent text stays.
    t.write("unsent");
    let before = agent();
    sw8shop(&d.bin, &["daemon", "stop"]);
    d.until(View::Host, &format!("!!{over} && {MESSAGE}.readOnly"), "true");
    t.state("amy", "Not answering");
    println!("daemon gone: {}", d.eval(View::Host, over).unwrap());
    sw8shop(&d.bin, &["project", "ls"]);
    t.state("amy", "Idle");
    d.until_in(20, View::Host, &format!("{MESSAGE}.readOnly"), "false");
    let after = agent();
    assert_ne!(after["terminal"], before["terminal"]);
    assert_eq!(after["native_session"], before["native_session"]);
    assert_eq!(d.eval(View::Host, &format!("{MESSAGE}.value")).unwrap(), "unsent");
    t.write("");

    // Off from the switch beside its name ends the agent and keeps it. Another project does not change.
    let switch = "#side .group[data-project=work] [role=switch]";
    let now = format!(
        "[document.querySelector({switch:?}).checked, document.querySelector({switch:?}).closest('.group').classList.contains('off')]"
    );
    d.click(View::Host, switch);
    d.click(View::Host, "#side .power-ask button:last-child");
    assert_eq!(agent()["state"], "running", "only asked");
    d.click(View::Host, switch);
    d.click(View::Host, "#side .power-ask .strong");
    d.until(View::Host, &now, "false,true");
    assert_eq!((agent()["state"].as_str(), &agent()["native_session"]), (Some("stopped"), &session));
    let states: Vec<_> =
        cli(&["project", "ls"]).as_array().unwrap().iter().map(|p| p["state"].clone()).collect();
    assert_eq!(states, ["on", "on", "off"]);
    // On starts its agents again, each in its own conversation.
    d.click(View::Host, switch);
    d.until(View::Host, &now, "true,false");
    t.state("amy", "Idle");
    assert_eq!(agent()["native_session"], session);

    // Stop and Start from the menu of an agent, and Start on its screen. A stop from the CLI is
    // undone here too.
    let row = format!("document.querySelector({:?})", Terminals::tab("amy"));
    let menu = |label: &str| {
        d.eval(View::Host, &format!("{row}.dispatchEvent({RIGHT_CLICK})"));
        let items = "[...document.querySelectorAll('#side-menu button')]";
        d.eval(View::Host, &format!("{items}.find((b) => b.textContent === {label:?}).click()"));
    };
    menu("Stop agent");
    t.state("amy", "Stopped");
    let start =
        "[document.getElementById('start').hidden, document.getElementById('start').textContent].join()";
    d.until(View::Host, start, "false,Start agent");
    d.click(View::Host, "#start");
    t.state("amy", "Idle");
    cli(&["agent", "stop", "amy"]);
    t.state("amy", "Stopped");
    menu("Start agent");
    t.state("amy", "Idle");

    // Rename from the menu: the name is a field in its row, and the daemon's refusal shows under it.
    // The running CLI keeps the old name, which the head says until the names are equal again.
    let note = "document.querySelector('#side .rename-note')?.textContent";
    let keeps = "document.getElementById('signals').textContent.includes('keeps the name work/amy')";
    menu("Rename…");
    d.until(View::Host, note, "Its CLI learns the new name at its next start.");
    rename(d, "", "Enter");
    d.until(View::Host, note, "Type a name.");
    shot(d, "rename");
    rename(d, "ann", "Enter");
    d.until(View::Host, &format!("!!document.querySelector({:?})", Terminals::tab("ann")), "true");
    d.until(View::Host, keeps, "true");
    d.eval(
        View::Host,
        &format!("document.querySelector({:?}).dispatchEvent({RIGHT_CLICK})", Terminals::tab("ann")),
    );
    d.eval(View::Host, "[...document.querySelectorAll('#side-menu button')].find((b) => b.textContent === 'Rename…').click()");
    rename(d, "amy", "Enter");
    d.until(View::Host, &format!("!!{row}"), "true");
    d.until(View::Host, keeps, "false");

    // An archived agent leaves the list and stays open. Another one can take its name, and then it comes back
    // under a new one.
    menu("Archive agent");
    d.until(View::Host, &format!("!!{row}"), "false");
    let archived = "document.querySelector('#stopped p')?.textContent";
    d.until(View::Host, archived, "amy is archived.");
    d.until(View::Host, "document.querySelector('#side .show-archived').textContent", "1 archived agent");
    d.click(View::Host, "#side .show-archived");
    d.until(View::Host, &format!("{row}.className"), "archived");
    cli(&["agent", "add", "amy", "--project", "work", "--provider", "robot"]);
    d.until(View::Host, "document.querySelectorAll('#side [data-tab]:not(.archived)').length", "1");
    d.click(View::Host, "#stopped button");
    d.until(View::Host, archived, "work has another agent named amy. Give this one a new name.");
    d.eval(
        View::Host,
        "((field) => { field.value = 'ann'; field.dispatchEvent(new Event('input')); })(document.querySelector('#stopped .rename'))",
    );
    d.click(View::Host, "#stopped button");
    t.state("ann", "Idle");
    d.until(View::Host, "document.getElementById('stopped').hidden", "true");
    cli(&["agent", "remove", "ann"]);
    d.until(View::Host, &format!("!!document.querySelector({:?})", Terminals::tab("ann")), "false");
    t.state("amy", "Idle");

    // Remove from the menu of an agent, never the WebView's own: its CLI ends, and it leaves.
    assert_eq!(d.eval(View::Host, &format!("{row}.dispatchEvent({RIGHT_CLICK})")).unwrap(), "false");
    assert_eq!(d.eval(View::Host, &format!("{MESSAGE}.dispatchEvent({RIGHT_CLICK})")).unwrap(), "false");
    d.click(View::Host, "#side-menu button:last-child");
    let ask = "document.querySelector('#side .remove-ask p').textContent";
    assert!(d.eval(View::Host, ask).unwrap().starts_with("Remove amy from work?"));
    d.click(View::Host, "#side .remove-ask .strong");
    d.until(View::Host, &format!("!!{row}"), "false");
    assert_eq!(cli(&["agent", "ls"]), serde_json::json!([]));
}

/// Types a name into the field of the row that is renamed, and ends with `key`.
fn rename(d: &Driver, name: &str, key: &str) {
    let field = "document.querySelector('#side input.rename')";
    d.until(View::Host, &format!("document.activeElement === {field}"), "true");
    d.eval(
        View::Host,
        &format!(
            "((field) => {{ field.value = {name:?}; field.dispatchEvent(new Event('input')); \
             field.dispatchEvent(new KeyboardEvent('keydown', {{ key: {key:?} }})); }})({field})"
        ),
    );
}

fn copy(from: &Path, to: &Path) {
    assert!(Command::new("cp").arg("-R").args([from, to]).status().unwrap().success());
}

/// `false`: the project has the tab of the page of `guest`.
const READY: &str = "!document.querySelector('[data-page=guest]')";

/// The window says that the open project uses an addon that its computer does not have.
fn told(d: &Driver, addon: &str) {
    let open = "document.getElementById('lacks').open";
    d.until_in(20, View::Host, open, "true");
    let text = d.eval(View::Host, "document.getElementById('lacks').textContent").unwrap();
    assert!(text.contains(addon), "{text}");
    d.click(View::Host, "#lacks-yes");
    d.until(View::Host, open, "false");
    d.until(View::Host, READY, "true");
}

/// The folder of a project from another computer names an addon that this one does not have.
fn arrived(d: &Driver, dir: &Path) {
    let lacks = || d.selection("arrived", "guest")["missing"] == true;
    copy(&dir.join("b/alpha"), &dir.join("arrived"));
    d.start(HERE);
    open_project(d, &dir.join("arrived"));
    told(d, "guest");
    assert!(lacks());

    // It says so once, not at each visit.
    d.select("beta");
    d.select("arrived");
    d.click(View::Host, "[data-section=addons]");
    d.until(View::Host, READY, "true");
    assert_eq!(d.eval(View::Host, "document.getElementById('lacks').open").unwrap(), "false");

    // The folder dialog is the one of macOS, so the test sends what comes out of it.
    let project = json(&d.bin, None, &["project", "ls"]);
    let project = project.as_array().unwrap().iter().find(|p| p["name"] == "arrived").unwrap();
    let project = project["id"].as_str().unwrap().parse().unwrap();
    let install = |folder: &str| {
        let (addon, path) = ("guest".into(), Some(dir.join(folder)));
        let install = sw8_client::Command::AddonInstall { project, addon, path, agreed: None };
        assert!(d.app.send_event(Event::Host(install).into()).is_ok());
    };
    install("probe");
    d.until(View::Host, "document.getElementById('error').hidden", "false");
    println!(
        "wrong package: {}",
        d.eval(View::Host, "document.getElementById('error').textContent").unwrap()
    );
    assert!(lacks());
    // The first answer is a question, with the focus on the safe button. Only its yes installs.
    let ask = "document.querySelector('[data-addon=guest] .foreign')";
    install("guest");
    d.until(
        View::Host,
        &format!("{ask}?.contains(document.activeElement) && document.activeElement.textContent"),
        "Cancel",
    );
    println!("foreign addon: {}", d.eval(View::Host, &format!("{ask}.textContent")).unwrap());
    d.click(View::Host, "[data-addon=guest] .foreign .keep");
    d.until(View::Host, &format!("!!{ask}"), "false");
    assert!(lacks());
    install("guest");
    d.until(View::Host, &format!("!!{ask}"), "true");
    d.click(View::Host, "[data-addon=guest] .foreign .acts button");
    d.until(View::Host, READY, "false");
    assert!(!lacks());
    d.page("guest");
    d.until(View::Panel, "document.getElementById('root')?.textContent", "ready");
}

/// A new project from a conversation with the planner: answers without a proposal, paths, a model, a
/// draft that outlives the daemon, a proposal with its tree, delete, and the approval.
fn creates(d: &Driver, dir: &Path, bin: &Path) {
    let t = Terminals(d);
    let root = dir.join("h/projects/invoices");
    let home = dir.join("h");
    d.start(HERE);
    d.until(View::Host, &format!("!!{TEXT}"), "true");
    quiet(d, TEXT);

    // Picked or dropped paths become words of the message. Only one that needs it is quoted.
    let (notes, spaced) = (dir.join("notes.txt"), dir.join("My Notes"));
    write(d, "an app for invoices");
    host(d, sw8_client::Command::DraftPaths { paths: vec![notes.clone(), spaced.clone()] });
    let first = format!("an app for invoices {} '{}' ", notes.display(), spaced.display());
    d.until(View::Host, &format!("{TEXT}.value"), &first);
    // The CLI's own model and effort, until the user picks one.
    let model = "document.getElementById('draft-model')";
    let chosen = format!("[{model}.value, {model}.options[0].text].join()");
    assert_eq!(d.eval(View::Host, &chosen).unwrap(), ",Default model");
    d.eval(View::Host, &format!("({model}.value = 'big', {model}.dispatchEvent(new Event('change')))"));
    saved(&home, "big");

    // Its agent starts in the chat, under one head. The message waits there, unsent and in view, until
    // the agent takes input. Then it goes once.
    says(d);
    let waits = "document.querySelector('.composer-notice').textContent";
    d.until(View::Host, waits, "Waits until setup is ready.");
    let shown = format!("[{MESSAGE}.value, {MESSAGE}.readOnly].join('|')");
    assert_eq!(d.eval(View::Host, &shown).unwrap(), format!("{first}|true"));
    let one_head = "[document.querySelector('#talk-side #talk #term')?.clientHeight > 300, !!document.querySelector('#chat-head #head'), document.getElementById('who').hidden].join()";
    assert_eq!(d.eval(View::Host, one_head).unwrap(), "true,true,true");
    t.shows("robot: setup");
    t.shows("robot got <an app for invoices");
    d.until(View::Host, &format!("{MESSAGE}.value"), "");
    assert_eq!(t.count("robot got"), 1);
    let launch = turns(dir).pop().unwrap();
    assert_eq!(
        (&launch["model"], &launch["effort"], &launch["used"]),
        (&serde_json::json!("big"), &Value::Null, &serde_json::json!(false))
    );

    // A long message covers the top of the terminal. Its program keeps its size, so nothing draws
    // again: key by key, when a line wraps, and when the message is saved.
    let term = "JSON.stringify(fits)";
    let before = d.eval(View::Host, term).unwrap();
    assert!(before.contains("rows"), "{before}");
    let words = "a line about invoices that grows ".repeat(8);
    let ends: Vec<usize> = (12..words.len()).step_by(24).collect();
    for end in &ends {
        t.write(&words[..*end]);
    }
    saved(&home, &words[..*ends.last().unwrap()]);
    d.until(View::Host, &format!("{MESSAGE}.clientHeight > 60"), "true");
    thread::sleep(Duration::from_secs(1));
    assert_eq!(d.eval(View::Host, term).unwrap(), before);
    assert_eq!(d.eval(View::Host, &format!("{PROPOSAL}.hidden")).unwrap(), "true");

    // What the user did not send yet outlives the daemon.
    t.write("unsent words");
    saved(&home, "unsent words");
    shot(d, "chat");
    d.start(HERE);
    d.until(View::Host, &format!("{TEXT}.value"), "");
    // Left, it stays on until the user turns it off. Off, it is grey and opens no more.
    let listed = || listed(&dir.join("h"))[0]["state"].clone();
    assert_eq!(listed(), "running");
    let switch = format!("{}.querySelector('[role=switch]')", row("New project"));
    let resume = format!("{}.querySelector('.resume').disabled", row("New project"));
    d.eval(View::Host, &format!("{switch}.click()"));
    let start = Instant::now();
    while listed() != "idle" {
        assert!(start.elapsed() < Duration::from_secs(10), "the agent of a draft turned off still runs");
        thread::sleep(Duration::from_millis(200));
    }
    d.until(View::Host, &resume, "true");
    sw8shop(bin, &["daemon", "stop"]);
    sw8shop(bin, &["project", "ls"]);
    d.until_in(30, View::Host, &format!("{switch}.disabled"), "false");
    d.eval(View::Host, &format!("{switch}.click()"));
    d.until_in(30, View::Host, &resume, "false");
    // Its row opens it from anywhere, also when it is open already.
    let chat = "document.getElementById('chat').hidden";
    d.computer_tab(HERE, "settings");
    d.until(View::Host, chat, "true");
    d.eval(View::Host, &format!("{}.querySelector('.resume').click()", row("New project")));
    d.until_in(30, View::Host, chat, "false");
    d.select("alpha");
    d.until(View::Host, chat, "true");
    d.eval(View::Host, &format!("{}.querySelector('.resume').click()", row("New project")));
    d.until_in(30, View::Host, chat, "false");
    d.until_in(30, View::Host, &format!("{MESSAGE}.value"), "unsent words");
    d.until(View::Host, &format!("document.activeElement === {MESSAGE}"), "true");

    // Another effort starts its agent again, in the same conversation.
    let effort = "document.getElementById('draft-effort')";
    d.until_in(30, View::Host, "!!document.querySelector('#chat-head #draft-effort:not(:disabled)')", "true");
    let launches = turns(dir).len();
    d.eval(View::Host, &format!("({effort}.value = 'high', {effort}.dispatchEvent(new Event('change')))"));
    let start = Instant::now();
    while turns(dir).len() == launches {
        assert!(start.elapsed() < Duration::from_secs(30), "no restart");
        thread::sleep(Duration::from_millis(100));
    }
    let again = turns(dir).pop().unwrap();
    assert_eq!(
        (&again["effort"], &again["used"], &again["session"]),
        (&serde_json::json!("high"), &serde_json::json!(true), &launch["session"])
    );

    // The agent proposes with the CLI. The tree shows what the approval adds, also in a narrow window.
    t.write("propose a team");
    d.click(View::Host, ".composer-send");
    t.shows("proposed 0");
    proposes(d, "everything at once");
    let text = d.eval(View::Host, &format!("{PROPOSAL}.textContent")).unwrap();
    for part in [
        "h/projects/invoices",
        "web",
        "api",
        "CLAUDE.md",
        "The lead reviews.",
        "Invoices for small shops.",
        "loud",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    d.until(View::Host, "document.querySelector('#chat-head h2').textContent", "Invoices <b>");
    let size = |width: f64| {
        let resize = move |window: &Window| window.set_inner_size(LogicalSize::new(width, 640.0));
        assert!(d.app.send_event(sw8_app::Event::WithWindow(Box::new(resize))).is_ok());
    };
    size(860.0);
    d.until(View::Host, "innerWidth", "860");
    let wide = "[...document.querySelectorAll('main, #computers, #proposal')].filter((e) => e.scrollWidth > e.clientWidth).length";
    d.until(View::Host, wide, "0");
    size(1080.0);

    // The wheel reads earlier output and comes back, and a program that asks for it gets it. The
    // proposal, the message box and the focus stay as they are.
    let wheel = |lines: i32| {
        let event = format!(
            "new WheelEvent('wheel', {{ deltaY: {lines} * ch, clientX: s.left + 2.5 * cw, clientY: s.top + 1.5 * ch, bubbles: true, cancelable: true }})"
        );
        d.eval(View::Host, &format!("((t) => {{ const s = document.getElementById('screen').getBoundingClientRect(), css = getComputedStyle(t), cw = parseFloat(css.getPropertyValue('--cw')), ch = parseFloat(css.getPropertyValue('--ch')); t.dispatchEvent({event}); }})(document.getElementById('term'))"));
    };
    let calm = format!(
        "[{PROPOSAL}.hidden, {PROPOSAL}.textContent.length, {MESSAGE}.value, document.activeElement?.className].join('|')"
    );
    t.write("lines");
    d.click(View::Host, ".composer-send");
    t.shows("line 200");
    d.until(View::Host, &format!("{MESSAGE}.value"), "");
    let before = d.eval(View::Host, &calm).unwrap();
    wheel(-500);
    t.shows("line 001");
    assert_eq!(t.count("line 200"), 0);
    wheel(500);
    t.shows("line 200");
    assert_eq!(d.eval(View::Host, &calm).unwrap(), before);
    t.write("wheel");
    d.click(View::Host, ".composer-send");
    t.shows("wheel here");
    wheel(-1);
    t.shows("robot wheel <[<64;3;2>");
    d.until(View::Host, &format!("{MESSAGE}.value"), "");
    assert_eq!(d.eval(View::Host, &calm).unwrap(), before);

    // Another draft, deleted from the list. Its first words keep the user in the new project view.
    d.start(HERE);
    d.until(View::Host, "document.getElementById('chat').hidden", "true");
    let watch = "new MutationObserver(() => { const c = document.getElementById('chat'); if (!c.hidden) window.chatShown ??= c.innerText.slice(0, 300); })";
    d.eval(View::Host, &format!("{watch}.observe(document.getElementById('chat'), {{ attributes: true }})"));
    write(d, "a throwaway");
    saved(&home, "a throwaway");
    assert_eq!(
        d.eval(View::Host, "window.chatShown ?? ''").unwrap(),
        "",
        "the chat opened for a draft without a conversation"
    );
    shot(d, "drafts");
    d.eval(View::Host, &format!("{}.querySelector('.resume').click()", row("Invoices <b>")));
    d.start(HERE);
    deletes(d, "New project");
    assert!(!drafts(&home).contains("a throwaway"));
    d.until(View::Host, "document.getElementById('error').textContent.includes('deleted')", "true");

    // The approval, once, of exactly the proposal that the user sees.
    d.eval(View::Host, &format!("{}.querySelector('.resume').click()", row("Invoices <b>")));
    proposes(d, "everything at once");

    // The user edits it: the lead's model, and only the addons that it wants. Leaving the draft keeps
    // the form in this window.
    let form = "document.getElementById('plan-form')";
    let model = format!("{form}.querySelector('.agent-edit [name=model]')");
    d.click(View::Host, "#plan-edit");
    d.until(View::Host, &format!("{form}.hidden"), "false");
    assert_eq!(d.eval(View::Host, &format!("{model}.value")).unwrap(), "", "Default model");
    let boxes = "JSON.stringify([...document.querySelectorAll('#plan-form [data-addon]')].map((b) => [b.dataset.addon, b.disabled]))";
    let robot = "document.querySelector('#plan-form [data-addon=robot]')?.disabled";
    assert_eq!(d.eval(View::Host, robot).unwrap(), "true", "{:?}", d.eval(View::Host, boxes));
    d.eval(View::Host, &format!("({model}.value = 'big', {model}.dispatchEvent(new Event('change')))"));
    d.eval(
        View::Host,
        "document.querySelectorAll('#plan-form [data-addon]:not(:disabled, [data-addon=system-info])').forEach((box) => box.click())",
    );
    d.eval(View::Host, &format!("{model}.scrollIntoView({{ block: 'center' }})"));
    shot(d, "edit");
    d.start(HERE);
    d.until(View::Host, "document.getElementById('chat').hidden", "true");
    d.eval(View::Host, &format!("{}.querySelector('.resume').click()", row("Invoices <b>")));
    // The form of the draft before it stays in the hidden chat until the resumed one is drawn.
    d.until_in(30, View::Host, &format!("!!{form}.offsetParent && {model}.value"), "big");
    // A new name of the draft goes into the open form, and what the user typed there stays.
    for (was, name) in [("Invoices <b>", "Bills"), ("Bills", "Invoices <b>")] {
        d.eval(
            View::Host,
            &format!(
                "{}.dispatchEvent(new MouseEvent('contextmenu', {{ bubbles: true, cancelable: true }}))",
                row(was)
            ),
        );
        d.eval(
            View::Host,
            "[...document.querySelectorAll('button')].find((b) => b.textContent === 'Rename…').click()",
        );
        rename(d, name, "Enter");
        let names = format!(
            "[document.querySelector('#chat-head h2').textContent, {form}.querySelector('[name=name]').value, {model}.value].join()"
        );
        d.until(View::Host, &names, &format!("{name},{name},big"));
    }
    d.click(View::Host, "#plan-save");
    d.until(
        View::Host,
        &format!("{form}.hidden || document.getElementById('plan-error').textContent"),
        "true",
    );
    let saved_model = format!("{PROPOSAL}.textContent.includes('Robot · Big')");
    d.until(View::Host, &saved_model, "true");

    // A newer proposal of the agent waits for the user's yes, and the user's version stays.
    let bar = "document.getElementById('suggest')";
    t.write("propose a team");
    d.click(View::Host, ".composer-send");
    d.until_in(30, View::Host, &format!("{bar}.hidden"), "false");
    d.click(View::Host, "#suggest .see");
    d.until(View::Host, &format!("!{saved_model} && {PROPOSAL}.textContent.includes('Changed')"), "true");
    d.eval(View::Host, "document.getElementById('plan').scrollTop = 0");
    shot(d, "suggestion");
    d.click(View::Host, "#suggest .see");
    d.click(View::Host, "#suggest .decline");
    d.until(View::Host, &format!("{bar}.hidden"), "true");
    d.until(View::Host, &saved_model, "true");
    shot(d, "proposal");
    if let Ok(seconds) = std::env::var("SW8_FLOW_HOLD") {
        println!("pid {} shows the proposal", std::process::id());
        thread::sleep(Duration::from_secs(seconds.parse().unwrap()));
    }
    assert!(!root.exists(), "nothing exists before the approval");
    d.click(View::Host, "#approve");
    d.click(View::Host, "#approve");

    // The project is open with its lead. The first task waits for the user.
    setup_until(d, CREATED);
    t.state("lead", "Idle");
    t.shows("robot: lead");
    d.until(View::Host, &format!("{MESSAGE}.value"), "Create and send one invoice");
    assert_eq!(t.count("robot got"), 0, "only the user sends it");
    assert!(root.join("web").is_dir() && root.join("api").is_dir() && !root.join(".git").exists());
    assert_eq!(std::fs::read_dir(dir.join("h/projects")).unwrap().count(), 1);
    let left = std::fs::read_dir(home.join("drafts")).unwrap().count();
    assert_eq!(left, 0, "the draft, its folder and its agent are gone after the approval");
    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join(".sw8shop/project.json")).unwrap()).unwrap();
    let lead = settings["agents"].as_array().unwrap().iter().find(|a| a["name"] == "lead").unwrap();
    assert_eq!((&lead["model"], &lead["effort"]), (&serde_json::json!("big"), &Value::Null));
    let projects = json(&d.bin, None, &["project", "ls"]);
    let id = projects.as_array().unwrap().iter().find(|p| p["name"] == "Invoices <b>").unwrap()["id"].clone();
    let mut enabled = d.enabled(id.as_str().unwrap());
    enabled.sort();
    assert_eq!(enabled, ["robot", "system-info"]);
    d.click(View::Host, ".composer-send");
    t.shows("robot got <Create and send one invoice>");
    d.until(View::Host, &format!("{MESSAGE}.value"), "");

    // For the review: two open projects, a draft, and the page of an addon.
    d.start(HERE);
    write(d, "a game for later");
    saved(&home, "a game for later");
    d.select("Invoices <b>");
    d.page("system-info");
    d.until(View::Host, &format!("!!{}", row("New project")), "true");
    shot(d, "sidebar");
    deletes(d, "New project");
}

/// Open project takes only a sw8shop project. Another folder stays as it is, and no planner starts.
fn opens_only_projects(d: &Driver, dir: &Path) {
    let folder = dir.join("plain");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("README"), "mine").unwrap();
    let asked = turns(dir).len();
    d.start(HERE);
    open_project(d, &folder);
    d.until(
        View::Host,
        "document.getElementById('error').textContent.includes('has no sw8shop project. Make one there with')",
        "true",
    );
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1, "nothing was written");
    assert_eq!(turns(dir).len(), asked, "no planner was asked");

    // Delete from the menu of a project forgets it here and keeps its folder, which opens it again.
    let spare = dir.join("spare");
    std::fs::create_dir_all(&spare).unwrap();
    sw8shop(&d.bin, &["project", "create", "spare", "--path", spare.to_str().unwrap()]);
    d.unfold(HERE);
    let old = format!("{HERE} .group[data-project=spare] > .head");
    d.until_in(20, View::Host, &format!("!!document.querySelector('{old}')"), "true");
    // Rename from the menu of a project. Its folder keeps its name.
    d.eval(View::Host, &format!("document.querySelector('{old}').dispatchEvent({RIGHT_CLICK})"));
    d.click(View::Host, "#side-menu button");
    rename(d, "extra", "Enter");
    let group = format!("{HERE} .group[data-project=extra]");
    let shown = format!("!!document.querySelector('{group}')");
    d.until(View::Host, &shown, "true");
    d.eval(View::Host, &format!("document.querySelector('{group} > .head').dispatchEvent({RIGHT_CLICK})"));
    d.click(View::Host, "#side-menu button:last-child");
    assert_eq!(
        d.eval(View::Host, &format!("document.querySelector('{group} .delete-ask input').checked")).unwrap(),
        "false"
    );
    d.click(View::Host, &format!("{group} .delete-ask .strong"));
    d.until(View::Host, &shown, "false");
    d.until(View::Host, "document.getElementById('error').textContent.includes('spare')", "true");
    println!("deleted: {}", d.eval(View::Host, "document.getElementById('error').textContent").unwrap());
    assert!(spare.join(".sw8shop").exists(), "the folder stays");
    open_project(d, &spare);
    d.until_in(20, View::Host, &shown, "true");

    // A project.json that cannot be read shows its problem, and its computer stays usable.
    let file = spare.join(".sw8shop/project.json");
    let good = std::fs::read_to_string(&file).unwrap();
    let mut bad: Value = serde_json::from_str(&good).unwrap();
    bad["addons"] = serde_json::json!({ "notes": { "pin": null } });
    std::fs::write(&file, bad.to_string()).unwrap();
    d.click(View::Host, &format!("{group} .name"));
    let problem = format!("document.querySelector('{group} .second')?.textContent.includes('invalid type')");
    d.until_in(20, View::Host, &problem, "true");
    d.until(View::Host, "document.getElementById('blank').textContent.includes('invalid type')", "true");
    std::fs::write(&file, good).unwrap();
    d.until_in(20, View::Host, &problem, "undefined");
}

/// This test once more, as a process with a window of its own.
struct OtherWindow(Child);

impl OtherWindow {
    fn start(home: &Path, shell: &Path) -> OtherWindow {
        offline(home);
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env("SW8_FLOW_OTHER", "1")
            .env("SW8SHOP_HOME", home)
            .env("SHELL", shell)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line, "up\n");
        OtherWindow(child)
    }

    fn close(&mut self) {
        drop(self.0.stdin.take());
        assert!(self.0.wait().unwrap().success());
    }

    /// In the child. It also closes when the test that started it is gone.
    fn run(bin: PathBuf) {
        sw8_app::run(Home::from_env().unwrap(), bin.clone(), move |app| {
            thread::spawn(move || {
                let d = Driver { app, bin };
                // Only the sidebar, every group closed, and nothing chosen.
                let blank = format!("[document.querySelector('{HERE}')?.classList.contains('off'), document.querySelectorAll('#side .fold[aria-expanded=true]').length, document.querySelectorAll('#side [aria-current=true]').length, ...['sections', 'computers', 'chat'].map((id) => document.getElementById(id).hidden)]");
                let home = Home::from_env().unwrap().0;
                let dir = home.parent().unwrap().parent().unwrap();
                let first = AssertUnwindSafe(|| {
                    d.until_in(30, View::Host, &blank, "false,0,0,true,true,true");
                    std::fs::write(home.join("signed-out"), "").unwrap();
                    sw8shop(&d.bin, &["addon", "install", "--yes", dir.join("robot").to_str().unwrap()]);
                    d.computer_tab(HERE, "addons");
                    d.until(
                        View::Host,
                        "document.querySelector('[data-tool=robot] .help')?.textContent",
                        "Can set up new projects",
                    );
                    d.computer_tab(HERE, "settings");
                    let folder = "document.getElementById('machine-folder').textContent";
                    d.until(View::Host, folder, home.join("projects").to_str().unwrap());
                    d.start(HERE);
                    signs_in(&d, dir, &home);
                    // Typed, and the window closes before the pause that saves it.
                    write(&d, IDEA);
                });
                if catch_unwind(first).is_err() {
                    std::process::exit(1);
                }
                println!("up");
                let _ = std::io::stdin().read_line(&mut String::new());
                let press = |window: &Window| {
                    // SAFETY: tao runs this on the main thread, and its window is alive.
                    let window: &NSWindow = unsafe { &*window.ns_window().cast() };
                    window.performClose(None);
                };
                assert!(d.app.send_event(sw8_app::Event::WithWindow(Box::new(press))).is_ok());
            });
        })
        .unwrap();
    }
}

/// The first launch on a computer: no folder and no daemon. The daemon outlives the window.
fn first_launch(d: &Driver, dir: &Path) {
    let home = dir.join("new/h");
    let mut window = OtherWindow::start(&home, &dir.join("bin/shell"));
    assert_eq!(std::fs::read_to_string(dir.join("shell-args")).unwrap(), "-ilc\n");
    window.close();
    // The groups that were open come back at the next launch.
    assert_eq!(std::fs::read_to_string(home.join("sidebar.json")).unwrap(), r#"["local"]"#);
    assert_eq!(json(&d.bin, Some(&home), &["project", "ls"]), Value::Array(vec![]));
    // The next window lists it, with its exact text, and nothing was sent.
    let listed = listed(&home);
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    let kept: Value = serde_json::from_str(&drafts(&home)).unwrap();
    assert_eq!(kept["unsent"].as_str(), Some(IDEA));
    json(&d.bin, Some(&home), &["daemon", "stop"]);
}

/// That computer updates itself from a signed test source that only its own home trusts. Its
/// updater writes only below `c`, and nothing runs without a click.
fn updates(d: &Driver, dir: &Path) {
    let note = "document.getElementById('update-note').textContent";
    let auto = dir.join("c/h/update/auto");
    // The switch starts a check within seconds. Until the test source exists, it goes nowhere.
    d.until(View::Host, "document.getElementById('update-auto').disabled", "false");
    assert!(!auto.exists());
    d.click(View::Host, "#update-auto");
    d.until(View::Host, "document.getElementById('update-auto').checked", "true");
    assert!(auto.exists());
    d.until(View::Host, "document.getElementById('update-auto').disabled", "false");
    d.click(View::Host, "#update-auto");
    d.until(View::Host, "document.getElementById('update-auto').checked", "false");
    assert!(!auto.exists());

    let lamp = dir.join("lamp");
    std::fs::create_dir_all(&lamp).unwrap();
    std::fs::write(lamp.join("sw8shop-addon.toml"), PROBE_MANIFEST.replace("\"probe\"", "\"lamp\"")).unwrap();
    let feed = Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../packaging/feed.sh"))
        .args([dir.join("feed"), "9.9.9".into(), d.bin.clone(), dir.join("c/h"), lamp])
        .output()
        .unwrap();
    assert!(feed.status.success(), "{feed:?}");
    // An official addon of that computer's signed list, installed there with a click, over SSH.
    d.click(View::Host, "[data-global=addons]");
    d.until_in(120, View::Host, "!!document.querySelector('[data-official=lamp] .download')", "true");
    d.click(View::Host, "[data-official=lamp] .download");
    d.until_in(120, View::Host, "!!document.querySelector('#shop-list [data-tool=lamp]')", "true");
    d.until(View::Host, "!!document.querySelector('[data-official=lamp]')", "false");
    d.click(View::Host, "[data-global=settings]");
    d.until(View::Host, "document.getElementById('update-check').disabled", "false");
    d.click(View::Host, "#update-check");
    d.until_in(120, View::Host, "document.getElementById('update-install').textContent", "Install 9.9.9");
    // The same from the row under the computer's name, which asks first.
    d.click(View::Host, "#side .itself button.cli-row");
    d.click(View::Host, "#side .itself .power-ask .strong");
    // Its daemon stops and the next one starts. The window connects again by itself.
    // The last line names the version of the tool in the release, here the built one.
    let version = Command::new(&d.bin).arg("--version").output().unwrap().stdout;
    let version = String::from_utf8(version).unwrap();
    let installed = format!(
        "{note}.includes({:?})",
        format!("installed {}", version.trim().trim_end_matches(" (own build)"))
    );
    if catch_unwind(AssertUnwindSafe(|| d.until_in(120, View::Host, &installed, "true"))).is_err() {
        let log = std::fs::read_to_string(dir.join("c/h/update/log")).unwrap_or_default();
        panic!("{:?}\n{log}", d.eval(View::Host, note));
    }
    d.until(View::Host, "document.getElementById('machine-link').textContent", "Connected");
    let tool = dir.join("c/.local/bin/sw8shop");
    assert!(
        !tool.symlink_metadata().unwrap().is_symlink(),
        "the update replaced the link, not the built tool"
    );
}

/// The panel of an addon that needs no project, and the uninstall that takes it out of its project.
fn page_of_computer(d: &Driver, dir: &Path) {
    let desk = dir.join("desk");
    std::fs::create_dir_all(desk.join("ui")).unwrap();
    let manifest = PROBE_MANIFEST
        .replace("\"probe\"", "\"desk\"")
        .replace("title = \"Late\"", "title = \"Late\"\ncomputer = true");
    std::fs::write(desk.join("sw8shop-addon.toml"), format!("manifest_version = 11\n{manifest}")).unwrap();
    std::fs::write(desk.join("ui/mod.json"), r#"{"title":"Desk"}"#).unwrap();
    std::fs::write(
        desk.join("ui/main.js"),
        PROBE_UI.replace(
            "picture }) {",
            "picture, computer, pair }) {\n  Object.assign(window, { computer, pair });",
        ),
    )
    .unwrap();
    sw8shop(&d.bin, &["addon", "install", "--yes", desk.to_str().unwrap()]);
    sw8shop(&d.bin, &["addon", "enable", "desk", "--project", "alpha"]);
    d.computer_tab(HERE, "addons");
    d.page("desk");
    let text = "document.getElementById('root')?.textContent";
    d.until(View::Panel, text, "ready");
    assert_eq!(
        d.eval(View::Panel, "[computer, typeof pair, typeof reveal]").unwrap(),
        "true,function,undefined"
    );
    // A press on the computer leaves the open project, also when that project has the same addon.
    d.select("alpha");
    d.click(View::Host, &format!("{HERE} > .head > .name"));
    d.until(View::Host, "!!document.querySelector('#sections [data-global=settings]')", "true");
    d.until(View::Panel, &format!("`${{{text}}} ${{window.computer}}`"), "ready true");
    d.eval(View::Panel, "start('late')");
    d.until(View::Panel, text, "ok late\n");
    d.eval(View::Panel, "start('keep')");
    d.until(View::Panel, &format!("{text}.startsWith('error ')"), "true");
    // The form is the window's own, and the panel learns when it closes.
    d.eval(View::Panel, "pair().then(() => root.textContent = 'closed')");
    d.until(View::Host, "document.getElementById('ssh').hidden", "false");
    d.click(View::Host, "#cancel");
    d.until(View::Panel, text, "closed");

    // The gear leads from an open project to the settings of the computer, and the name says whose they are.
    d.select("alpha");
    d.click(View::Host, &format!("{HERE} > .head > .gear"));
    let settings = "document.querySelector('#sections [data-global=settings]')?.ariaCurrent";
    d.until(
        View::Host,
        &format!("{settings} + document.getElementById('whose').textContent"),
        "trueThis computer",
    );
    d.click(View::Host, "#sections [data-global=addons]");
    d.click(View::Host, "[data-tool=desk] .uninstall");
    let asks = "document.querySelector('[data-tool=desk] .power-ask')?.textContent";
    d.until(View::Host, &format!("{asks}.includes('Leaves 1 project: alpha.')"), "true");
    d.click(View::Host, "[data-tool=desk] .power-ask .strong");
    d.until(View::Host, "document.querySelectorAll('[data-tool=desk], [data-page=desk]').length", "0");
    d.until_closed();
    assert_eq!(d.enabled("alpha"), [""; 0]);
}

/// A new release moves every project. `probe` 0.1.0 is open in alpha.
fn versions(d: &Driver, bin: &Path, dir: &Path) {
    let active = "document.querySelector('[data-addon=probe] .version').textContent";
    let reopen = "document.getElementById('reopen').hidden";
    let root = "document.getElementById('root')?.textContent";

    // The label and the group name the publisher of the release in use, found by its digest.
    let release = d.selection("alpha", "probe")["release"].clone();
    let packages = json(&d.bin, None, &["addon", "ls"]);
    let probe = packages.as_array().unwrap().iter().find(|p| p["id"] == "probe").unwrap();
    let used = probe["releases"].as_array().unwrap().iter().find(|r| r["release"] == release).unwrap();
    let label = if used["publisher"] == "official" { "Official" } else { "3rd party" };
    d.until(View::Host, active, &format!("{} · {label}", used["version"].as_str().unwrap()));
    let group = "((h) => { while ((h = h.previousElementSibling) && h.tagName !== 'H3'); return h?.textContent; })(document.querySelector('[data-addon=probe]'))";
    d.until(View::Host, group, label);
    d.until(View::Host, active, "0.1.0 · 3rd party");
    d.select("beta");
    d.toggle("probe", true);
    d.select("alpha");
    d.page("probe");
    d.until(View::Panel, root, "ready");

    // The newest one counts, also a prerelease. The open panel stays, but its action is refused.
    for version in ["0.2.0", "0.3.0-rc.1"] {
        let package = dir.join("probe");
        let manifest = PROBE_MANIFEST.replace("0.1.0", version);
        std::fs::write(package.join("sw8shop-addon.toml"), manifest).unwrap();
        std::fs::write(package.join("ui/main.js"), PROBE_UI.replace("ready", &format!("ready {version}")))
            .unwrap();
        sw8shop(bin, &["addon", "install", "--yes", package.to_str().unwrap()]);
    }
    let count = || std::fs::read_to_string(dir.join("alpha/count")).unwrap().lines().count();
    let before = count();
    d.eval(View::Panel, "start('count')");
    d.until(View::Panel, "document.getElementById('root').textContent.startsWith('error ')", "true");
    println!("stale panel: {}", d.eval(View::Panel, root).unwrap());
    d.until(View::Host, reopen, "false");
    d.until(View::Host, active, "0.3.0-rc.1 · 3rd party");
    assert_eq!(count(), before, "a stale panel started an action");
    d.click(View::Host, "#reopen");
    d.until(View::Panel, root, "ready 0.3.0-rc.1");
    d.until(View::Host, reopen, "true");
    d.eval(View::Panel, "start('count')");
    d.until(View::Panel, root, "ok ");
    assert_eq!(count(), before + 1);
    // The client renders Markdown for a page, and nothing of the text acts.
    let html = r"(() => { const box = document.createElement('div'); box.append(renderMarkdown('# A\n\n**b** <i>c</i> [d](https://e)')); return box.innerHTML; })()";
    assert_eq!(
        d.eval(View::Panel, html).unwrap(),
        r#"<h1>A</h1><p><strong>b</strong> &lt;i&gt;c&lt;/i&gt; <span class="link" title="https://e">d</span></p>"#
    );
    // A panel gives its action a value, which the action reads on stdin.
    d.eval(View::Panel, "runAction('keep', { path: '/a b/c' }).then(() => document.getElementById('root').textContent = 'kept')");
    d.until(View::Panel, root, "kept");
    let kept: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("alpha/kept")).unwrap()).unwrap();
    assert_eq!(kept["input"], serde_json::json!({ "path": "/a b/c" }));
    // Left while its action runs, the page gets that answer first, then its last action runs. A slow
    // action ends at once.
    d.eval(View::Panel, "(window.leaveWith = true, runAction('hang').catch(() => {}), start('count'))");
    d.select("beta");
    let kept = || std::fs::read_to_string(dir.join("alpha/kept")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !kept().contains("\"ok ") {
        assert!(
            Instant::now() < deadline,
            "no last action: {}, notice {:?}",
            kept(),
            d.eval(View::Host, "held")
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(serde_json::from_str::<Value>(&kept()).unwrap()["input"], "ok ");
    d.until(View::Host, active, "0.3.0-rc.1 · 3rd party");
    d.toggle("probe", false);
    d.select("alpha");

    // The files of the newest release are gone: the row says so until it is installed again.
    let release = d.selection("alpha", "probe")["release"].as_str().unwrap().to_owned();
    sw8shop(bin, &["daemon", "stop"]);
    let packages = dir.join("h/packages");
    let files = std::fs::read_dir(&packages).unwrap().map(|e| e.unwrap().path());
    let files: Vec<_> = files.filter(|p| p.to_str().unwrap().contains(&release)).collect();
    assert_eq!(files.len(), 1, "{release} in {packages:?}");
    std::fs::remove_dir_all(&files[0]).unwrap();
    sw8shop(bin, &["project", "ls"]);
    d.click(View::Host, "#refresh");
    d.until(View::Host, "!!document.querySelector('[data-page=probe]')", "false");
    println!("lost release: {}", d.eval(View::Host, active).unwrap());
    sw8shop(bin, &["addon", "install", "--yes", dir.join("probe").to_str().unwrap()]);
    d.click(View::Host, "#refresh");
    d.until(View::Host, active, "0.3.0-rc.1 · 3rd party");
    d.page("probe");
    d.until(View::Panel, root, "ready 0.3.0-rc.1");
}

/// Only on a computer that has VS Code. The `open` of this test starts nothing.
fn vs_code(d: &Driver, dir: &Path) {
    if d.eval(View::Panel, "typeof edit").unwrap() == "undefined" {
        return println!("no VS Code here, so nothing opens in it");
    }
    assert_eq!(d.eval(View::Panel, "edit.title").unwrap(), "Open in VS Code");
    d.eval(View::Panel, "edit('').then(() => { root.title = 'took it'; })");
    d.until(View::Panel, "document.getElementById('root').title", "took it");
    let opened = std::fs::read_to_string(dir.join("opened")).unwrap();
    let folder = opened.lines().last().unwrap().strip_prefix("-b com.microsoft.VSCode ").unwrap();
    assert!(Path::new(folder).join(".sw8shop").is_dir(), "{folder} is not the project's folder");
    for (path, reason) in
        [("gone.txt", "The file is not there any more."), ("../x", "The path is not in the project.")]
    {
        d.eval(View::Panel, &format!("edit('{path}').catch((e) => {{ root.title = e.message; }})"));
        d.until(View::Panel, "document.getElementById('root').title", reason);
    }
}

/// The policy of the window's page has refused nothing of the page itself, and it refuses a script in a text.
fn policy(d: &Driver) {
    assert_eq!(d.eval(View::Host, "refused.join()").unwrap(), "");
    d.eval(
        View::Host,
        "document.body.insertAdjacentHTML('beforeend', '<img hidden src=\"data:,\" onerror=\"window.acted = 1\">')",
    );
    d.until(View::Host, "refused.length > 0 && typeof acted", "undefined");
}

/// `composer.html` in the window's web view. The page of the window has the composer already.
fn composer(d: &Driver) {
    let (body, script) = include_str!("composer.html").rsplit_once("<script>").unwrap();
    let body = &body[body.find("<div").unwrap()..];
    let script = script.trim_end().strip_suffix("</script>").unwrap();
    d.until(View::Host, "typeof createComposer", "function");
    d.eval(
        View::Host,
        &format!("(() => {{ document.body.insertAdjacentHTML('beforeend', {body:?}); {script} }})()"),
    );
    d.until(View::Host, "document.getElementById('result').textContent", "Passed");
    d.eval(View::Host, "['test', 'result'].forEach((id) => document.getElementById(id).remove())");
}

fn flow(d: &Driver, started: Instant, bin: &Path, dir: &Path) {
    d.unfold(HERE);
    let names =
        format!("[...document.querySelectorAll('{HERE} .group .name')].map((b) => b.dataset.project)");
    d.until(View::Host, &names, "alpha,beta");
    println!("window call to project list: {} ms", started.elapsed().as_millis());
    d.eval(
        View::Host,
        "(window.refused = [], addEventListener('securitypolicyviolation', \
         (e) => refused.push(`${e.effectiveDirective} ${e.blockedURI} ${e.sourceFile}:${e.lineNumber}`)))",
    );
    composer(d);
    // Where the time of the flow goes.
    let lap = |what: &str| println!("{what} done at {:.1} s", started.elapsed().as_secs_f32());
    // A name is text, never markup.
    d.until(View::Host, "document.querySelectorAll('#addons b').length", "0");
    first_launch(d, dir);
    lap("first launch");
    // Updates of this computer: offered, and nothing runs without a click.
    d.computer_tab(HERE, "settings");
    d.until(View::Host, "document.getElementById('update-check').hidden", "false");
    assert_eq!(d.eval(View::Host, "document.getElementById('update-auto').checked").unwrap(), "false");
    shot(d, "settings");
    // The switch for the local network, and what the form for a remote sw8shop says without it.
    let lan = "[document.getElementById('lan').checked, document.getElementById('lan').disabled].join()";
    d.until(View::Host, lan, "true,false");
    d.click(View::Host, "#lan");
    d.until(View::Host, lan, "false,false");
    d.until(View::Host, "last.searches", "false");
    d.click(View::Host, "#add");
    d.until(View::Host, "document.getElementById('unsought').hidden", "false");
    d.click(View::Host, "#cancel");
    d.click(View::Host, "#lan");
    d.until(View::Host, lan, "true,false");
    d.until(View::Host, "last.searches", "true");
    over_ssh(d, dir);
    lap("over ssh");
    page_of_computer(d, dir);
    lap("page of a computer");
    d.select("alpha");
    assert_eq!(d.enabled("alpha"), [""; 0]);

    // The example: enable, open, run, and the other project does not change.
    d.toggle("system-info", true);
    assert_eq!(d.eval(View::Panel, "1"), None, "enabling must not run addon code");
    let clicked = Instant::now();
    d.page("system-info");
    let current = "document.querySelector('#sections [aria-current=true]').textContent";
    d.until(View::Host, current, "System info");
    d.until(View::Panel, "document.querySelector('button')?.textContent", "Show system info");
    println!("open to panel: {} ms", clicked.elapsed().as_millis());
    let clicked = Instant::now();
    d.click(View::Panel, "button");
    d.until(View::Panel, "document.querySelector('button').textContent", "Refresh");
    println!("action to result: {} ms", clicked.elapsed().as_millis());
    let uname = Command::new("uname").arg("-srm").output().unwrap().stdout;
    d.until(
        View::Panel,
        "document.querySelector('output').textContent",
        String::from_utf8(uname).unwrap().trim(),
    );
    assert_eq!(d.enabled("beta"), [""; 0]);
    if let Ok(seconds) = std::env::var("SW8_FLOW_HOLD") {
        println!("pid {} shows the result", std::process::id());
        thread::sleep(Duration::from_secs(seconds.parse().unwrap()));
    }

    // Another project drops the panel. Removal does too.
    d.select("beta");
    d.until_closed();
    d.until(View::Host, "document.querySelector('[data-addon=system-info] input').checked", "false");
    d.select("alpha");
    d.page("system-info");
    d.until(View::Panel, "document.querySelector('button')?.textContent", "Show system info");
    d.toggle("system-info", false);
    d.until_closed();

    // A panel reaches no network, no other page and no host command.
    d.toggle("probe", true);
    let open_probe = || {
        d.page("probe");
        d.until(View::Panel, "document.getElementById('root')?.textContent", "ready");
    };
    open_probe();
    let web = TcpListener::bind("127.0.0.1:0").unwrap();
    web.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", web.local_addr().unwrap());
    d.eval(
        View::Panel,
        &format!("fetch('{url}').then(() => root.title = 'got', () => root.title = 'refused')"),
    );
    d.until(View::Panel, "document.getElementById('root').title", "refused");
    d.eval(View::Panel, &format!("new Image().src = '{url}'"));
    d.eval(View::Panel, &format!("window.open('{url}')"));
    d.eval(View::Panel, &format!("location.href = '{url}'"));
    d.eval(
        View::Panel,
        r#"window.ipc.postMessage('{"do":"enable","project":"x","addon":"system-info","on":true}')"#,
    );
    d.eval(View::Panel, "start('--help')");
    d.until(View::Panel, "document.getElementById('root').textContent.startsWith('error ')", "true");
    thread::sleep(Duration::from_millis(500));
    assert!(web.accept().is_err(), "the panel reached the network");
    d.until(View::Panel, "location.href", "addon://panel/");
    assert_eq!(d.enabled("alpha"), ["probe"]);

    // Actions of a page run at the same time. The client would refuse a seventh, so the page holds it back.
    d.eval(
        View::Panel,
        "Promise.allSettled(Array.from({ length: 8 }, () => runAction('count'))).then((all) => \
         root.title = all.filter((r) => r.status === 'fulfilled').length)",
    );
    d.until(View::Panel, "document.getElementById('root').title", "8");
    assert_eq!(std::fs::read_to_string(dir.join("alpha/count")).unwrap(), "x\n".repeat(8));

    // The web view shows a file that the client reads with an action. The file manager is offered for
    // a project on this computer.
    d.eval(
        View::Panel,
        "Object.assign(new Image(), { onload() { root.title = `dot ${this.naturalWidth}`; }, \
         onerror() { root.title = 'no dot'; }, src: partUrl('part', {}, 'image/png') })",
    );
    d.until(View::Panel, "document.getElementById('root').title", "dot 1");
    assert_eq!(d.eval(View::Panel, "reveal.title").unwrap(), "Show in Finder");
    vs_code(d, dir);

    // The large picture stands in the window's page, so the panel leaves its place until it closes.
    // A covered window draws nothing, so its page does not see the place of the panel change.
    d.eval(View::Host, "area()");
    until_panel(d, true);
    d.eval(View::Panel, "picture({ url: partUrl('part', {}, 'image/png'), name: 'dot.png' })");
    d.until(View::Host, "document.querySelector('#picture img').naturalWidth", "1");
    until_panel(d, false);
    assert!(panel_stands(d).1, "Escape closes it");
    d.eval(View::Host, "document.getElementById('picture').close()");
    until_panel(d, true);

    // A link opens the browser only for an address of the web, and a file on the page of another addon.
    d.eval(View::Panel, "['file:///etc/hosts', '-a x', 'https://a.example/ü b'].forEach(browse)");
    let opened = || std::fs::read_to_string(dir.join("opened")).unwrap_or_default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !opened().contains("https://a.example/%C3%BC%20b") {
        assert!(Instant::now() < deadline, "{}", opened());
        thread::sleep(Duration::from_millis(5));
    }
    assert!(!opened().contains("hosts") && !opened().contains("-a x"));
    d.eval(View::Panel, "openIn('nothing', 'a.md').then((opens) => root.title = `there: ${opens}`)");
    d.until(View::Panel, "document.getElementById('root').title", "there: false");
    let twin = dir.join("twin");
    std::fs::create_dir_all(twin.join("ui")).unwrap();
    let marks = "manifest_version = 15\nattention = \"wait\"";
    let wait =
        "[[actions]]\nid = \"wait\"\ntitle = \"Wait\"\ncommand = [\"sh\", \"-c\", \"cat wait.json\"]\n";
    let manifest = PROBE_MANIFEST.replace("\"probe\"", "\"twin\"");
    std::fs::write(twin.join("sw8shop-addon.toml"), format!("{marks}{manifest}{wait}")).unwrap();
    // Nobody knows the agent, so it does not count.
    let nobody = r#"{"agents":["00000000-0000-0000-0000-000000000001"],"text":"Is this your vault?"}"#;
    std::fs::write(dir.join("alpha/wait.json"), nobody).unwrap();
    std::fs::write(twin.join("ui/mod.json"), r#"{"title":"Twin"}"#).unwrap();
    std::fs::write(twin.join("ui/main.js"), PROBE_UI).unwrap();
    sw8shop(bin, &["addon", "install", "--yes", twin.to_str().unwrap()]);
    sw8shop(bin, &["addon", "enable", "twin", "--project", "alpha"]);
    let mark = "[document.querySelector('[data-page=twin]:has(.decide):not(:has(.count))')?.ariaLabel, \
                document.querySelector('.group[data-project=alpha] .count')].join()";
    d.until(View::Host, mark, "Twin: Is this your vault?,");
    let root = "document.getElementById('root')?.textContent";
    for (path, page) in [("docs/a b.md", "twin"), ("c.md", "twin")] {
        d.eval(View::Panel, &format!("openIn('{page}', '{path}')"));
        d.until(View::Panel, root, &format!("opens {path}"));
    }
    d.until(View::Host, "document.querySelector('[data-page=twin]').ariaCurrent", "true");
    d.page("probe");
    d.until(View::Panel, root, "ready");
    sw8shop(bin, &["addon", "disable", "twin", "--project", "alpha"]);
    d.until(View::Host, "!!document.querySelector('[data-page=twin]')", "false");

    // A result that comes late does not reach the next panel, which has the same call number.
    d.eval(View::Panel, "start('late')");
    d.select("beta");
    d.until_closed();
    d.select("alpha");
    open_probe();
    d.eval(View::Panel, "start('later')");
    d.until(View::Panel, "document.getElementById('root').textContent.trim()", "ok later");
    assert!(dir.join("alpha/ran").exists(), "the first action ran, in the folder of its project");

    // A removal waits for the running action. Another project is usable meanwhile.
    d.eval(View::Panel, "start('later')");
    thread::sleep(Duration::from_millis(300));
    d.click(View::Host, "[data-addon=probe] input");
    let waits = "document.querySelector('[data-addon=probe] input').disabled";
    let locked = "document.querySelectorAll('[data-addon=probe] :is(input, button):disabled').length";
    d.until(View::Host, locked, "1");
    let clicked = Instant::now();
    d.select("beta");
    assert!(clicked.elapsed() < Duration::from_secs(1), "another project waited: {:?}", clicked.elapsed());
    d.until(View::Host, waits, "false");
    d.select("alpha");
    d.until(View::Host, waits, "true");
    d.until(View::Host, waits, "false");
    d.until(View::Host, "!!document.querySelector('[data-page=probe]')", "false");
    assert_eq!(d.enabled("alpha"), [""; 0]);
    d.toggle("probe", true);
    open_probe();

    lap("panels");
    versions(d, bin, dir);
    lap("versions");

    // The choices survive a restart of the daemon, and the window shows when there is none.
    sw8shop(bin, &["daemon", "stop"]);
    d.click(View::Host, "#refresh");
    d.until(View::Host, "document.getElementById('error').hidden", "false");
    sw8shop(bin, &["project", "ls"]);
    d.click(View::Host, "#refresh");
    d.until(View::Host, "document.getElementById('error').hidden", "true");
    assert_eq!(d.enabled("alpha"), ["probe"]);
    assert_eq!(d.enabled("beta"), [""; 0]);

    // Another client removes the addon: the daemon refuses the open panel, and it closes.
    sw8shop(bin, &["addon", "disable", "probe", "--project", "alpha"]);
    d.eval(View::Panel, "start('late')");
    d.until_closed();

    lap("daemon restart");
    terminals(d, dir);
    lap("terminals");
    arrived(d, dir);
    lap("arrived");
    creates(d, dir, bin);
    lap("creates");
    opens_only_projects(d, dir);
    lap("opens only projects");
    calls(d, dir);
    lap("calls");
    policy(d);
}

/// A microphone and a connection without any sound. `open` counts the microphones.
const SOUND: &str = r#"(() => {
  const fake = window.fake = { open: 0, peers: [], answer: "" };
  const getUserMedia = async () => {
    const track = { enabled: true, stop() { if (!this.over) fake.open--; this.over = true; } };
    fake.open++;
    return { getTracks: () => [track], getAudioTracks: () => [track] };
  };
  // WebKit gives it only to a program whose Info.plist has the text about the microphone.
  Object.defineProperty(navigator, "mediaDevices", { value: { getUserMedia } });
  window.RTCPeerConnection = class {
    connectionState = "new";
    iceGatheringState = "complete";
    constructor() { fake.peers.push(this); }
    addTrack() {}
    createDataChannel() {}
    async createOffer() { return { type: "offer", sdp: `offer ${fake.peers.length}` }; }
    async setLocalDescription(offer) { this.localDescription = offer; }
    async setRemoteDescription({ sdp }) { fake.answer = sdp; this.is("connected"); }
    async getStats() { return new Map(); }
    getReceivers() { return [{}]; }
    is(state) { this.connectionState = state; this.onconnectionstatechange(); }
    close() { this.connectionState = "closed"; }
  };
  return true;
})()"#;

/// The user calls an agent. No provider and no sound: the robot of the daemon's tests answers.
fn calls(d: &Driver, dir: &Path) {
    let cli = |args: &[&str]| json(&d.bin, None, args);
    let addon = dir.join("caller");
    copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/sw8shop/tests/robot"), &addon);
    let manifest = addon.join("sw8shop-addon.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let text = text
        .replace("id = \"robot\"", "id = \"caller\"")
        .replace("manifest_version = 9", "manifest_version = 10")
        .replace("plan = true", "plan = true\nchat = \"alone\"\ncalls = \"Nobody hears you.\"");
    std::fs::write(&manifest, text).unwrap();
    cli(&["addon", "install", "--yes", addon.to_str().unwrap()]);
    cli(&["project", "create", "talks", "--path", dir.join("talks").to_str().unwrap()]);
    cli(&["addon", "enable", "caller", "--project", "talks"]);
    cli(&["project", "on", "talks"]);
    cli(&["agent", "add", "eve", "--project", "talks", "--provider", "caller"]);
    let call = || cli(&["agent", "ls", "--project", "talks"])[0]["call"].clone();
    open_project(d, &dir.join("talks"));
    d.eval(View::Host, SOUND);

    let button = "#controls .to-call:not(:disabled)";
    let ready = format!("!!document.querySelector('{button}')");
    d.until(View::Host, &ready, "true");
    // A stopped agent with a chat keeps it in view, with Start in the place of the message box.
    cli(&["agent", "stop", "eve"]);
    let rests = "[document.querySelector('#stopped p')?.textContent, document.getElementById('log').hidden, document.getElementById('composer').hidden].join()";
    d.until(View::Host, rests, "eve is stopped.,false,true");
    d.click(View::Host, "#stopped .strong");
    d.until(View::Host, rests, ",false,false");
    // In its terminal it has no call.
    cli(&["agent", "mode", "eve", "terminal", "--project", "talks"]);
    d.until(
        View::Host,
        "document.querySelector('#controls .to-call')?.title",
        "eve is in its terminal. Go back to its chat to call it.",
    );
    d.until(View::Host, &ready, "false");
    cli(&["agent", "mode", "eve", "structured", "--project", "talks"]);
    d.until(View::Host, &ready, "true");
    // A file that only the page has goes in more than one piece, waits in the box and leaves with the message.
    d.eval(View::Host, "['big.bin', 'b', 'c', 'd'].forEach((name) => copyFile(new File([new Uint8Array(1500000).fill(7)], name)))");
    // They stand in the order in which they were added.
    d.until(
        View::Host,
        "[...document.querySelectorAll('.composer-files .ready b')].map((b) => b.textContent).join()",
        "big.bin,b,c,d",
    );
    let folder = dir.join("talks/.sw8shop/files");
    let inside = |folder: &Path| std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path());
    let agent = inside(&folder).find(|path| path.is_dir()).unwrap();
    let copy = inside(&agent).map(|file| file.join("big.bin")).find(|file| file.exists()).unwrap();
    assert_eq!(std::fs::read(copy).unwrap(), vec![7; 1_500_000]);
    d.click(View::Host, "#composer .composer-send:not(:disabled)");
    d.until(View::Host, "document.querySelector('#items .user .tile b')?.textContent", "big.bin");
    d.until(View::Host, "document.querySelectorAll('.composer-files .one').length", "0");
    d.until(View::Host, &ready, "true");
    d.click(View::Host, button);
    let now = "[fake.answer, fake.open, document.querySelector('#call .words')?.textContent, document.getElementById('call').hidden].join()";
    d.until(View::Host, now, "answer to offer 1,1,Listening,false");
    assert!(call().is_string());
    d.until(View::Host, "!!document.querySelector('#side .handset')", "true");

    // The sound breaks off, and the call goes on with a new connection and the same microphone.
    d.eval(View::Host, "fake.peers[0].is('failed')");
    d.until(View::Host, now, "answer to offer 2,1,Listening,false");
    assert_eq!(d.eval(View::Host, "fake.peers[0].connectionState").unwrap(), "closed");

    d.click(View::Host, "#call .hang");
    let closed =
        "[fake.open, fake.peers.at(-1).connectionState, document.getElementById('call').hidden].join()";
    d.until(View::Host, closed, "0,closed,true");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !call().is_null() {
        assert!(Instant::now() < deadline, "the daemon still has the call");
        thread::sleep(Duration::from_millis(20));
    }

    d.until(View::Host, &ready, "true");
    d.click(View::Host, button);
    d.until(View::Host, now, "answer to offer 3,1,Listening,false");
    cli(&["agent", "stop", "eve", "--project", "talks"]);
    d.until(View::Host, "[fake.open, fake.peers.at(-1).connectionState, document.querySelector('#call .reason')?.textContent].join()", "0,closed,The agent stopped.");
    d.until(View::Host, "!!document.querySelector('#side .handset')", "false");
    d.click(View::Host, "#call .acts button:last-child");
    d.until(View::Host, "document.getElementById('call').hidden", "true");
}

/// The official addons of that home come from a source that does not exist, never from sw8shop.com.
fn offline(home: &Path) {
    std::fs::create_dir_all(home.join("update")).unwrap();
    std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(home.join("update/url"), "file:///nonexistent/sw8-feed\n").unwrap();
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bin = std::env::var_os("SW8SHOP_BIN").expect("set SW8SHOP_BIN to the built sw8shop");
    let bin = std::path::absolute(PathBuf::from(bin)).unwrap();
    if std::env::var_os("SW8_FLOW_OTHER").is_some() {
        return OtherWindow::run(bin);
    }
    // Short: macOS limits a socket path to 103 bytes.
    let dir = PathBuf::from(format!("/tmp/sw8-app-{}", std::process::id()));
    for folder in ["alpha", "beta", "probe/ui", "robot", "bin"] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
    }
    std::fs::write(dir.join("probe/sw8shop-addon.toml"), PROBE_MANIFEST).unwrap();
    std::fs::write(dir.join("probe/ui/mod.json"), r#"{"title":"Probe"}"#).unwrap();
    std::fs::write(dir.join("probe/ui/main.js"), PROBE_UI).unwrap();
    std::fs::write(dir.join("robot/sw8shop-addon.toml"), ROBOT_MANIFEST).unwrap();
    for home in ["h", "b/h", "c/h"] {
        offline(&dir.join(home));
    }
    // Nothing of this leaves the computer.
    let port = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("SW8SHOP_DISCOVERY", format!("loopback:{port}"));
        std::env::set_var("SW8SHOP_HOME", dir.join("h"));
        // Of the agent that runs this test.
        std::env::remove_var("SW8SHOP_TERMINAL");
        // A pairing writes SSH keys in the home of the daemon's user.
        std::env::set_var("HOME", &dir);
        let path = std::env::var("PATH").unwrap();
        std::env::set_var("PATH", format!("{}:{path}", dir.join("bin").display()));
    }
    let hostname = format!("#!/bin/sh\necho {COMPUTER}\n");
    for (file, text) in [
        ("bin/ssh", SSH),
        ("bin/shell", SHELL),
        ("bin/hostname", &hostname),
        ("bin/open", OPEN),
        ("robot/robot", ROBOT),
    ] {
        let text = text.replace("$DIR", dir.to_str().unwrap()).replace("$BIN", bin.to_str().unwrap());
        std::fs::write(dir.join(file), text).unwrap();
        std::fs::set_permissions(dir.join(file), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let path = |p: PathBuf| p.to_str().unwrap().to_owned();
    sw8shop(&bin, &["project", "ls"]);
    let ready = catch_unwind(|| {
        for name in ["alpha", "beta"] {
            sw8shop(&bin, &["project", "create", name, "--path", &path(dir.join(name))]);
            sw8shop(&bin, &["project", "on", name]);
        }
        sw8shop(
            &bin,
            &["addon", "install", "--yes", &path(root.join("../crates/sw8shop/tests/system-info"))],
        );
        sw8shop(&bin, &["addon", "install", "--yes", &path(dir.join("probe"))]);
    });
    let finish = {
        let (bin, dir) = (bin.clone(), dir.clone());
        move |ok: bool| {
            sw8shop(&bin, &["daemon", "stop"]);
            std::fs::remove_dir_all(&dir).unwrap();
            println!("flow: {}", if ok { "ok" } else { "FAILED" });
            std::process::exit(if ok { 0 } else { 1 });
        }
    };
    if ready.is_err() {
        finish(false);
    }
    let started = Instant::now();
    sw8_app::run(Home::from_env().unwrap(), bin.clone(), move |app| {
        thread::spawn(move || {
            let driver = Driver { app, bin: bin.clone() };
            let done = catch_unwind(AssertUnwindSafe(|| flow(&driver, started, &bin, &dir)));
            finish(done.is_ok());
        });
    })
    .unwrap();
}
