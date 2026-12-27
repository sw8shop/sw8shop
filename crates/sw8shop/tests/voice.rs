//! A call to an agent whose voice comes from another addon, as from another computer: through `peer serve`,
//! `CallSound` and the relay, only on 127.0.0.1. The packets are the orders of a fake voice.
//! Its programs are scripts, so it runs on macOS only.
#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
};
use sw8_protocol::{
    client::{Agent, Chat, Hello, Reply, Request},
    frame::{self, Frame, Kind},
    peer,
    sound::Got,
};
use sw8_tests::{Instance, KillOnDrop, code, wait_for};
use uuid::Uuid;

const ROBOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/robot");

const MANIFEST: &str = r#"
id = "voice"
name = "Voice"
version = "1.0.0"
manifest_version = 11

[dictation]
command = ["bin/voice"]
calls = "The sound stays here."
"#;

/// A packet is a line of the program, without the id of the call. The lines for it go back as packets.
const VOICE: &str = r#"#!/usr/bin/python3
import json, os, socket, struct, sys, threading, time
if sys.argv[1] == 'check':
    missing = os.path.exists(os.environ['SW8SHOP_HOME'] + '/no-voice')
    print(json.dumps({'state': 'ready', 'calls': {'state': 'missing' if missing else 'ready', 'text': '1 GB'}})); sys.exit()
lock, link, there = threading.Lock(), None, None
def say(line):
    with lock: print(json.dumps(line), flush=True)
def packets(id, link):
    global there
    stream = link.makefile('rb')
    while head := stream.read(38):
        there = head[2:]
        order = json.loads(stream.read(struct.unpack('>H', head[:2])[0]))
        if order: say({**order, 'id': id})
for line in sys.stdin:
    heard = json.loads(line)
    if heard['type'] == 'call_start':
        link = socket.socket(socket.AF_UNIX); link.connect(heard['socket'])
        threading.Thread(target=packets, args=(heard['id'], link), daemon=True).start()
        say({'type': 'call_answer', 'id': heard['id'], 'answer': heard['addresses'][0], 'spoken': 'They hear you.', 'written': 'They read again.'})
    elif there and link:
        packet = line.strip().encode()
        try: link.sendall(struct.pack('>H', len(packet)) + there + packet)
        except OSError: pass
        # As sound comes: of many packets at once, the oldest are dropped.
        time.sleep(0.02)
    if heard['type'] == 'call_end': open(os.environ['SW8SHOP_HOME'] + '/hung-up', 'w').close()
"#;

fn install(sw8: &Instance, from: &Path) {
    sw8.ok(&["addon", "install", "--yes", from.to_str().unwrap()]);
    let id = from.file_name().unwrap().to_str().unwrap();
    sw8.ok(&["addon", "enable", id, "--project", "a"]);
}

/// A connection for the sound, as ssh starts it.
struct Sound(Child, #[allow(dead_code)] KillOnDrop);

impl Sound {
    fn open(sw8: &Instance, request: &Request) -> Sound {
        let mut serve = Command::new(env!("CARGO_BIN_EXE_sw8shop"));
        serve.args(["peer", "serve"]).env("SW8SHOP_HOME", &sw8.home().0);
        let serve = serve.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let end = KillOnDrop(serve.id());
        let mut sound = Sound(serve, end);
        sound.write(&Frame::json(&peer::Hello { protocol: peer::PEER_PROTOCOL, to: None }));
        assert!(matches!(sound.read().parse(), Ok(peer::Answer::Welcome { .. })));
        sound.write(&Frame::json(&Hello::default()));
        assert!(matches!(sound.read().parse(), Ok(Reply::Daemon(_))));
        sound.write(&Frame::json(request));
        assert_eq!(sound.read().parse::<Reply>().unwrap(), Reply::Done);
        sound
    }
    fn write(&mut self, frame: &Frame) {
        frame::write(self.0.stdin.as_mut().unwrap(), frame).unwrap();
    }
    fn read(&mut self) -> Frame {
        frame::read(self.0.stdout.as_mut().unwrap()).unwrap().expect("closed")
    }
    fn packet(&mut self, order: Value) {
        self.write(&Frame { kind: Kind::Bytes, payload: order.to_string().into_bytes() });
    }
    /// The lines for the voice until one of this type and state, and the last count of our packets.
    fn hears(&mut self, kind: &str, state: Option<&str>) -> (Vec<Value>, u64) {
        let (mut all, mut got, mut came) = (vec![], 0, 0);
        loop {
            let frame = self.read();
            if frame.kind != Kind::Bytes {
                got = frame.parse::<Got>().unwrap().packets;
                continue;
            }
            came += 1;
            self.write(&Frame::json(&Got { packets: came }));
            let line: Value = serde_json::from_slice(&frame.payload).unwrap();
            let found = line["type"] == kind && state.is_none_or(|state| line["state"] == state);
            all.push(line);
            if found {
                return (all, got);
            }
        }
    }
}

#[test]
fn an_addon_gives_an_agent_a_voice_through_a_connection_from_another_computer() {
    let sw8 = Instance::new();
    let home = sw8.home().0.clone();
    let folder = home.join("a");
    fs::create_dir_all(&folder).unwrap();
    sw8.ok(&["project", "create", "a", "--path", folder.to_str().unwrap()]);
    sw8.ok(&["project", "on", "a"]);
    let robot = home.join("robot");
    assert!(Command::new("/bin/cp").arg("-R").arg(ROBOT).arg(&robot).status().unwrap().success());
    let manifest = robot.join("sw8shop-addon.toml");
    let text = fs::read_to_string(&manifest).unwrap().replace("plan = true", "plan = true\nchat = \"alone\"");
    fs::write(&manifest, text.split("[dictation]").next().unwrap()).unwrap();
    install(&sw8, &robot);
    let voice = home.join("voice");
    fs::create_dir_all(voice.join("bin")).unwrap();
    fs::write(voice.join("sw8shop-addon.toml"), MANIFEST).unwrap();
    fs::write(voice.join("bin/voice"), VOICE).unwrap();
    fs::set_permissions(voice.join("bin/voice"), fs::Permissions::from_mode(0o755)).unwrap();

    let agent = sw8.json::<Agent>(&["agent", "add", "x", "--project", "a", "--provider", "robot"]).id;
    let now = || sw8.json::<Vec<Agent>>(&["agent", "ls"]).remove(0);
    assert_eq!(now().calls, None, "no voice in the project");
    install(&sw8, &voice);
    let unknown = now();
    assert_eq!(unknown.calls.as_deref(), Some("The sound stays here."));
    assert_eq!(unknown.calls_need.as_deref(), Some("voice"), "nobody asked the voice yet");
    wait_for("the daemon asks the voice", || now().calls_need.is_none().then_some(()));
    let chat = || match sw8.window(&Request::ChatRead { agent, after: None }) {
        Ok(Reply::Chat(chat)) => chat,
        other => panic!("{other:?}"),
    };
    let start =
        |id| sw8.window(&Request::CallStart { agent, id: Uuid::from_u128(id), offer: "offer".into() });

    fs::write(home.join("no-voice"), "").unwrap();
    chat();
    assert_eq!(now().calls_need.as_deref(), Some("voice"));
    assert_eq!(start(1), Err("not_ready".into()));
    fs::remove_file(home.join("no-voice")).unwrap();
    chat();
    assert_eq!(now().calls_need, None);

    let Ok(Reply::CallAnswer { answer }) = start(2) else { panic!("no answer") };
    assert!(answer.starts_with("127.0.0.1:"), "{answer}");
    let id = Uuid::from_u128(2);
    let mut sound = Sound::open(&sw8, &Request::CallSound { agent, id });
    let sent = || fs::read_to_string(folder.join("sent")).unwrap_or_default();
    let shown = |chat: &Chat| {
        let said = chat.items.iter().filter(|item| item.kind == "user");
        said.map(|item| (item.text.clone(), item.spoken)).collect::<Vec<_>>()
    };

    sound.packet(json!({"type": "call_said", "text": "hello", "note": "They heard half."}));
    let (lines, got) = sound.hears("call_turn", Some("done"));
    assert_eq!(got, 1);
    let texts = lines.iter().filter_map(|line| line["text"].as_str()).collect::<String>();
    assert!(texts.contains("You said: ") && texts.ends_with("hello"), "{lines:?}");
    assert!(lines.iter().all(|line| line["turn"] == 1), "{lines:?}");
    let note = "<sw8shop-note>\nThey hear you.\nThey heard half.\n</sw8shop-note>\n\nhello\n";
    assert_eq!(sent(), note);
    assert_eq!(shown(&chat()), [("hello".into(), true)]);

    // The CLI has not taken the first part when the user goes on.
    sound.packet(json!({"type": "call_said", "text": "later"}));
    sound.hears("call_turn", Some("working"));
    sound.packet(json!({"type": "call_more", "text": "now", "both": "soon or now"}));
    sound.hears("call_turn", Some("done"));
    assert_eq!(sent(), format!("{note}soon or now\n"));

    // The rest of an old answer keeps its turn, so the voice does not speak it after the interruption.
    sound.packet(json!({"type": "call_said", "text": "long"}));
    let (lines, _) = sound.hears("call_text", None);
    let old = lines.last().unwrap()["turn"].as_u64().unwrap();
    sound.packet(json!({"type": "call_said", "text": "stop"}));
    let (lines, _) = sound.hears("call_turn", Some("done"));
    let turn = |text: &str| {
        let mut texts = lines.iter().filter(|line| line["text"].as_str().is_some_and(|t| t.contains(text)));
        texts.next().unwrap_or_else(|| panic!("{lines:?}"))["turn"].as_u64().unwrap()
    };
    assert_eq!((turn("and ends"), turn("said: ")), (old, old + 1), "{lines:?}");

    assert_eq!(sw8.window(&Request::CallEnd { agent, id }), Ok(Reply::Done));
    wait_for("the end of the sound", || sound.0.try_wait().unwrap());
    wait_for("the end at the voice", || home.join("hung-up").exists().then_some(()));
    let sockets = || fs::read_dir(home.join("run")).unwrap().flatten();
    assert!(!sockets().any(|file| file.path().extension().is_some_and(|e| e == "call")));

    sw8.ok(&["agent", "prompt", "x", "bye", "--project", "a"]);
    let after = "<sw8shop-note>\nThey read again.\n</sw8shop-note>\n\n";
    wait_for("the next message", || sent().contains(after).then_some(()));
    assert!(!shown(&chat()).last().unwrap().0.contains("note"));
    let hidden = sw8.run(&["--json", "agent", "prompt", "x", "<sw8shop-note>\nx", "--project", "a"]);
    assert_eq!(code(&hidden), "invalid_request", "nobody else hides a text from the chat");
}
