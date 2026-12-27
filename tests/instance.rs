//! One sw8shop instance in its own home, driven through the CLI.

use crate::{Journal, Pty, TempDir, alive, kill, wait_for};
use serde::de::DeserializeOwned;
use std::{
    env::consts::EXE_EXTENSION,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use sw8_protocol::{Home, Size, client};

/// The built application: `SW8SHOP_BIN`, or the one next to this test's `deps` folder.
pub fn sw8shop() -> PathBuf {
    let bin = std::env::var_os("SW8SHOP_BIN")
        .map_or_else(|| target_dir().join("sw8shop").with_extension(EXE_EXTENSION), PathBuf::from);
    assert!(bin.exists(), "{} does not exist. Run `cargo build` first.", bin.display());
    bin
}

fn fake_agent() -> PathBuf {
    target_dir().join("fake-agent").with_extension(EXE_EXTENSION)
}

fn target_dir() -> PathBuf {
    let test = std::env::current_exe().unwrap();
    test.parent().and_then(Path::parent).expect("the test is in target/<profile>/deps").into()
}

/// Drop kills every process of this instance and removes its home.
pub struct Instance {
    dir: TempDir,
}

impl Instance {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Instance {
        let dir = TempDir::new();
        // Each daemon looks for an update, and a test must not ask the public source.
        std::fs::create_dir(dir.0.join("update")).unwrap();
        std::fs::write(dir.0.join("update/url"), "file:///no-source").unwrap();
        // Else a notice tells of the logins in this user's own ~/.ssh.
        std::fs::write(dir.0.join("told-logins"), "").unwrap();
        Instance { dir }
    }

    pub fn home(&self) -> Home {
        Home(self.dir.0.clone())
    }

    pub fn journal(&self) -> Journal {
        Journal(self.dir.0.join("journal"))
    }

    /// The daemon and what it started. Windows shows no process the environment of another one.
    #[cfg(windows)]
    pub fn processes(&self) -> Vec<(u32, String)> {
        let out = self.run(&["daemon", "status", "--json"]);
        let Ok(daemon) = serde_json::from_slice::<client::Daemon>(&out.stdout) else { return vec![] };
        let all = sw8_platform::processes().unwrap();
        let below = sw8_platform::below(daemon.pid, &all).into_iter().map(|p| (p.pid, p.command));
        [(daemon.pid, "the daemon".into())].into_iter().chain(below).collect()
    }

    /// Every process whose command line or environment names this home, as (pid, command line).
    /// This is the operating system's view and does not ask sw8shop. `ps` hides the environment of
    /// system programs, so a `/bin/sh` is only found by its arguments.
    #[cfg(unix)]
    pub fn processes(&self) -> Vec<(u32, String)> {
        let out = Command::new("/bin/ps").args(["-axEww", "-o", "pid=,command="]).output().expect("run ps");
        let home = self.dir.0.to_str().unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| l.contains(home))
            .map(|l| {
                let (pid, command) = l.trim_start().split_once(' ').unwrap();
                (pid.parse().unwrap(), command.chars().take(160).collect())
            })
            .collect()
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(sw8shop());
        // In a terminal of sw8shop or over SSH a command would not start the daemon of this test.
        cmd.args(args)
            .env("SW8SHOP_HOME", &self.dir.0)
            .env_remove("SW8SHOP_TERMINAL")
            .env_remove("SSH_CONNECTION");
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run sw8shop")
    }

    /// Runs a command that must succeed.
    pub fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(out.status.success(), "sw8shop {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// Runs a command that must succeed, and reads the JSON that it prints. `--json` goes directly
    /// after the subcommand, because `start` takes everything after `--`.
    pub fn json<T: DeserializeOwned>(&self, args: &[&str]) -> T {
        let end = args.iter().position(|a| *a == "--").unwrap_or(args.len());
        let args = [&args[..end], &["--json"], &args[end..]].concat();
        let out = self.ok(&args);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("sw8shop {args:?} printed {out:?}: {e}"))
    }

    pub fn daemon(&self) -> client::Daemon {
        self.json(&["daemon", "status"])
    }

    /// `kill -9` for the daemon.
    pub fn crash(&self) {
        let pid = self.daemon().pid;
        kill(pid);
        wait_for("the daemon is dead", || (!alive(pid)).then_some(()));
    }

    pub fn terminals(&self) -> Vec<client::Terminal> {
        self.json(&["terminal", "ls"])
    }

    pub fn project(&self, name: &str) -> client::Project {
        let all: Vec<client::Project> = self.json(&["project", "ls"]);
        all.into_iter().find(|p| p.name == name).expect("the project")
    }

    /// A request as the window sends it, and its answer or the code of its error.
    pub fn window(&self, request: &client::Request) -> Result<client::Reply, String> {
        let mut wire = crate::Wire::connect(&self.home().daemon_socket());
        wire.send(&client::Hello::default());
        let _: client::Reply = wire.message();
        wire.send(request);
        match wire.message() {
            client::Reply::Error(e) => Err(serde_json::to_value(e.code).unwrap().as_str().unwrap().into()),
            reply => Ok(reply),
        }
    }

    /// The panel of an addon in a project as the window asks for it, or the code of the error.
    pub fn panel(&self, project: &str, addon: &str) -> Result<client::AddonUi, String> {
        let project = self.project(project).id;
        match self.window(&client::Request::AddonUi { project: Some(project), addon: addon.into() })? {
            client::Reply::AddonUi(ui) => Ok(ui),
            other => panic!("{other:?}"),
        }
    }

    /// The ids of the addons of a project.
    pub fn addons(&self, project: &str) -> Vec<String> {
        let all: Vec<client::AddonSelection> = self.json(&["addon", "ls", "--project", project]);
        all.into_iter().map(|s| s.id).collect()
    }

    /// The only live terminal.
    pub fn terminal(&self) -> client::Terminal {
        let mut all = self.terminals();
        assert_eq!(all.len(), 1, "{all:?}");
        all.remove(0)
    }

    /// Creates a project and starts the fake agent in it.
    pub fn start_fake_agent(&self, tick_ms: u64) -> client::Terminal {
        self.start_fake_agent_with(tick_ms, &[])
    }

    pub fn start_fake_agent_with(&self, tick_ms: u64, options: &[&str]) -> client::Terminal {
        let root = self.dir.0.join("project");
        std::fs::create_dir_all(&root).unwrap();
        // A second fake agent goes into the same project.
        if !root.join(".sw8shop").exists() {
            let project: client::Project =
                self.json(&["project", "create", "demo", "--path", root.to_str().unwrap()]);
            assert_eq!(project.name, "demo");
        }
        self.ok(&["project", "on", "demo"]);
        let (agent, journal, tick) = (fake_agent(), self.journal().0, tick_ms.to_string());
        let (agent, journal) = (agent.to_str().unwrap(), journal.to_str().unwrap());
        let command =
            ["terminal", "start", "--project", "demo", "--", agent, "--tick-ms", &tick, "--journal", journal];
        self.json(&[&command, options].concat())
    }

    /// An interactive `sw8shop terminal attach` in its own PTY, which answers queries like a real window.
    pub fn attach(&self, terminal: &client::Terminal, options: &[&str]) -> Pty {
        let id = terminal.id.to_string();
        let args = [&["terminal", "attach", &id], options].concat();
        let home = self.dir.0.to_str().unwrap();
        Pty::window(&sw8shop(), &args, &[("SW8SHOP_HOME", home)], Size { cols: 80, rows: 24 })
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // Again until nothing is left: a process can start a child between `ps` and the kill.
        for _ in 0..20 {
            let left = self.processes();
            if left.is_empty() {
                break;
            }
            for (pid, _) in left {
                kill(pid);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
