//! One executable, two modes: CLI and daemon.

use anyhow::{Context, bail};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::{
    fs,
    io::{self, ErrorKind, IsTerminal, Read},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};
use sw8_platform::UnixStream;
use sw8_protocol::{
    DraftId, Exit, Home, ProjectId, Size, TerminalId,
    client::{
        self, AgentState, AttachMode, CliState, CliWhen, Error, ErrorCode, Hello, HelloFrom, Reply, Request,
    },
    frame::{self, Frame},
};
use sw8_terminal::AttachEnd;

mod allow;
mod firewall;
mod install;
mod secret;

/// The exit code of `daemon run` when another daemon has the home. A start on demand then waits for
/// that one: two commands can start one at the same time.
const ANOTHER_DAEMON: u8 = 3;
const FOR_AGENTS: &str =
    "Agents: skip this if the sw8shop skill is in your context. Otherwise run: sw8shop --skill";

const START: &str = "\
Start a project:
  sw8shop project create NAME [--path FOLDER]   Make it, off. FOLDER may hold a repository already
  sw8shop addon ls                              The addons on this computer
  sw8shop addon install ADDON                   Install an official one, see: sw8shop addon ls --official
  sw8shop addon enable ADDON --project NAME     Enable one. Agents run on an addon such as claude or codex
  sw8shop agent add AGENT --provider ADDON --project NAME
  sw8shop project on NAME                       Start its agents. They wait for their tasks

Another computer:
  ssh HOST .local/bin/sw8shop COMMAND           Any command, there. See: sw8shop machine find";

fn version() -> &'static str {
    match sw8_protocol::own_build() {
        true => concat!(env!("CARGO_PKG_VERSION"), " (own build)"),
        false => env!("CARGO_PKG_VERSION"),
    }
}

#[derive(Parser)]
#[command(name = "sw8shop", version = version(), about = "Manage CLI coding agents across machines", after_help = START)]
struct Cli {
    /// Print the skill that teaches an agent sw8shop, or with `draft` the one of a draft's setup agent
    #[arg(long, value_name = "SKILL")]
    skill: Option<Option<Skill>>,
    /// Print JSON, also for errors
    #[arg(long, global = true)]
    json: bool,
    /// The project of the command. An agent names another project than its own only here, in front
    // Under a name of its own: clap fills this one from the `--project` of `agent` otherwise.
    #[arg(long = "project", value_name = "PROJECT")]
    in_front: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::ValueEnum, Clone, Copy)]
enum Mode {
    Terminal,
    Structured,
}

#[derive(clap::ValueEnum, Clone)]
enum Skill {
    Draft,
}

/// Every help ends with the line for agents.
fn for_agents(command: clap::Command) -> clap::Command {
    let help = match command.get_after_help() {
        Some(help) => format!("{help}\n\n{FOR_AGENTS}"),
        None => FOR_AGENTS.into(),
    };
    command.after_help(help).mut_subcommands(for_agents)
}

#[derive(Subcommand)]
enum Command {
    /// Control the daemon of this machine
    #[command(subcommand)]
    Daemon(Daemon),
    /// Create, open, list, switch and delete projects
    #[command(subcommand)]
    Project(Project),
    /// Install addons and enable them for a project
    #[command(subcommand)]
    Addon(Addon),
    /// Add, start, list and message the agents of a project
    Agent {
        /// Name or id. Without it the project of the current folder
        #[arg(long, global = true)]
        project: Option<String>,
        #[command(subcommand)]
        command: Agent,
    },
    /// For the setup agent of a draft, which the window starts: propose the project
    #[command(subcommand, hide = true)]
    Draft(Draft),
    #[command(hide = true)]
    /// Use the secrets of a project's Secret store
    ///
    /// A password or a value comes from a hidden prompt, or from stdin when that is no terminal, never
    /// from an argument. Whoever knows the vault password, the user or an agent, allows requests,
    /// switches a secret to session mode and deletes secrets. Only the user creates the vault.
    #[command(subcommand)]
    Secret(Secret),
    /// For the sw8shop of another computer
    #[command(subcommand, hide = true)]
    Peer(Peer),
    /// The other machines that this computer reaches with ssh
    ///
    /// A machine is a computer that runs sw8shop too, or an SSH host.
    #[command(subcommand)]
    Machine(Machine),
    /// Run commands in terminals of a project
    #[command(subcommand)]
    Terminal(Term),
    /// Send the user a notification
    ///
    /// It comes in every open window and phone app that is connected to this computer. With none open it waits, and the next one that opens gets it. From an agent, a click opens the
    /// agent. sw8shop itself sends one when an agent asks the user something and when an agent stops at a
    /// limit of its provider.
    Notify {
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        /// A picture: PNG, JPEG or GIF, at most 10 MB
        #[arg(long)]
        image: Option<PathBuf>,
    },
    /// Show the settings of this computer, or change one
    ///
    /// Without a NAME it shows all, with a NAME alone that one. --json always prints all.
    Settings {
        name: Option<Setting>,
        /// on or off. For projects-folder a path
        value: Option<String>,
    },
    /// Show how much of each limit of your accounts at the providers is used
    ///
    /// As the chats of agents on this computer told it last. What a CLI does not tell is unknown.
    Usage,
    /// Install the newest signed release and the newest official addons
    Update {
        /// Only look for a newer signed release, and say the result of the last update
        #[arg(long)]
        check: bool,
        /// Install it once no agent here works
        #[arg(long, conflicts_with = "check")]
        when_idle: bool,
        /// End the waiting of --when-idle
        #[arg(long, conflicts_with_all = ["check", "when_idle"])]
        cancel: bool,
    },
    /// Remove sw8shop from this computer
    ///
    /// This stops the daemon with every agent, and deletes the command and the app. The projects, and ~/.sw8shop with the settings and addons of this computer, stay. A new install goes on
    /// with them.
    // Windows has it in Installed apps: a program cannot delete itself there.
    #[cfg(not(windows))]
    Uninstall,
    /// Install the release unpacked in FOLDER, after its signature was checked. For the public installers
    /// and the daemon's update, so it is not in the help
    #[command(hide = true)]
    Install {
        folder: PathBuf,
        /// The output is the log of an update: its last line is `exit <code>`
        #[arg(long)]
        log: bool,
    },
}

#[derive(clap::ValueEnum, Clone, Copy, PartialEq)]
enum Setting {
    /// The window of this computer shows notifications
    Notifications,
    /// sw8shop announces this computer on the local network, and lists the others that do
    Discovery,
    /// The daemon starts when you log in to this computer, and the agents of projects that are on go on
    StartAtLogin,
    /// The daemon installs new releases by itself. It waits until the agents here are idle and no draft,
    /// terminal or addon page is open
    AutoUpdate,
    /// The folder of new projects. The projects that exist stay where they are
    ProjectsFolder,
}

#[derive(Subcommand)]
enum Term {
    /// Start a command in a new terminal of a project
    Start {
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
        /// Columns x rows
        #[arg(long, default_value = "80x24", value_parser = parse_size)]
        size: Size,
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
    /// List the live terminals. In a project's folder only those of that project
    Ls,
    /// Use a terminal from here. Ctrl-] detaches
    Attach {
        /// The id or a unique start of it
        id: String,
        #[command(flatten)]
        how: How,
    },
    /// End a terminal and everything in it. An agent ends with `agent stop`
    Kill {
        /// The id or a unique start of it
        id: String,
    },
}

#[derive(clap::Args)]
struct How {
    /// Only watch
    #[arg(long, conflicts_with = "take")]
    observe: bool,
    /// Take control from another client
    #[arg(long)]
    take: bool,
}

impl How {
    fn mode(&self) -> AttachMode {
        match (self.observe, self.take) {
            (true, _) => AttachMode::Observe,
            (_, true) => AttachMode::Take,
            _ => AttachMode::Control,
        }
    }
}

#[derive(Subcommand)]
enum Secret {
    /// Run a command once with a secret in its environment
    ///
    /// It runs after the user allowed it. Its output is printed with the value masked.
    Run {
        /// The secret, and the environment variable that holds it
        name: String,
        /// The variable holds the path of a file with the value, deleted after the command
        #[arg(long)]
        file: bool,
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Store a new secret. The value comes from a hidden prompt, or from stdin
    Add {
        /// The secret, and the environment variable that holds it
        name: String,
        /// ask: the user allows each command. session: the user allows an agent once, until its CLI
        /// session ends
        mode: String,
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
    /// Create the project's vault, as the user
    ///
    /// The password comes from a hidden prompt, or from stdin.
    Create {
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
    /// Use a vault that this computer does not know, as the user
    ///
    /// Whoever made the vault can read every secret that you add to it. Use it only if you made it, or if
    /// you trust the person who did. The vault password comes from a hidden prompt, or from stdin.
    Trust {
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
    /// Allow a request, with the vault password
    ///
    /// The password comes from a hidden prompt, or from stdin.
    Accept {
        /// The request's id, from `sw8shop secret ls`
        id: String,
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
    /// Deny a request
    Deny {
        /// The request's id, from `sw8shop secret ls`
        id: String,
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
    /// Change the mode of a secret
    ///
    /// Switching to session needs the vault password, from a hidden prompt or from stdin.
    Mode {
        name: String,
        /// ask or session
        mode: String,
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
    /// Delete a secret for good, with the vault password
    ///
    /// The password comes from a hidden prompt, or from stdin.
    Delete {
        name: String,
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
    /// List the secrets, the open requests and the newest uses, as JSON
    Ls {
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
}

#[derive(Subcommand)]
enum Daemon {
    /// Run in the foreground. Any command but `daemon stop` and `daemon status` starts it in the
    /// background when it does not run, except over SSH
    #[command(hide = true)]
    Run,
    /// Stop the daemon and every terminal in it
    Stop,
    /// Show the running daemon
    Status,
    /// Show if the firewall lets the sound of calls in directly
    ///
    /// Calls work without it, through the connection of the client, and can then sound worse.
    Firewall {
        /// If the firewall never asked, let it ask on the screen of this computer and wait up to 2 minutes
        #[arg(long)]
        ask: bool,
    },
    /// Hold the network sockets of a call. The daemon runs it
    #[command(hide = true)]
    Relay { socket: std::path::PathBuf },
}

#[derive(Subcommand)]
enum Project {
    /// Make a new project, off and without agents or addons
    Create {
        /// Its name. Without --path also the name of its new folder in the projects folder, see
        /// `settings projects-folder`
        name: String,
        /// Its folder instead. It may exist and hold files, such as a repository
        #[arg(long)]
        path: Option<String>,
    },
    /// Open an existing sw8shop project where it is
    ///
    /// For example one that was copied from another computer.
    Open { path: String },
    /// List the projects of this computer. `*` marks the one of the current folder
    Ls,
    /// List the conversations of a folder from outside sw8shop, newest first
    ///
    /// Those that Claude Code, Codex and others keep for it. `agent add --continue` takes one into the project of
    /// that folder.
    Conversations {
        /// Any folder, also without a project. Without it the current one
        #[arg(default_value = ".")]
        folder: String,
    },
    /// Show the settings of a project, or change one
    ///
    /// continue-after-limit: agents that a usage limit stopped go on by themselves after the reset. Only the
    /// user changes it.
    Settings {
        /// Only continue-after-limit
        #[arg(value_parser = ["continue-after-limit"])]
        name: Option<String>,
        /// on or off
        #[arg(value_parser = ["on", "off"])]
        value: Option<String>,
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
    /// Give the project another name
    ///
    /// Its folder keeps its name and place. Nothing restarts: a CLI that runs takes the new name at its next
    /// start.
    Rename {
        /// Name or id
        project: String,
        /// The new name
        name: String,
    },
    /// End everything in the project until it is on again
    ///
    /// Its agents and chats stay.
    Off {
        /// Name or id. Without it the project of the current folder
        project: Option<String>,
    },
    /// Turn the project on and start all its agents
    ///
    /// They wait for their tasks.
    On {
        /// Name or id. Without it the project of the current folder
        project: Option<String>,
    },
    /// End everything in the project and forget it on this computer
    ///
    /// Its chats stay, and its folder too without --trash.
    Delete {
        /// Name or id. Without it the project of the current folder
        project: Option<String>,
        /// Also move the project folder to the Trash
        #[arg(long)]
        trash: bool,
    },
}

#[derive(Subcommand)]
enum Draft {
    /// For the setup agent: show the user a proposal. The answer says what to fix
    Propose {
        /// The JSON of the proposal. Without it, stdin
        file: Option<PathBuf>,
    },
    /// Name the draft. From its setup agent, a name that the user gave stays. From anybody else, it is the
    /// user's name, which the proposal gets too, and an empty TITLE takes that name away
    Title {
        title: String,
        /// Without it, the draft of the setup agent that runs this
        #[arg(long)]
        draft: Option<DraftId>,
    },
    /// Print the saved version, maybe edited by the user, as JSON to revise
    Show {
        /// Without it, the draft of the setup agent that runs this
        #[arg(long)]
        draft: Option<DraftId>,
    },
}

#[derive(Subcommand)]
enum Addon {
    /// Install an official addon, or the one in a folder, on this computer
    ///
    /// An official one is downloaded in its newest version. No project has the addon yet, see `addon enable`.
    /// sw8shop asks you before it installs one that is not from sw8shop. Only you can agree, not an agent.
    Install {
        /// An official addon, see `addon ls --official`, or the folder of a package, such as ./FOLDER
        #[arg(value_name = "ADDON|./FOLDER")]
        addon: String,
        /// Agree to an addon that is not from sw8shop, without a question
        #[arg(long)]
        yes: bool,
    },
    /// Update the installed official addons
    Update,
    /// Enable an installed addon for a project
    Enable {
        addon: String,
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
    /// Remove an installed addon from this computer
    ///
    /// With every release of it and what it keeps here for all projects. Refused while a project here has the
    /// addon. What it wrote in a project stays.
    Uninstall {
        addon: String,
        /// First stop its agents, end its calls and take it out of every project. The agents stay in
        /// their projects with their conversations
        #[arg(long)]
        everywhere: bool,
    },
    /// Disable an addon for a project. Nothing is deleted
    Disable {
        addon: String,
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
    /// List the addons of the project, or all that are installed here
    ///
    /// In a project, with the version, the actions and the guide of each. Every project uses the newest version
    /// that is installed here.
    Ls {
        /// The official addons instead, from the signed list at the source of updates
        #[arg(long, conflicts_with = "project")]
        official: bool,
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
    },
    /// Run an action of an addon once and print its output
    ///
    /// It runs in the folder of the project. `sw8shop addon ls` lists the actions of the project's addons.
    Run {
        addon: String,
        action: String,
        /// Name or id. Without it the project of the current folder
        #[arg(long)]
        project: Option<String>,
        /// For this computer, without a project. Only some actions can do it
        #[arg(long, conflicts_with = "project")]
        computer: bool,
        /// The words after the action go to it as a list. Put the options above before the addon
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        words: Vec<String>,
    },
    /// Print the digest that a package folder gets as its release. With --json the whole entry that
    /// the signed list of official addons has for it. For packaging, so it is not in the help
    #[command(hide = true)]
    Digest { folder: std::path::PathBuf },
}

#[derive(Subcommand)]
enum Machine {
    /// List the machines of this computer
    Ls,
    /// Find your other computers, on Tailscale and on the local network
    ///
    /// Each line has the target for `machine connect`, and where the computer was found. Tailscale also shows
    /// computers without sw8shop. The local network shows only those that run it.
    Find,
    /// Connect to a computer that runs sw8shop, over your own ssh
    ///
    /// For a machine without sw8shop, see `machine add`. TARGET is what you give to ssh: an alias of your ssh
    /// settings or user@host. If `ssh TARGET` does not work yet without a password, this says what is missing.
    /// Only you can do this, not an agent.
    Connect { target: String },
    /// Add an SSH host, a machine without sw8shop that can also be off
    ///
    /// For a computer that runs sw8shop, see `machine connect`. TARGET is where you connect with ssh: an alias
    /// of your ssh settings or user@host. Logins are set up outside sw8shop. A machine that the list has stays
    /// as it is.
    Add { target: String, name: Vec<String> },
    /// Give a machine another name. Without a NAME it has none
    Rename { target: String, name: Vec<String> },
    /// Take a machine out of the list. Your ssh login there stays
    Remove { target: String },
    /// List who can log in here with a key that sw8shop added, or remove one
    ///
    /// These are phones, and computers that a sw8shop up to 0.1.25 paired.
    Logins {
        /// Take away a login of the list: its name, its id or its key
        #[arg(long, value_name = "LOGIN")]
        remove: Option<String>,
    },
}

#[derive(Subcommand)]
enum Peer {
    /// Serve one client on stdin and stdout. Another computer runs this over ssh
    Serve,
    /// Let a phone in with its public key, which may then only run `peer serve`
    Allow {
        name: String,
        #[arg(value_parser = ["ssh-ed25519"])]
        kind: String,
        key: String,
    },
    /// A sw8shop up to 0.1.25 that wants to pair runs this over ssh. Says that it cannot
    #[command(hide = true)]
    Pair,
    /// Removes a login, for the process with the rights of an administrator that Windows needs
    #[command(hide = true)]
    Key { login: String, key: Vec<String> },
}

#[derive(Subcommand)]
enum Agent {
    /// Add an agent
    ///
    /// In a project that is on, it starts at once and waits for its task.
    ///
    /// Consider listing the new agent's name and responsibilities in the Team table in AGENTS.md.
    /// This command leaves AGENTS.md unchanged.
    Add {
        name: String,
        /// An addon of the project that runs agents, see `addon ls`
        #[arg(long)]
        provider: String,
        /// One of the models of its CLI. Without it, the CLI's own default
        #[arg(long)]
        model: Option<String>,
        /// One of the efforts of its CLI. Without it, the CLI's own default
        #[arg(long)]
        effort: Option<String>,
        /// A folder inside the project where its CLI starts, for example its own git worktree, see
        /// `agent set --folder`. Without it, the project's folder
        #[arg(long)]
        folder: Option<String>,
        /// Go on in a copy of this conversation, an id of `project conversations`. The original stays as
        /// it is. Without --folder, the agent starts where the conversation began
        #[arg(long = "continue", value_name = "CONVERSATION")]
        conversation: Option<String>,
    },
    /// End the agent and forget it in its project
    ///
    /// Its CLI keeps the conversation, and AGENTS.md stays as it is. Archive it instead if you may want it
    /// back.
    Remove {
        /// Name or the whole id
        agent: String,
    },
    /// End the agent until `agent start`
    ///
    /// It stays stopped also when its project goes off and on or sw8shop restarts. Its conversation stays.
    Stop {
        /// Name or the whole id
        agent: String,
    },
    /// End agents and put them away until `agent unarchive`
    ///
    /// For example while the limit of their CLI is used up. Nothing starts an archived agent and no message reaches
    /// it. Its name is free for another agent. Its conversation, settings and data stay, and `agent chat` still
    /// prints its conversation.
    Archive {
        /// Names or the whole ids
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
    },
    /// Bring archived agents back
    ///
    /// In a project that is on they start, except one that `agent stop` stopped.
    Unarchive {
        /// Names, ids or unique starts of the ids. Two archived agents can have one name, then use the id
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
        /// Another name for the one AGENT, when an agent has its name now
        #[arg(long)]
        name: Option<String>,
    },
    /// List the agents of the project, or of all projects outside a project's folder
    Ls {
        /// Also the archived ones
        #[arg(long)]
        archived: bool,
    },
    /// Show the versions of the CLIs on this computer, or update one
    ///
    /// The update installs the newest version and restarts the running agents of this provider in their
    /// conversations. When one of them works, it changes nothing and says who.
    UpdateCli {
        /// The id of an addon that has agents
        provider: Option<String>,
        /// Also restart agents that work
        #[arg(long, requires = "provider", conflicts_with_all = ["when_idle", "cancel"])]
        now: bool,
        /// Restart each agent when it is idle
        #[arg(long, requires = "provider", conflicts_with = "cancel")]
        when_idle: bool,
        /// End the waiting of an update, or forget its failure
        #[arg(long, requires = "provider")]
        cancel: bool,
    },
    /// Start a stopped agent, or try again after its start failed
    ///
    /// In a project that is on, the agents start by themselves.
    Start {
        /// Name, id or a unique start of the id
        agent: String,
        /// Leave its stored conversation where it is and start a new one, for example when the stored
        /// one is not on this computer
        #[arg(long)]
        new: bool,
    },
    /// End the agent's CLI and start it again in its conversation
    ///
    /// For example on a newer release of its addon. A stopped agent only starts.
    Restart {
        /// Name, id or a unique start of the id
        agent: String,
    },
    /// Mark an agent as a favorite of its project
    ///
    /// The window and the phone show the favorites of a project also while it is closed.
    Favorite {
        /// Name, id or a unique start of the id
        agent: String,
        /// Take the mark away
        #[arg(long)]
        off: bool,
    },
    /// Put an agent at another place in the list of its project
    #[command(group = clap::ArgGroup::new("place").required(true))]
    Move {
        /// Name, id or a unique start of the id
        agent: String,
        /// The agent of the project that comes after it
        #[arg(long, value_name = "AGENT", group = "place")]
        before: Option<String>,
        /// At the end of the list
        #[arg(long, group = "place")]
        last: bool,
    },
    /// Give the agent another name
    ///
    /// Its conversation, settings and data stay. Nothing restarts: its CLI takes the new name at its next start.
    ///
    /// Consider renaming the agent in the Team table in AGENTS.md too. This command leaves AGENTS.md
    /// unchanged.
    Rename {
        /// Name, id or a unique start of the id
        agent: String,
        /// The new name
        name: String,
    },
    /// Use the agent's terminal from here. Ctrl-] detaches
    ///
    /// When its CLI runs in structured mode, this moves it into its terminal first, as `agent mode` does.
    Attach {
        /// Name, id or a unique start of the id
        agent: String,
        #[command(flatten)]
        how: How,
    },
    /// Show if the agent's CLI runs in a terminal, or move it in or out
    ///
    /// In `structured` mode sw8shop runs it without a terminal, and the window shows it as a chat. `terminal` moves
    /// it into its terminal at once, also in a turn, without attaching. `structured` moves it back, unless it
    /// works: a dialog ends without an answer, and a line typed in its terminal and not sent is lost. Without a
    /// MODE: where it runs now.
    Mode {
        /// Name, id or a unique start of the id
        agent: String,
        mode: Option<Mode>,
    },
    /// Press keys in the agent's terminal without attaching, also in a dialog
    ///
    /// Refused while the agent runs in structured mode: send it a message with `agent prompt`, or move it into its terminal with
    /// `agent mode`. Each KEY is a key name: enter, esc, tab, shift+tab, backspace, delete, space, up,
    /// down, left, right, home, end, pageup, pagedown or ctrl+LETTER. Anything else is typed as text.
    /// Example: agent send-keys amy 2 enter.
    /// Type a secret through `agent attach`, never as a KEY here: arguments stay in the shell's
    /// history and other users of this computer can see them in ps.
    SendKeys {
        /// Name, id or a unique start of the id
        agent: String,
        #[arg(required = true)]
        keys: Vec<String>,
    },
    /// Give a message to an agent now, also while it works
    ///
    /// A working agent reads it during its turn. Nothing keeps a message for later. Refused with the reason where it
    /// would go wrong or nowhere: the agent does not run or still starts, or its CLI is in its terminal and shows a
    /// dialog, which this never answers, use `agent send-keys`.
    Prompt {
        /// Name, id or a unique start of the id
        agent: String,
        /// `-` reads it from stdin. For a long one: agent prompt NAME - <<'EOF'
        text: String,
        /// A file or a folder of this computer that goes with it. Several times for several ones. From an
        /// agent, only one inside its project
        #[arg(long = "file", value_name = "PATH")]
        files: Vec<PathBuf>,
        /// Wait until the agent has finished this turn or needs somebody, and print its last message
        #[arg(long)]
        wait: bool,
        /// Seconds to wait
        #[arg(long, default_value_t = 600, requires = "wait")]
        timeout: u64,
    },
    /// Print the last lines of the agent's terminal as plain text
    Read {
        /// Name, id or a unique start of the id
        agent: String,
        #[arg(long, default_value_t = 60)]
        lines: u32,
    },
    /// Print the conversation in the agent's chat
    ///
    /// The newest items, or those before an item, when its addon has a chat. `--json` also has the details, the
    /// settings and their choices.
    Chat {
        /// Name, id or a unique start of the id
        agent: String,
        /// The id of an item
        #[arg(long, group = "place")]
        before: Option<String>,
        /// The id of an item: it and those next to it, such as of a hit of `agent search`
        #[arg(long, group = "place")]
        around: Option<String>,
        /// The id of an item: the next ones
        #[arg(long, group = "place")]
        after: Option<String>,
        /// How many items: 10 with --around, else 50
        #[arg(long, requires = "place")]
        count: Option<u32>,
        /// Only the last N messages that the agent wrote, one without a number
        #[arg(long, value_name = "N", num_args = 0..=1, default_missing_value = "1", conflicts_with = "place")]
        last: Option<u32>,
    },
    /// Find text in the conversations of the project's agents, also of archived ones
    ///
    /// What the user and the agents said, without regard to case. One line per hit, newest first: agent, time,
    /// who said it, the id of the message and the text around the match. Read the messages around a hit with
    /// `agent chat AGENT --around ID`.
    Search {
        /// What to find, as it stands
        text: String,
        /// Only these agents: names, ids or unique starts of an id
        agents: Vec<String>,
        /// How many hits
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..=1000))]
        limit: u32,
        /// Also in the lines and outputs of tools
        #[arg(long)]
        tools: bool,
    },
    /// Turn a recording into text at the end of the agent's message box
    ///
    /// The user then sends it. Needs an addon for dictation in the project. `agent chat NAME --json` shows the message box and the
    /// recordings that wait or failed.
    Dictate {
        /// Name, id or a unique start of the id
        agent: String,
        /// A WAV file: 16 kHz, mono, 16 bits, at most about 6 minutes
        #[arg(required_unless_present_any = ["retry", "discard"])]
        file: Option<PathBuf>,
        /// Try a recording again that failed, by its id
        #[arg(long, value_name = "ID", conflicts_with_all = ["file", "discard"])]
        retry: Option<uuid::Uuid>,
        /// Delete a recording, by its id
        #[arg(long, value_name = "ID", conflicts_with = "file")]
        discard: Option<uuid::Uuid>,
    },
    /// End the call that the user has with the agent
    HangUp {
        /// Name, id or a unique start of the id
        agent: String,
    },
    /// Stop the turn that the agent runs, through its chat
    ///
    /// A message that waited for the agent to read it is withdrawn with the stop: this prints each one, so that
    /// somebody can send it again.
    Interrupt {
        /// Name, id or a unique start of the id
        agent: String,
        /// End only the running step: the agent reads the waiting messages at once. Where its CLI can
        #[arg(long)]
        send_now: bool,
    },
    /// Change the agent's model, effort, permission level or folder
    ///
    /// The first three change now if its chat runs, and else at its next start. An empty value is the CLI's
    /// default. `agent chat NAME --json` lists the choices.
    Set {
        /// Name, id or a unique start of the id. Several get the same change
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        permission: Option<String>,
        /// Where its CLI starts, from its next start on: a folder inside the project, for example the agent's own
        /// git worktree. Relative to the project's folder, or absolute, and `.` is the project's folder itself.
        /// The project's data stays where it is
        #[arg(long, value_name = "PATH")]
        folder: Option<String>,
        /// The tokens at which its CLI compacts by itself, such as 215k. An empty value is the CLI's default
        #[arg(long, value_name = "TOKENS")]
        auto_compact: Option<String>,
    },
    /// Let an agent's CLI compact its conversation
    ///
    /// It waits for the end of the agent's turn and for the compaction, and prints the context before and after.
    /// For yourself it returns at once, and runs when your turn ends.
    Compact {
        /// Name, id or a unique start of the id
        agent: String,
        /// What to keep and what to drop
        instructions: Option<String>,
    },
    /// Give an agent a new, empty conversation
    ///
    /// It waits for the end of the agent's turn, as `agent compact` does. The old conversation stays, and the
    /// command prints how to get it back.
    Clear {
        /// Name, id or a unique start of the id
        agent: String,
        /// Go back to the conversation of this ID, which a clear left
        #[arg(long, value_name = "ID")]
        back: Option<String>,
    },
    /// Add a second agent with an agent's settings and a copy of its conversation
    ///
    /// The copy has the conversation up to now, and both go on separately.
    Clone {
        /// Name, id or a unique start of the id
        agent: String,
        /// The name of the new agent
        name: String,
    },
    /// Wait for one agent or several, and print the status and last message of each
    ///
    /// An agent that stops at a limit of its provider ends the wait too, with the status `limit`.
    Wait {
        /// Names, ids or unique starts of ids
        #[arg(required = true)]
        agents: Vec<String>,
        /// The first that finishes is enough
        #[arg(long)]
        any: bool,
        /// idle, working, done, blocked, error, stopped or limit. Again for more. Default: all but working
        #[arg(long)]
        until: Vec<String>,
        /// Seconds to wait
        #[arg(long, default_value_t = 600)]
        timeout: u64,
    },
    /// Use a control that the agent's addon offers
    Control {
        /// Name, id or a unique start of the id
        agent: String,
        /// Without it the ones that its addon offers now
        control: Option<String>,
    },
}

/// `println!` for text that can come from outside, see `plain`.
macro_rules! out {
    ($($text:tt)*) => {
        println!("{}", plain(&format!($($text)*)))
    };
}

/// Of a terminal that nobody has seen yet.
const SIZE: Size = Size { cols: 120, rows: 40 };

/// `Cli::in_front`. Such a command never begins like one of `free`, so the agent's CLI asks before the agent
/// reaches another project.
static IN_FRONT: OnceLock<String> = OnceLock::new();
/// The project of the agent that runs this program.
static OWN: OnceLock<ProjectId> = OnceLock::new();

/// Shows the settings of this computer, after a change of the one that has a value.
fn settings(home: &Home, json: bool, name: Option<Setting>, value: Option<String>) -> anyhow::Result<()> {
    let (mut stream, mut daemon) = connect(home)?;
    if let (Some(name), Some(value)) = (name, value) {
        let on = || match &value[..] {
            "on" => Ok(true),
            "off" => Ok(false),
            _ => bail!("{value:?} is not on or off"),
        };
        let request = match name {
            Setting::Notifications => Request::Notifications { on: on()? },
            Setting::Discovery => Request::Discovery { on: on()? },
            Setting::StartAtLogin => Request::StartAtLogin { on: on()? },
            Setting::AutoUpdate => Request::UpdateAuto { on: on()? },
            Setting::ProjectsFolder => Request::ProjectsFolder { path: std::path::absolute(&value)? },
        };
        if let Reply::Daemon(changed) = call(&mut stream, &request)? {
            daemon = changed;
        }
    }
    let Reply::Update(update) = call(&mut stream, &Request::UpdateStatus)? else { bail!("unexpected reply") };
    let all = [
        (Setting::Notifications, daemon.notifications.into()),
        (Setting::Discovery, daemon.discovery.into()),
        (Setting::StartAtLogin, daemon.start_at_login.into()),
        (Setting::AutoUpdate, update.auto.into()),
        (Setting::ProjectsFolder, serde_json::json!(daemon.projects)),
    ]
    .map(|(setting, value)| {
        let word = clap::ValueEnum::to_possible_value(&setting).expect("no setting is hidden");
        (setting, word.get_name().to_owned(), value)
    });
    if json {
        let all: serde_json::Map<_, _> = all.into_iter().map(|(_, word, value)| (word, value)).collect();
        println!("{}", json_plain(&serde_json::Value::from(all).to_string()));
        return Ok(());
    }
    for (setting, word, value) in all.iter().filter(|(setting, ..)| name.is_none_or(|name| name == *setting))
    {
        let value = match value {
            serde_json::Value::Bool(on) => if *on { "on" } else { "off" }.to_owned(),
            serde_json::Value::Null => "not available".to_owned(),
            other => other.as_str().unwrap_or_default().to_owned(),
        };
        match name == Some(*setting) {
            true => out!("{value}"),
            false => out!("{word:<15}  {value}"),
        }
    }
    Ok(())
}

/// What an agent runs without a question: the harmless commands, and the help of every one.
fn free() -> Vec<Vec<String>> {
    fn helps(command: &clap::Command, path: &[String], all: &mut Vec<Vec<String>>) {
        all.push([path, &["--help".into()]].concat());
        for sub in command.get_subcommands() {
            helps(sub, &[path, &[sub.get_name().into()]].concat(), all);
        }
    }
    let harmless = [
        "agent prompt",
        "agent compact",
        "agent clear",
        "agent set * --auto-compact *",
        "agent ls",
        "agent chat",
        "agent read",
        "agent search",
        "agent wait",
        "project ls",
        "addon ls",
        "usage",
        "notify",
        "draft show",
        "draft propose",
        "draft title",
        "--skill",
        "--version",
    ];
    let mut all = harmless.map(|words| words.split(' ').map(String::from).collect()).to_vec();
    helps(&Cli::command(), &[], &mut all);
    all
}

fn main() -> ExitCode {
    let mut command = for_agents(Cli::command());
    let cli = Cli::from_arg_matches(&command.get_matches_mut()).unwrap_or_else(|e| e.exit());
    if let Some(skill) = cli.skill {
        let id = match skill {
            None => "sw8shop",
            Some(Skill::Draft) => "sw8shop-draft",
        };
        print!("{}", sw8_daemon::skill(id).unwrap_or_default());
        return ExitCode::SUCCESS;
    }
    let Some(command) = cli.command else {
        let _ = command.print_help();
        return ExitCode::from(2);
    };
    if let Some(project) = cli.in_front {
        let _ = IN_FRONT.set(project);
    }
    match run(command, cli.json) {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(reply)) => {
            if cli.json {
                print_json(&reply)
            } else {
                print_text(&reply)
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            if cli.json {
                let error = e
                    .downcast_ref::<Error>()
                    .cloned()
                    .unwrap_or_else(|| Error::new(ErrorCode::Internal, format!("{e:#}")));
                eprintln!("{}", json_plain(&serde_json::to_string(&Reply::Error(error)).unwrap()));
            } else {
                eprintln!("sw8shop: {}", plain(&format!("{e:#}")));
            }
            match e.downcast_ref::<Error>().is_some_and(|e| e.code == ErrorCode::AlreadyRunning) {
                true => ExitCode::from(ANOTHER_DAEMON),
                false => ExitCode::FAILURE,
            }
        }
    }
}

fn run(command: Command, json: bool) -> anyhow::Result<Option<Reply>> {
    let home = Home::from_env().context("set SW8SHOP_HOME or HOME")?;
    let home = Home(std::path::absolute(home.0).context("SW8SHOP_HOME")?);
    let request = match command {
        Command::Daemon(Daemon::Run) => {
            sw8_daemon::run(&home, free())?;
            return Ok(None);
        }
        Command::Daemon(Daemon::Firewall { ask }) => {
            let state = if ask { firewall::ask(&home)? } else { firewall::state()? };
            match json {
                true => println!("{}", serde_json::json!({ "state": state })),
                false => println!("{}", state.text()),
            }
            return Ok(None);
        }
        Command::Daemon(Daemon::Relay { socket }) => {
            sw8_daemon::relay::run(&home, &socket)?;
            return Ok(None);
        }
        Command::Peer(Peer::Serve) => {
            let id = sw8_protocol::local_id(&home.instance_id()).context("the id of this sw8shop")?;
            sw8_peer::serve(&home, id)?;
            return Ok(None);
        }
        Command::Peer(Peer::Allow { name, key, .. }) => {
            only_the_user()?;
            return allow::allow(&name, &key).map(|()| None);
        }
        Command::Peer(Peer::Key { login, key }) => {
            if !key.is_empty() {
                bail!("Nothing changed. {}", pairs_no_more());
            }
            sw8_daemon::shut_out(&login, true)?;
            sw8_daemon::end_links(&home);
            return Ok(None);
        }
        Command::Machine(Machine::Logins { remove: None }) => Request::Logins,
        Command::Machine(Machine::Logins { remove: Some(login) }) => {
            return remove_login(&home, &login).map(Some);
        }
        Command::Peer(Peer::Pair) => {
            let newer = Error::new(ErrorCode::InvalidRequest, pairs_no_more());
            println!("{}", serde_json::to_string(&Reply::Error(newer))?);
            return Ok(None);
        }
        Command::Machine(Machine::Connect { target }) => {
            let request = Request::MachineConnect { target, expects: None };
            match call(&mut connect(&home)?.0, &request)? {
                Reply::Connect(client::Connect::Missing(missing)) => bail!(in_words(&missing)),
                done => return Ok(Some(done)),
            }
        }
        Command::Machine(Machine::Ls) => Request::MachineList,
        Command::Machine(Machine::Find) => {
            let all = find_computers(&home)?;
            match json {
                true => println!("{}", json_plain(&serde_json::to_string(&all)?)),
                false => print_found(&all),
            }
            return Ok(None);
        }
        Command::Machine(Machine::Add { target, name }) => {
            Request::MachineAdd { ssh: target, name: Some(name.join(" ")).filter(|name| !name.is_empty()) }
        }
        Command::Machine(Machine::Rename { target, name }) => {
            let (mut stream, id) = find_machine(&home, &target)?;
            let name = Some(name.join(" ")).filter(|name| !name.is_empty());
            return call(&mut stream, &Request::MachineRename { id, name }).map(Some);
        }
        Command::Machine(Machine::Remove { target }) => {
            let (mut stream, id) = find_machine(&home, &target)?;
            let done = call(&mut stream, &Request::MachineRemove { id })?;
            eprintln!("Your ssh login there stays.");
            return Ok(Some(done));
        }
        Command::Update { check: true, .. } => Request::UpdateCheck,
        Command::Update { cancel: true, .. } => Request::UpdateCancel,
        Command::Update { when_idle, .. } => return update(&home, when_idle),
        Command::Install { folder, log } => std::process::exit(install::run(&folder, log)),
        #[cfg(not(windows))]
        Command::Uninstall => {
            install::uninstall(&home)?;
            if json {
                return Ok(Some(Reply::Done));
            }
            println!("removed sw8shop. Your projects and {} stay", home.0.display());
            return Ok(None);
        }
        Command::Daemon(Daemon::Stop) => return stop_daemon(&home).map(Some),
        // Both only ask: a script learns from them whether a daemon runs.
        Command::Daemon(Daemon::Status) => {
            return call(&mut reach(&home)?.0, &Request::DaemonStatus).map(Some);
        }
        Command::Project(Project::Create { name, path }) => {
            Request::ProjectCreate { name, path: path.map(std::path::absolute).transpose()? }
        }
        Command::Project(Project::Open { path }) => {
            return open_project(&home, Request::ProjectOpen { path: std::path::absolute(path)? });
        }
        Command::Project(Project::Ls) => Request::ProjectList,
        Command::Notify { text, image } => {
            Request::Notify { text: text.join(" "), image: image.map(std::path::absolute).transpose()? }
        }
        Command::Settings { name, value } => return settings(&home, json, name, value).map(|()| None),
        Command::Usage => Request::Usage,
        Command::Project(Project::Rename { project, name }) => return rename_project(&home, &project, name),
        Command::Project(Project::Settings { value, project, .. }) => {
            return project_settings(&home, json, project, value).map(|()| None);
        }
        Command::Project(Project::Conversations { folder }) => {
            Request::Conversations { folder: std::path::absolute(folder)? }
        }
        Command::Project(Project::Off { project }) => {
            return in_project(&home, project, |project| Request::ProjectOff { project });
        }
        Command::Project(Project::On { project }) => {
            return in_project(&home, project, |project| Request::ProjectOn { project });
        }
        Command::Project(Project::Delete { project, trash }) => {
            return in_project(&home, project, |project| Request::ProjectDelete { project, trash });
        }
        Command::Addon(Addon::Install { addon, yes }) => {
            if addon.contains(['/', '\\']) || addon.starts_with('.') {
                return install_addon(&home, std::path::absolute(addon)?, yes);
            }
            let folder = Path::new(&addon).is_dir();
            let (mut stream, _) = connect(&home)?;
            let Reply::AddonPackages(before) = call(&mut stream, &Request::AddonPackages)? else {
                bail!("unexpected reply")
            };
            let done = call(&mut stream, &Request::AddonDownload { addon: addon.clone() });
            if let Ok(Reply::AddonPackage(now)) = &done
                && let Some(own) =
                    before.iter().find(|p| p.id == addon && p.publisher == client::Publisher::ThirdParty)
            {
                eprintln!(
                    "Replaced your own build of {} {} with the official {}. What the addon keeps stays.",
                    own.name, own.version, now.version
                );
            }
            return done.map(Some).map_err(|e| match e.downcast::<Error>() {
                Ok(e) if folder && e.code == ErrorCode::NotFound => {
                    let text = format!("{e}. For the folder here: sw8shop addon install ./{addon}");
                    Error::new(e.code, text).into()
                }
                Ok(e) => e.into(),
                Err(e) => e,
            });
        }
        Command::Addon(Addon::Uninstall { addon, everywhere }) => {
            let (mut stream, _) = connect(&home)?;
            let everywhere = match everywhere {
                false => None,
                true => match call(&mut stream, &Request::AddonUse { addon: addon.clone() })? {
                    Reply::AddonUse(seen) => Some(seen),
                    other => return Ok(Some(other)),
                },
            };
            return call(&mut stream, &Request::AddonUninstall { addon, everywhere }).map(Some);
        }
        Command::Addon(Addon::Enable { addon, project }) => {
            return in_project(&home, project, |project| Request::AddonAdd { project, addon });
        }
        Command::Addon(Addon::Disable { addon, project }) => {
            return in_project(&home, project, |project| Request::AddonRemove { project, addon });
        }
        Command::Addon(Addon::Run { addon, action, project, computer, words }) => {
            let (mut stream, _) = connect(&home)?;
            let project = if computer { None } else { Some(some_project(&mut stream, project)?) };
            let release = None;
            let input = if words.is_empty() { serde_json::Value::Null } else { words.into() };
            return call(&mut stream, &Request::AddonRun { project, addon, action, release, input })
                .map(Some);
        }
        Command::Secret(Secret::Run { name, file, project, command }) => {
            std::process::exit(secret::run(&home, project, name, file, command)?);
        }
        Command::Secret(Secret::Add { name, mode, project }) => {
            return secret::act(&home, project, "add", || {
                let value = secret::hidden(&format!("The value of {name}"))?;
                Ok(serde_json::json!({ "name": name, "mode": mode, "value": value }))
            });
        }
        Command::Secret(Secret::Create { project }) => {
            return secret::act(&home, project, "create", || {
                let password = secret::hidden("The vault password")?;
                // Nothing opens the vault without it, so a typo would lose every value.
                if io::stdin().is_terminal() && secret::hidden("The same again")? != password {
                    bail!("the two passwords differ");
                }
                Ok(serde_json::json!({ "password": password }))
            });
        }
        Command::Secret(Secret::Trust { project }) => {
            return secret::trust(&home, project).map(Some);
        }
        Command::Secret(Secret::Accept { id, project }) => {
            return secret::act(&home, project, "accept", || {
                Ok(serde_json::json!({ "id": id, "password": secret::hidden("The vault password")? }))
            });
        }
        Command::Secret(Secret::Mode { name, mode, project }) => {
            return secret::act(&home, project, "mode", || {
                let mut input = serde_json::json!({ "name": name, "mode": mode });
                if mode == "session" {
                    input["password"] = secret::hidden("The vault password")?.into();
                }
                Ok(input)
            });
        }
        Command::Secret(Secret::Deny { id, project }) => {
            return secret::act(&home, project, "deny", || Ok(serde_json::json!({ "id": id })));
        }
        Command::Secret(Secret::Delete { name, project }) => {
            return secret::act(&home, project, "delete", || {
                Ok(serde_json::json!({ "name": name, "password": secret::hidden("The vault password")? }))
            });
        }
        Command::Secret(Secret::Ls { project }) => {
            return secret::act(&home, project, "list", || Ok(serde_json::json!({})));
        }
        Command::Draft(Draft::Propose { file }) => Request::DraftPropose {
            draft: this_draft(&home)?,
            proposal: serde_json::from_str(&input(file)?).context("the proposal is no JSON")?,
        },
        Command::Draft(Draft::Title { title, draft }) => {
            let draft = match draft {
                Some(draft) => Some(draft),
                None => this_draft(&home)?,
            };
            let (mut stream, _) = connect(&home)?;
            let reply = call(&mut stream, &Request::DraftTitle { draft, title: title.clone() })?;
            let Reply::Draft(named) = &reply else { bail!("unexpected reply") };
            if json {
                return Ok(Some(reply));
            }
            match title.is_empty() || named.title == title {
                true => println!("The draft is {:?} now.", named.title),
                false => println!("The user named the draft {:?}, and that name stays.", named.title),
            }
            return Ok(None);
        }
        Command::Draft(Draft::Show { draft }) => Request::DraftShow {
            draft: match draft {
                Some(draft) => Some(draft),
                None => this_draft(&home)?,
            },
        },
        Command::Addon(Addon::Digest { folder }) => {
            let named = || folder.display().to_string();
            match json {
                true => println!(
                    "{}",
                    json_plain(&serde_json::to_string(
                        &sw8_daemon::addon_entry(&folder).with_context(named)?
                    )?)
                ),
                false => println!("{}", sw8_daemon::addon_digest(&folder).with_context(named)?),
            }
            return Ok(None);
        }
        Command::Addon(Addon::Ls { official: true, .. }) => Request::AddonOfficial,
        Command::Addon(Addon::Update) => {
            let reply = call(&mut connect(&home)?.0, &Request::AddonUpdate)?;
            if !json && matches!(&reply, Reply::AddonPackages(all) if all.is_empty()) {
                let Reply::AddonPackages(all) = call(&mut connect(&home)?.0, &Request::AddonPackages)? else {
                    bail!("unexpected reply")
                };
                all.iter().filter(|p| p.withdrawn).for_each(print_package);
                println!("Every official addon is up to date.");
                return Ok(None);
            }
            return Ok(Some(reply));
        }
        Command::Addon(Addon::Ls { project, .. }) => {
            let (mut stream, _) = connect(&home)?;
            let request = match scope(&mut stream, project)? {
                Some(project) => Request::AddonSelections { project },
                None => Request::AddonPackages,
            };
            let reply = call(&mut stream, &request)?;
            if let (false, Reply::AddonSelections(all)) = (json, &reply) {
                let Reply::AddonPackages(packages) = call(&mut stream, &Request::AddonPackages)? else {
                    bail!("unexpected reply")
                };
                print_selections(all, &packages);
                return Ok(None);
            }
            return Ok(Some(reply));
        }
        Command::Agent { project, command } => return agent(&home, project, command, json),
        Command::Terminal(Term::Start { project, size, argv }) => {
            return in_project(&home, project, |project| Request::TerminalStart { project, argv, size });
        }
        Command::Terminal(Term::Ls) => {
            let (mut stream, _) = connect(&home)?;
            let here = here(&mut stream)?;
            let Reply::Terminals(mut all) = call(&mut stream, &Request::TerminalList)? else {
                bail!("unexpected reply")
            };
            all.retain(|t| here.is_none_or(|here| t.project == here));
            if json {
                return Ok(Some(Reply::Terminals(all)));
            }
            print_terminals(&all, &Names::ask(&mut stream, true));
            return Ok(None);
        }
        Command::Terminal(Term::Attach { id, how }) => {
            let (mut stream, _) = connect(&home)?;
            let terminal = find_terminal(&mut stream, &id)?;
            attach(stream, terminal, how.mode())?;
            return Ok(None);
        }
        Command::Terminal(Term::Kill { id }) => {
            let (mut stream, _) = connect(&home)?;
            let terminal = find_terminal(&mut stream, &id)?;
            return call(&mut stream, &Request::TerminalKill { terminal }).map(Some);
        }
    };
    Ok(Some(call(&mut connect(&home)?.0, &request)?))
}

/// The text of the file, or of stdin without one.
fn input(file: Option<PathBuf>) -> anyhow::Result<String> {
    match file {
        Some(file) => fs::read_to_string(&file).with_context(|| file.display().to_string()),
        None => io::read_to_string(io::stdin()).context("stdin"),
    }
}

fn agent(home: &Home, project: Option<String>, command: Agent, json: bool) -> anyhow::Result<Option<Reply>> {
    let (mut stream, _) = connect(home)?;
    let stream = &mut stream;
    let scope = scope(stream, project)?;
    let project = || scope.ok_or_else(no_project);
    let ms = |seconds: u64| seconds.saturating_mul(1000);
    let mut find = |wanted: &str| find_agent(stream, scope, wanted, true).map(|a| a.id);
    let request = match command {
        Agent::Add { name, provider, model, effort, folder, conversation } => {
            let project = project()?;
            if let Some(id) = &conversation {
                warn_if_open(stream, project, &provider, id)?;
            }
            Request::AgentAdd { project, name, provider, model, effort, folder, conversation }
        }
        Agent::Ls { archived } => {
            let mut all = agents_of(stream, scope)?;
            if json {
                return Ok(Some(Reply::Agents(all)));
            }
            let before = all.len();
            all.retain(|a| archived || !a.archived);
            print_agents(&all, &Names::ask(stream, false));
            if all.len() < before {
                out!("{} archived, show them with --archived", before - all.len());
            }
            return Ok(None);
        }
        Agent::UpdateCli { provider: None, .. } => Request::Clis { check: true },
        Agent::UpdateCli { provider: Some(provider), cancel: true, .. } => Request::CliCancel { provider },
        Agent::UpdateCli { provider: Some(provider), now, when_idle, .. } => {
            let when = now.then_some(CliWhen::Now).or(when_idle.then_some(CliWhen::Idle));
            let reply = call(stream, &Request::CliUpdate { provider, when })?;
            if !json && let Reply::CliUpdate { cli, started: false, busy } = &reply {
                let busy = busy.iter().map(|b| format!("{}: {}", b.name, b.why));
                let reasons: Vec<_> = busy.chain(cli.outside.clone()).collect();
                bail!(
                    "nothing changed.\n{}\nUpdate anyway with --now, or restart each agent when it is idle with \
                     --when-idle.",
                    reasons.join("\n")
                );
            }
            return Ok(Some(reply));
        }
        // Exact, because neither can be undone, and a start of an id could fit another agent.
        Agent::Remove { agent } => {
            Request::AgentRemove { agent: find_agent(stream, scope, &agent, false)?.id }
        }
        Agent::Archive { agents } => {
            return for_each_agent(stream, &agents, json, |stream, wanted| {
                Ok(Request::AgentArchive { agent: find_agent(stream, scope, wanted, false)?.id })
            });
        }
        Agent::Unarchive { agents, name } => {
            if name.is_some() && agents.len() > 1 {
                bail!("--name is for one agent");
            }
            return for_each_agent(stream, &agents, json, |stream, wanted| {
                let mut all = agents_of(stream, scope)?;
                all.retain(|a| a.archived);
                let agent = pick_agent(all, scope, wanted, true)?.id;
                Ok(Request::AgentUnarchive { agent, name: name.clone() })
            });
        }
        Agent::Stop { agent } => Request::AgentStop { agent: find_agent(stream, scope, &agent, false)?.id },
        Agent::Start { agent, new } => Request::AgentStart { agent: find(&agent)?, size: SIZE, new },
        Agent::Restart { agent } => Request::AgentRestart { agent: find(&agent)? },
        Agent::Rename { agent, name } => Request::AgentRename { agent: find(&agent)?, name },
        Agent::Favorite { agent, off } => Request::AgentFavorite { agent: find(&agent)?, favorite: !off },
        Agent::Move { agent, before, last: _ } => {
            let before = before.map(|other| find(&other)).transpose()?;
            Request::AgentMove { agent: find(&agent)?, before }
        }
        Agent::Attach { agent, how } => {
            let agent = find_agent(stream, scope, &agent, true)?;
            let terminal = match (agent.terminal, how.mode()) {
                (Some(terminal), _) => terminal,
                (None, AttachMode::Observe) => {
                    let message = format!(
                        "{0} has no terminal: it does not run, or it runs in structured mode. Read it with: sw8shop \
                         agent read {0}",
                        agent.name
                    );
                    return Err(Error::new(ErrorCode::NotReady, message).into());
                }
                (None, _) => {
                    let size = crossterm::terminal::size().context("not a terminal")?;
                    let request =
                        Request::AgentTake { agent: agent.id, size: Size { cols: size.0, rows: size.1 } };
                    let Reply::Terminal(terminal) = call(stream, &request)? else {
                        bail!("unexpected reply")
                    };
                    terminal.id
                }
            };
            attach(connect(home)?.0, terminal, how.mode())?;
            return Ok(None);
        }
        Agent::Mode { agent, mode: None } => {
            let agent = find_agent(stream, scope, &agent, true)?;
            let mode = match (agent.state, agent.terminal) {
                (AgentState::Stopped, _) => {
                    let (name, word) = (&agent.name, agent.word());
                    let message = format!("{name} does not run, start it with: sw8shop agent start {word}");
                    return Err(Error::new(ErrorCode::NotReady, message).into());
                }
                (_, Some(_)) => Mode::Terminal,
                (_, None) => Mode::Structured,
            };
            let name = clap::ValueEnum::to_possible_value(&mode).expect("no mode is hidden");
            match json {
                true => println!("{}", serde_json::json!(name.get_name())),
                false => println!("{}", name.get_name()),
            }
            return Ok(None);
        }
        // The size of a terminal that nobody has seen yet. Who attaches gives their own.
        Agent::Mode { agent, mode: Some(Mode::Terminal) } => {
            Request::AgentTake { agent: find(&agent)?, size: Size { cols: 80, rows: 24 } }
        }
        Agent::Mode { agent, mode: Some(Mode::Structured) } => Request::AgentRelease { agent: find(&agent)? },
        Agent::SendKeys { agent, keys } => {
            Request::AgentKeys { agent: find(&agent)?, input: keys.iter().map(|k| key(k)).collect() }
        }
        Agent::Prompt { agent, text, files, wait, timeout } => {
            let agent = find(&agent)?;
            let paths = files.into_iter().map(std::path::absolute).collect::<Result<_, _>>()?;
            let text = if text == "-" { input(None)?.trim_end().to_owned() } else { text };
            let reply = call(stream, &Request::AgentPrompt { agent, text, paths })?;
            let Reply::Agent(sent) = &reply else { bail!("unexpected reply") };
            if !wait {
                return Ok(Some(reply));
            }
            let after_turn = Some(sent.turns);
            wait_for(stream, &[agent], false, &[], after_turn, ms(timeout), json)?;
            return Ok(None);
        }
        Agent::Read { agent, lines } => Request::AgentRead { agent: find(&agent)?, lines },
        Agent::Chat { agent, last: Some(last), .. } => {
            let id = find(&agent)?;
            return last_messages(stream, id, last as usize).map(Some);
        }
        Agent::Chat { agent, before: None, around: None, after: None, .. } => {
            let found = find_agent(stream, scope, &agent, true)?;
            match found.state {
                AgentState::Stopped => Request::ChatHistory {
                    agent: found.id,
                    before: None,
                    count: 50,
                    around: None,
                    after: None,
                },
                _ => Request::ChatRead { agent: found.id, after: None },
            }
        }
        Agent::Chat { agent, before, around, after, count, .. } => {
            let count = count.unwrap_or(if around.is_some() { 10 } else { 50 });
            Request::ChatHistory { agent: find(&agent)?, before, count, around, after }
        }
        Agent::Search { text, agents, limit, tools } => {
            let project = scope.ok_or_else(no_project)?;
            let agents = agents.iter().map(|wanted| find(wanted)).collect::<anyhow::Result<_>>()?;
            let request = Request::AgentSearch { project, agents, text, tools, skip: 0, count: limit };
            let reply = call(stream, &request)?;
            match (&reply, json) {
                (Reply::Found { hits, more, problems }, false) => {
                    print_hits(hits, *more, problems, &agents_of(stream, scope)?, limit);
                    return Ok(None);
                }
                _ => return Ok(Some(reply)),
            }
        }
        Agent::Dictate { agent, retry: Some(id), .. } => Request::DictateRetry { agent: find(&agent)?, id },
        Agent::Dictate { agent, discard: Some(id), .. } => {
            Request::DictateDiscard { agent: find(&agent)?, id }
        }
        Agent::Dictate { agent, file, .. } => {
            let file = file.context("name a recording")?;
            let bytes = std::fs::read(&file).with_context(|| file.display().to_string())?;
            let audio = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
            Request::Dictate { agent: find(&agent)?, id: uuid::Uuid::new_v4(), audio }
        }
        Agent::Interrupt { agent, send_now } => Request::ChatInterrupt { agent: find(&agent)?, send_now },
        Agent::HangUp { agent } => {
            let agent = find_agent(stream, scope, &agent, true)?;
            let id = agent.call.with_context(|| format!("{} is in no call", agent.name))?;
            Request::CallEnd { agent: agent.id, id }
        }
        Agent::Compact { agent, instructions } => {
            Request::AgentCompact { agent: find(&agent)?, instructions }
        }
        Agent::Clear { agent, back } => {
            let id = find(&agent)?;
            let reply = call(stream, &Request::AgentClear { agent: id, back })?;
            if !json && let Reply::Cleared { old: Some(old) } = &reply {
                out!("To get it back: sw8shop agent clear {agent} --back {old}");
                return Ok(None);
            }
            return Ok(Some(reply));
        }
        Agent::Set { mut agents, model, effort, permission, folder, auto_compact } => {
            let last = agents.pop().context("name an agent")?;
            // The same change for each. The first that fails ends it.
            let mut set = |agent: &str| -> anyhow::Result<Reply> {
                let id = match &folder {
                    None => find_agent(stream, scope, agent, true)?.id,
                    Some(path) => {
                        let moved = set_folder(stream, scope, agent, path.clone(), json)?;
                        if model.is_none()
                            && effort.is_none()
                            && permission.is_none()
                            && auto_compact.is_none()
                        {
                            return Ok(Reply::Agent(moved));
                        }
                        moved.id
                    }
                };
                let (model, effort, permission) = (model.clone(), effort.clone(), permission.clone());
                let auto_compact = auto_compact.clone();
                call(stream, &Request::ChatSet { agent: id, model, effort, permission, auto_compact })
                    .with_context(|| agent.to_owned())
            };
            for agent in &agents {
                if let Reply::Set { now: false } = set(agent)?
                    && !json
                {
                    out!("{agent} has it at its next start.");
                }
            }
            return set(&last).map(Some);
        }
        Agent::Clone { agent, name } => Request::AgentClone { agent: find(&agent)?, name },
        Agent::Wait { agents, any, until, timeout } => {
            let ids = agents.iter().map(|agent| find(agent)).collect::<anyhow::Result<Vec<_>>>()?;
            wait_for(stream, &ids, any, &until, None, ms(timeout), json)?;
            return Ok(None);
        }
        Agent::Control { agent, control: None } => {
            let found = find_agent(stream, scope, &agent, true)?;
            if json {
                return Ok(Some(Reply::Agent(found)));
            }
            if found.controls.is_empty() {
                out!("{} offers no control now.", found.name);
            }
            found.controls.iter().for_each(|control| out!("{}  {}", control.id, control.title));
            return Ok(None);
        }
        Agent::Control { agent, control: Some(control) } => {
            Request::AgentControl { agent: find(&agent)?, control, size: SIZE }
        }
    };
    call(stream, &request).map(Some)
}

/// `sw8shop agent wait` and `prompt --wait`: each agent's status with its last message, as each finishes.
fn wait_for(
    stream: &mut UnixStream,
    ids: &[uuid::Uuid],
    any: bool,
    until: &[String],
    after_turn: Option<u64>,
    timeout_ms: u64,
    json: bool,
) -> anyhow::Result<()> {
    let several = ids.len() > 1;
    let deadline = Instant::now().checked_add(Duration::from_millis(timeout_ms));
    let (mut left, mut done) = (ids.to_vec(), vec![]);
    while !left.is_empty() && !(any && !done.is_empty()) {
        let mut at = 0;
        while at < left.len() && !(any && !done.is_empty()) {
            // One agent is the daemon's to wait for. Several are asked in turns.
            let timeout_ms = if several { 0 } else { timeout_ms };
            let request =
                Request::AgentWait { agent: left[at], until: until.to_vec(), after_turn, timeout_ms };
            let reply = match call(stream, &request) {
                Err(e)
                    if several && e.downcast_ref::<Error>().is_some_and(|e| e.code == ErrorCode::Timeout) =>
                {
                    at += 1;
                    continue;
                }
                reply => reply?,
            };
            let Reply::Agent(agent) = reply else { bail!("unexpected reply") };
            let id = left.remove(at);
            let message = last_message(stream, id);
            if !json {
                print_agent(&agent);
                message.iter().flat_map(|text| text.lines()).for_each(|line| out!("  {line}"));
            }
            done.push((agent, message));
        }
        let over = deadline.is_some_and(|deadline| Instant::now() > deadline);
        if !left.is_empty() && !(any && !done.is_empty()) {
            if over {
                let all = agents_of(stream, None)?;
                let names = all.iter().filter(|a| left.contains(&a.id)).map(|a| &a.name[..]);
                let names = names.collect::<Vec<_>>().join(", ");
                bail!("still working after {} s: {names}", timeout_ms / 1000);
            }
            thread::sleep(Duration::from_millis(200));
        }
    }
    if json {
        let mut all = vec![];
        for (agent, message) in done {
            let mut agent = serde_json::to_value(agent)?;
            agent["last_message"] = message.into();
            all.push(agent);
        }
        // As the other commands write it: one agent, or the list.
        let out = match several {
            true => serde_json::Value::from(all),
            false => all.pop().unwrap_or_default(),
        };
        println!("{}", json_plain(&out.to_string()));
    }
    Ok(())
}

/// What the agent wrote since the last message to it. `None`: nothing, or it has no chat.
fn last_message(stream: &mut UnixStream, agent: uuid::Uuid) -> Option<String> {
    let request = Request::ChatHistory { agent, before: None, count: 50, around: None, after: None };
    let Ok(Reply::ChatItems { items, .. }) = call(stream, &request) else { return None };
    let said = items.into_iter().rev().take_while(|item| item.kind != "user");
    said.into_iter().find(|item| item.kind == "agent").map(|item| item.text)
}

/// `sw8shop agent chat --last`: the newest `most` messages of the agent, from as many pages as that takes.
fn last_messages(stream: &mut UnixStream, agent: uuid::Uuid, most: usize) -> anyhow::Result<Reply> {
    let (mut said, mut before) = (vec![], None);
    loop {
        let request = Request::ChatHistory { agent, before, count: 50, around: None, after: None };
        let Reply::ChatItems { items, more, .. } = call(stream, &request)? else { bail!("unexpected reply") };
        before = items.first().map(|item| item.id.clone());
        said.splice(0..0, items.into_iter().filter(|item| item.kind == "agent"));
        if said.len() >= most || !more || before.is_none() {
            let items = said.split_off(said.len().saturating_sub(most));
            return Ok(Reply::ChatItems { items, more: false, later: false });
        }
    }
}

/// `sw8shop agent set --folder`.
fn set_folder(
    stream: &mut UnixStream,
    scope: Option<ProjectId>,
    agent: &str,
    path: String,
    json: bool,
) -> anyhow::Result<client::Agent> {
    let before = find_agent(stream, scope, agent, true)?;
    let request = Request::AgentFolder { agent: before.id, folder: Some(path) };
    let Reply::Agent(now) = call(stream, &request)? else { bail!("unexpected reply") };
    // Only a hint. The agent has its folder without it.
    if !json && now.folder != before.folder && now.state != AgentState::Stopped {
        eprintln!("{} moves there at its next start: sw8shop agent restart {}", now.name, now.word());
    }
    Ok(now)
}

/// Renames a project, and says which of its agents run with the old name.
fn rename_project(home: &Home, project: &str, name: String) -> anyhow::Result<Option<Reply>> {
    let (mut stream, _) = connect(home)?;
    let project = find_project(&mut stream, project)?;
    let reply = call(&mut stream, &Request::ProjectRename { project, name })?;
    // Only a hint. The project has its name without it.
    if let Ok(Reply::Agents(all)) = call(&mut stream, &Request::AgentList) {
        for a in all.iter().filter(|a| a.project == project) {
            if let Some(old) = &a.runs_as {
                let hint = format!("{}: its CLI runs as {old} until its next start", a.name);
                eprintln!("{}", plain(&hint));
            }
        }
    }
    Ok(Some(reply))
}

/// Opens a project, and says which of its addons this computer cannot run.
fn open_project(home: &Home, request: Request) -> anyhow::Result<Option<Reply>> {
    let (mut stream, _) = connect(home)?;
    let reply = call(&mut stream, &request)?;
    let Reply::Project(project) = &reply else { bail!("unexpected reply") };
    // Only a hint. The project is there without it.
    if let Ok(all) = selections(&mut stream, project.id) {
        for s in all.iter().filter(|s| s.missing) {
            let problem = s.problem.as_deref().unwrap_or_default();
            let text = format!(
                "The project uses the addon {:?}, but this computer cannot run it: {problem}\nTo install it \
                 here: sw8shop addon install {}, or for one that is not official: sw8shop addon \
                 install ./FOLDER",
                s.id, s.id
            );
            eprintln!("{}", plain(&text));
        }
    }
    Ok(Some(reply))
}

fn parse_size(s: &str) -> Result<Size, String> {
    let parse = || {
        let (cols, rows) = s.split_once('x')?;
        Some(Size { cols: cols.parse().ok()?, rows: rows.parse().ok()? })
    };
    parse().filter(|s| s.cols > 0 && s.rows > 0).ok_or_else(|| "use for example 80x24".into())
}

/// The project that `--project` names, else the one of the current folder.
fn scope(stream: &mut UnixStream, wanted: Option<String>) -> anyhow::Result<Option<ProjectId>> {
    let found = match wanted.as_ref().or(IN_FRONT.get()) {
        Some(wanted) => Some(find_project(stream, wanted)?),
        None => here(stream)?,
    };
    if found.is_some_and(|project| !may_reach(project)) {
        let message = "this is another project than yours. Put it in front, and the user may be asked: sw8shop \
                       --project PROJECT COMMAND";
        return Err(Error::new(ErrorCode::InvalidRequest, message).into());
    }
    Ok(found)
}

fn may_reach(project: ProjectId) -> bool {
    IN_FRONT.get().is_some() || OWN.get().is_none_or(|own| *own == project)
}

fn some_project(stream: &mut UnixStream, wanted: Option<String>) -> anyhow::Result<ProjectId> {
    scope(stream, wanted)?.ok_or_else(no_project)
}

fn no_project() -> anyhow::Error {
    anyhow::anyhow!("no sw8shop project here: run it in a project's folder, or use --project")
}

fn here(stream: &mut UnixStream) -> anyhow::Result<Option<ProjectId>> {
    Ok(innermost(&projects(stream)?))
}

/// The project whose folder holds the current folder, the innermost one.
fn innermost(all: &[client::Project]) -> Option<ProjectId> {
    let cwd = std::env::current_dir().and_then(fs::canonicalize).ok()?;
    let roots = all.iter().filter_map(|p| Some((fs::canonicalize(&p.root).ok()?, p.id)));
    let holding = roots.filter(|(root, _)| cwd.starts_with(root));
    holding.max_by_key(|(root, _)| root.components().count()).map(|(_, id)| id)
}

fn projects(stream: &mut UnixStream) -> anyhow::Result<Vec<client::Project>> {
    match call(stream, &Request::ProjectList)? {
        Reply::Projects(all) => Ok(all),
        _ => bail!("unexpected reply"),
    }
}

fn in_words(missing: &client::Missing) -> String {
    let mut text = missing.sentence.clone();
    for step in &missing.steps {
        let on = match step.on {
            Some(client::System::Macos) => "On a Mac: ",
            Some(client::System::Windows) => "On Windows: ",
            None => "",
        };
        text += &format!("\n\n{on}{}", step.text);
        text.extend(step.command.iter().map(|command| format!("\n  {command}")));
    }
    if !missing.words.is_empty() {
        text += &format!("\n\nssh said: {}", missing.words);
    }
    text + &format!("\n\nMore help: {}", missing.help)
}

/// `sw8shop project settings`: there is one.
fn project_settings(
    home: &Home,
    json: bool,
    project: Option<String>,
    value: Option<String>,
) -> anyhow::Result<()> {
    let mut stream = connect(home)?.0;
    let id = scope(&mut stream, project)?.ok_or_else(no_project)?;
    let project = match value {
        Some(value) => {
            let request = Request::ProjectContinue { project: id, on: value == "on" };
            let Reply::Project(project) = call(&mut stream, &request)? else { bail!("unexpected reply") };
            project
        }
        None => projects(&mut stream)?.into_iter().find(|p| p.id == id).ok_or_else(no_project)?,
    };
    let on = project.continue_after_limit.context("this sw8shop has no such setting")?;
    match json {
        true => println!("{}", serde_json::json!({ "continue-after-limit": on })),
        false => println!("continue-after-limit  {}", if on { "on" } else { "off" }),
    }
    Ok(())
}

/// `sw8shop addon install`: asks the user about an addon that is not from sw8shop.
fn install_addon(home: &Home, path: PathBuf, yes: bool) -> anyhow::Result<Option<Reply>> {
    let mut stream = connect(home)?.0;
    let mut agreed = None;
    loop {
        let request = Request::AddonInstall { path: path.clone(), agreed, addon: None };
        let foreign = match call(&mut stream, &request)? {
            Reply::AddonForeign(foreign) => foreign,
            other => return Ok(Some(other)),
        };
        let warning = "This addon is not from sw8shop. It runs on this computer with all your rights.";
        if !yes && !io::stdin().is_terminal() {
            bail!("Nothing changed. {warning} Add --yes to agree.");
        }
        if !yes {
            let [name, version] = [&foreign.name, &foreign.version].map(|text| plain(text));
            eprintln!("Install {name} {version}?\n{warning}\n{}", plain(&foreign.folder.to_string_lossy()));
            if let Some(replaces) = &foreign.replaces {
                eprintln!("It takes the place of {} in every project.", plain(replaces));
            }
            if !says_yes("Install?")? {
                return Ok(None);
            }
        }
        // When the folder changed meanwhile, the daemon asks again.
        agreed = Some(foreign.digest);
    }
}

fn says_yes(question: &str) -> anyhow::Result<bool> {
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(["y", "yes"].contains(&answer.trim().to_lowercase().as_str()))
}

/// A line of `sw8shop machine find`.
#[derive(serde::Serialize)]
struct Found {
    name: String,
    /// For `machine connect`. `None`: the name that the computer claims is no host name.
    target: Option<String>,
    found: Vec<&'static str>,
    online: bool,
    connected: bool,
}

/// Macs and Windows computers answer to it on the local network. Anybody there can announce any name, and the
/// user copies the target into a shell.
fn local_target(name: &str) -> Option<String> {
    client::is_host(name).then(|| format!("{name}.local"))
}

/// Each computer once. One source that fails leaves the list of the other.
fn find_computers(home: &Home) -> anyhow::Result<Vec<Found>> {
    let mut stream = connect(home)?.0;
    let devices = call(&mut stream, &Request::Devices);
    let peers = call(&mut stream, &Request::Peers);
    let machines = match call(&mut stream, &Request::MachineList) {
        Ok(Reply::Machines(all)) => all,
        _ => vec![],
    };
    let (devices, mut peers) = match (devices, peers) {
        (Ok(Reply::Devices(devices)), Ok(Reply::Peers(peers))) => (devices, peers),
        (Ok(Reply::Devices(devices)), _) => (devices, vec![]),
        (_, Ok(Reply::Peers(peers))) => (vec![], peers),
        (Err(e), _) | (_, Err(e)) => return Err(e),
        _ => bail!("unexpected reply"),
    };
    let mut all = vec![];
    for device in devices {
        let before = peers.len();
        peers.retain(|peer| ![device.peer, device.id].contains(&Some(peer.id)));
        let near = peers.len() < before;
        all.push(Found {
            name: device.name,
            target: Some(device.address),
            found: if near { vec!["Tailscale", "local network"] } else { vec!["Tailscale"] },
            online: device.online || near,
            connected: device.known,
        });
    }
    all.extend(peers.into_iter().map(|peer| Found {
        target: local_target(&peer.name),
        name: peer.name,
        found: vec!["local network"],
        online: true,
        connected: machines.iter().any(|machine| machine.id == peer.id),
    }));
    Ok(all)
}

/// `sw8shop machine logins --remove`.
fn remove_login(home: &Home, login: &str) -> anyhow::Result<Reply> {
    let mut stream = connect(home)?.0;
    let Reply::Logins { logins, .. } = call(&mut stream, &Request::Logins)? else {
        bail!("unexpected reply")
    };
    let is = |one: &&client::Login| {
        one.name == login || one.key == login || one.machine.is_some_and(|id| id.to_string() == login)
    };
    let found: Vec<_> = logins.iter().filter(is).collect();
    match found[..] {
        [one] => call(&mut stream, &Request::LoginRemove { key: one.key.clone() }),
        [] => bail!("nobody with the login {login}. See: sw8shop machine logins"),
        _ => bail!("several have the name {login}, so use the key of one. See: sw8shop machine logins"),
    }
}

/// For a sw8shop up to 0.1.25, which shows it to its user.
fn pairs_no_more() -> &'static str {
    "The sw8shop on this computer is newer and no longer pairs. Update sw8shop on yours, then connect over your own \
     ssh."
}

/// For a command that lets somebody log in here. The daemon does not see it, so it cannot refuse an agent.
fn only_the_user() -> anyhow::Result<()> {
    if std::env::var_os("SW8SHOP_TERMINAL").is_some() {
        bail!(
            "Nothing changed. Only the user can let a computer or a phone log in here. Run this command in a \
             terminal outside sw8shop."
        );
    }
    Ok(())
}

/// In an agent or a terminal of ours none: the daemon takes the draft whose setup agent that is, wherever
/// the agent runs the command. Elsewhere the draft whose folder holds the current folder.
fn this_draft(home: &Home) -> anyhow::Result<Option<DraftId>> {
    if std::env::var_os("SW8SHOP_TERMINAL").is_some() {
        return Ok(None);
    }
    let not =
        || anyhow::anyhow!("run it in the terminal of a draft's setup agent or in the folder of a draft");
    let cwd = std::env::current_dir().and_then(fs::canonicalize).map_err(|_| not())?;
    let drafts = fs::canonicalize(home.drafts()).map_err(|_| not())?;
    let inside = cwd.strip_prefix(&drafts).map_err(|_| not())?;
    let first = inside.components().next().ok_or_else(not)?;
    first.as_os_str().to_str().and_then(|id| id.parse().ok()).map(Some).ok_or_else(not)
}

/// Finds the project and sends one request about it.
fn in_project(
    home: &Home,
    wanted: Option<String>,
    request: impl FnOnce(ProjectId) -> Request,
) -> anyhow::Result<Option<Reply>> {
    let (mut stream, _) = connect(home)?;
    let project = some_project(&mut stream, wanted)?;
    call(&mut stream, &request(project)).map(Some)
}

fn selections(stream: &mut UnixStream, project: ProjectId) -> anyhow::Result<Vec<client::AddonSelection>> {
    match call(stream, &Request::AddonSelections { project })? {
        Reply::AddonSelections(all) => Ok(all),
        _ => bail!("unexpected reply"),
    }
}

fn find_project(stream: &mut UnixStream, wanted: &str) -> anyhow::Result<ProjectId> {
    let all = projects(stream)?;
    let named: Vec<_> = all.iter().filter(|p| p.name == wanted).map(|p| p.id).collect();
    if !named.is_empty() {
        return only_one(named, "project", wanted);
    }
    let fits = |id: ProjectId| !wanted.is_empty() && id.to_string().starts_with(wanted);
    only_one(all.iter().filter(|p| fits(p.id)).map(|p| p.id).collect(), "project", wanted)
}

/// Asks for each agent by itself, so that one that fails keeps no other from it.
fn for_each_agent(
    stream: &mut UnixStream,
    agents: &[String],
    json: bool,
    request: impl Fn(&mut UnixStream, &str) -> anyhow::Result<Request>,
) -> anyhow::Result<Option<Reply>> {
    let (mut done, mut failed) = (vec![], vec![]);
    for wanted in agents {
        match request(stream, wanted).and_then(|request| call(stream, &request)) {
            Ok(Reply::Agent(agent)) => done.push(agent),
            Ok(_) => bail!("unexpected reply"),
            Err(e) => failed.push(format!("{wanted}: {e}")),
        }
    }
    if failed.is_empty() && json {
        return Ok(Some(Reply::Agents(done)));
    }
    if !json {
        done.iter().for_each(print_agent);
    }
    match failed.is_empty() {
        true => Ok(None),
        false => bail!("{}", failed.join("\n")),
    }
}

fn agents_of(stream: &mut UnixStream, scope: Option<ProjectId>) -> anyhow::Result<Vec<client::Agent>> {
    let Reply::Agents(mut all) = call(stream, &Request::AgentList)? else { bail!("unexpected reply") };
    all.retain(|a| scope.is_none_or(|scope| a.project == scope) && may_reach(a.project));
    Ok(all)
}

fn find_agent(
    stream: &mut UnixStream,
    scope: Option<ProjectId>,
    wanted: &str,
    prefix: bool,
) -> anyhow::Result<client::Agent> {
    pick_agent(agents_of(stream, scope)?, scope, wanted, prefix)
}

/// By its name or its id, in `scope`, or in every project without one. An archived agent does not hold its
/// name, so another one with it comes first. `prefix`: also by a unique start of its id.
fn pick_agent(
    all: Vec<client::Agent>,
    scope: Option<ProjectId>,
    wanted: &str,
    prefix: bool,
) -> anyhow::Result<client::Agent> {
    let fits = |a: &client::Agent| match prefix {
        true => !wanted.is_empty() && a.id.to_string().starts_with(wanted),
        false => a.id.to_string() == wanted,
    };
    let (mut named, others): (Vec<_>, Vec<_>) = all.into_iter().partition(|a| a.name == wanted);
    if named.is_empty() {
        named = others.into_iter().filter(fits).collect();
    } else if named.iter().any(|a| !a.archived) {
        named.retain(|a| !a.archived);
    }
    let found = named;
    let (missing, many) = match scope {
        Some(_) if prefix => ("in this project", "give more of its id, see: sw8shop agent ls"),
        Some(_) => ("in this project", "give its whole id, see: sw8shop agent ls --json"),
        None => ("here, name its project with --project", "name its project with --project"),
    };
    match found.len() {
        1 => Ok(found.into_iter().next().unwrap()),
        0 => Err(Error::new(ErrorCode::NotFound, format!("no agent {wanted:?} {missing}")).into()),
        _ => {
            Err(Error::new(ErrorCode::InvalidRequest, format!("more than one agent fits {wanted:?}, {many}"))
                .into())
        }
    }
}

fn find_terminal(stream: &mut UnixStream, prefix: &str) -> anyhow::Result<TerminalId> {
    let Reply::Terminals(all) = call(stream, &Request::TerminalList)? else { bail!("unexpected reply") };
    // An empty prefix fits everything: `kill "$unset"` must not find a terminal.
    let found =
        all.iter().map(|t| t.id).filter(|id| !prefix.is_empty() && id.to_string().starts_with(prefix));
    only_one(found.collect(), "live terminal", prefix)
}

fn only_one<T: Copy>(found: Vec<T>, what: &str, wanted: &str) -> anyhow::Result<T> {
    match found[..] {
        [one] => Ok(one),
        [] => Err(Error::new(ErrorCode::NotFound, format!("no {what} {wanted:?}")).into()),
        _ => {
            Err(Error::new(ErrorCode::InvalidRequest, format!("more than one {what} fits {wanted:?}")).into())
        }
    }
}

fn attach(mut stream: UnixStream, terminal: TerminalId, mode: AttachMode) -> anyhow::Result<()> {
    let size = match mode {
        AttachMode::Observe => Size { cols: 0, rows: 0 },
        _ => crossterm::terminal::size().map(|(cols, rows)| Size { cols, rows }).context("not a terminal")?,
    };
    let Reply::Attached(attached) = call(&mut stream, &Request::Attach { terminal, mode, size })? else {
        bail!("unexpected reply");
    };
    match sw8_terminal::attach(stream, mode, attached.size)? {
        AttachEnd::Detached => eprintln!("detached"),
        AttachEnd::Exited(Exit { code: Some(code), .. }) => eprintln!("the program ended with code {code}"),
        AttachEnd::Exited(Exit { signal: Some(signal), .. }) => {
            eprintln!("signal {signal} ended the program");
        }
        AttachEnd::Exited(_) => eprintln!("the terminal is gone, its exit code is unknown"),
        AttachEnd::Disconnected => bail!("lost the connection to the daemon"),
    }
    Ok(())
}

/// Connects and exchanges `Hello`, and starts the daemon when it does not run. A program in an agent or a
/// terminal of sw8shop never starts one: its own daemon ended, and a second one would not know it. Nor does
/// a command over SSH: a daemon started there would stay without the login session of this computer, so its
/// agents would have no keychain, browser or ssh-agent.
fn connect(home: &Home) -> anyhow::Result<(UnixStream, client::Daemon)> {
    let var = |name| std::env::var_os(name).is_some();
    match reach(home) {
        Err(e) if not_running(&e) && var("SSH_CONNECTION") => {
            let message = "the daemon is not running, start it on this computer: open sw8shop, or run any sw8shop \
                           command in a terminal there";
            Err(Error::new(ErrorCode::NotRunning, message).into())
        }
        Err(e) if not_running(&e) && !var("SW8SHOP_TERMINAL") => {
            if sw8_platform::raised() {
                bail!(
                    "the daemon is not running, and one that starts here would give its agents the rights of \
                     an administrator: open sw8shop, or run this in a normal terminal"
                );
            }
            start_daemon(home)
        }
        other => other,
    }
}

fn not_running(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Error>().is_some_and(|e| e.code == ErrorCode::NotRunning)
}

/// Connects and exchanges `Hello`.
fn reach(home: &Home) -> anyhow::Result<(UnixStream, client::Daemon)> {
    let path = home.daemon_socket();
    let terminal = std::env::var("SW8SHOP_TERMINAL").ok();
    let mut stream = match UnixStream::connect(&path) {
        // Windows says NetworkDown while the folder of the socket is missing.
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::NetworkDown
            ) =>
        {
            return Err(Error::new(ErrorCode::NotRunning, "the daemon is not running").into());
        }
        other => other.with_context(|| path.display().to_string())?,
    };
    let in_terminal = terminal.is_some();
    let terminal = terminal.and_then(|id| id.parse().ok());
    match call(&mut stream, &HelloFrom { hello: Hello::default(), terminal }) {
        Ok(Reply::Daemon(daemon)) => {
            if let Some(own) = daemon.own_project {
                let _ = OWN.set(own);
            }
            Ok((stream, daemon))
        }
        Ok(other) => bail!("unexpected reply: {other:?}"),
        // The daemon and this CLI are on the same computer, so the daemon takes the version of this CLI.
        Err(e) if e.downcast_ref::<Error>().is_some_and(|e| e.code == ErrorCode::UnsupportedProtocol) => {
            let message = match in_terminal {
                true => "the running daemon has another version of sw8shop than this CLI",
                false => {
                    "the running daemon has another version of sw8shop than this CLI, stop it with `sw8shop \
                     daemon stop`, and the next command starts this version"
                }
            };
            Err(Error::new(ErrorCode::UnsupportedProtocol, message).into())
        }
        Err(e) => Err(e),
    }
}

/// Sends one message and reads its reply. An `Error` reply becomes an `Err`.
fn call(stream: &mut UnixStream, message: &impl serde::Serialize) -> anyhow::Result<Reply> {
    frame::write(stream, &Frame::json(message)).context("the daemon closed the connection")?;
    let frame = frame::read(stream)?.context("the daemon closed the connection")?;
    match frame.parse()? {
        Reply::Error(e) => Err(e.into()),
        reply => Ok(reply),
    }
}

/// Another command may start one at the same time. Then this one ends, and both use the other.
fn start_daemon(home: &Home) -> anyhow::Result<(UnixStream, client::Daemon)> {
    let mut child = sw8_daemon::detached(home, &["daemon", "run"], "daemon.log")?.spawn()?;
    // The daemon hashes the installed addons before it listens.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match reach(home) {
            Err(e) if not_running(&e) => {}
            reached => return reached,
        }
        let log = home.logs().join("daemon.log");
        if child.try_wait()?.is_some_and(|ended| ended.code() != Some(ANOTHER_DAEMON.into())) {
            let text = fs::read_to_string(&log).unwrap_or_default();
            let last = text.lines().last().unwrap_or("no message");
            bail!("the daemon did not start: {}", last.strip_prefix("sw8shop: ").unwrap_or(last));
        }
        if Instant::now() > deadline {
            child.kill()?;
            bail!("the daemon did not answer in time, see {}", log.display());
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Returns when the next daemon can start: its end closes the connection.
fn stop_daemon(home: &Home) -> anyhow::Result<Reply> {
    match reach(home) {
        Ok((mut stream, _)) => {
            let reply = call(&mut stream, &Request::DaemonStop)?;
            let _ = stream.read(&mut [0]);
            Ok(reply)
        }
        // A daemon of another version cannot read `DaemonStop`.
        Err(e) if e.downcast_ref::<Error>().is_some_and(|e| e.code == ErrorCode::UnsupportedProtocol) => {
            let mut stream = UnixStream::connect(home.daemon_socket())?;
            sw8_platform::end_peer(&stream)?;
            let _ = stream.read(&mut [0]);
            Ok(Reply::Done)
        }
        Err(e) => Err(e),
    }
}

/// Prints what is in the reply, without the name of the variant.
fn print_json(reply: &Reply) {
    let value = serde_json::to_value(reply).unwrap();
    let content = value.as_object().and_then(|o| o.values().next()).unwrap_or(&value);
    println!("{}", json_plain(&content.to_string()));
}

/// JSON leaves DEL and the 8-bit controls, which some terminals read as escape sequences, as they are.
/// Outside strings JSON has no such characters, so each can become its own escape.
fn json_plain(json: &str) -> String {
    let shown = |c: char| match c.is_control() {
        true => format!("\\u{:04x}", c as u32),
        false => c.to_string(),
    };
    json.chars().map(shown).collect()
}

/// Text from a project folder, an addon or the network can carry escape sequences, which would act in
/// the terminal, for example on the clipboard. Only line breaks and tabs pass.
fn plain(text: &str) -> String {
    let shown = |c: char| match c.is_control() && c != '\n' && c != '\t' {
        true => c.escape_default().to_string(),
        false => c.to_string(),
    };
    // A program on Windows ends its lines with both.
    text.replace("\r\n", "\n").chars().map(shown).collect()
}

fn print_text(reply: &Reply) {
    match reply {
        Reply::Daemon(d) => {
            out!("running, pid {}, generation {}, version {}", d.pid, d.generation, d.version);
        }
        Reply::Project(p) => print_projects(std::slice::from_ref(p)),
        Reply::Projects(all) => print_projects(all),
        Reply::Conversations(all) => print_conversations(all),
        Reply::Addons(all) if all.is_empty() => out!("No addons. Enable one with: sw8shop addon enable ID"),
        Reply::Addons(all) => all.iter().for_each(|a| out!("{a}")),
        Reply::AddonPackage(p) => print_package(p),
        Reply::AddonPackages(all) if all.is_empty() => {
            out!("No addons installed. See the official ones with: sw8shop addon ls --official")
        }
        Reply::AddonPackages(all) => all.iter().for_each(print_package),
        Reply::OfficialAddons(all) => {
            for a in all {
                out!("{}  {}  {}", a.id, a.name, a.version);
            }
        }
        Reply::AddonOutput(output) => print!("{}", plain(&output.stdout)),
        Reply::AddonUse(using) => {
            let names = |names: &[String]| if names.is_empty() { "none".into() } else { names.join(", ") };
            out!("Running agents: {}", names(&using.agents));
            out!("Calls: {}", names(&using.calls));
            out!("Projects: {}", names(&using.projects));
            out!("It frees {} MB.", (using.releases + using.data) / 1_000_000);
        }
        Reply::AddonUi(ui) => print!("{}", plain(&ui.source)),
        Reply::Agent(a) => print_agent(a),
        Reply::Agents(all) => print_agents(all, &Names::default()),
        Reply::Text(text) => out!("{}", text.text),
        Reply::Chat(chat) => {
            if chat.more
                && let Some(first) = chat.items.first()
            {
                out!("Earlier ones: sw8shop agent chat AGENT --before {}", first.id);
            }
            chat.items.iter().for_each(print_item);
            if let Some(status) = &chat.status {
                out!("~ {} since {}", status.state, ago(status.since));
            }
            if let Some(s) = &chat.settings {
                let shown = |value: &Option<String>| value.clone().unwrap_or_else(|| "default".into());
                out!(
                    "~ model {}, effort {}, permission {}",
                    shown(&s.model),
                    shown(&s.effort),
                    shown(&s.permission)
                );
            }
            if let Some(problem) = &chat.problem {
                out!("! {}", problem.text);
            }
        }
        Reply::ChatItems { items, more, later } => {
            if *more && let Some(first) = items.first() {
                out!("Earlier ones: sw8shop agent chat AGENT --before {}", first.id);
            }
            items.iter().for_each(print_item);
            if *later && let Some(last) = items.last() {
                out!("Later ones: sw8shop agent chat AGENT --after {}", last.id);
            }
        }
        Reply::Terminal(t) => out!("{}", t.id),
        Reply::Terminals(all) => print_terminals(all, &Names::default()),
        Reply::Machines(all) if all.is_empty() => {
            out!("No machine yet. Add one with: sw8shop machine add TARGET")
        }
        Reply::Machines(all) => all.iter().for_each(print_machine),
        Reply::Machine(m) => print_machine(m),
        Reply::Connect(client::Connect::Done { machine }) => print_machine(machine),
        Reply::Logins { logins, others } => {
            if logins.is_empty() {
                out!("sw8shop let nobody in.");
            }
            for login in logins {
                let name = match (login.name.as_str(), login.machine) {
                    ("", Some(id)) => id.to_string(),
                    (name, _) => name.into(),
                };
                let access = if login.full { "full ssh access" } else { "can use sw8shop" };
                let since = login.since.map(|at| format!("  since {}", ago(at))).unwrap_or_default();
                out!("{name}  {access}{since}  {}", login.key);
            }
            match others {
                Some(0) => {}
                Some(1) => out!("1 other key, not added by sw8shop."),
                Some(n) => out!("{n} other keys, not added by sw8shop."),
                None => out!("Windows protects the file of these keys, so this list can lack some."),
            }
        }
        Reply::Notes(notes) => notes.iter().for_each(|note| out!("{note}")),
        Reply::Update(u) => {
            out!("version {}, automatic updates {}", u.version, if u.auto { "on" } else { "off" });
            if u.own_build {
                out!(
                    "This is an own build: it does not update itself. An update replaces it with the official one."
                );
            }
            match (&u.available, u.checked) {
                (_, None) => out!("not checked yet"),
                (Some(newer), Some(at)) => out!("{newer} is available, checked {}", ago(at)),
                (None, Some(at)) => out!("up to date, checked {}", ago(at)),
            }
            if u.running {
                out!("an update installs now");
            } else if u.when_idle {
                out!("the update waits for:");
                u.busy.iter().for_each(|b| out!("  {}: {}", b.name, b.why));
            } else if u.waiting {
                out!(
                    "the automatic update waits until the agents here are idle and no draft, terminal or addon page is open"
                );
            }
            if let Some(result) = &u.result {
                out!("last update{}: {result}", if u.failed { " failed" } else { "" });
            }
        }
        Reply::CallAnswer { .. } | Reply::Call(_) => {}
        Reply::Clis(all) => all.iter().for_each(print_cli),
        Reply::CliUpdate { .. } => {
            out!("The update started. See how it goes with: sw8shop agent update-cli")
        }
        Reply::Usage(all) => print_usage(all),
        Reply::Set { now: true } => {}
        Reply::Compacted { before, after } => {
            out!("Context {} -> {}", count(*before), count(*after))
        }
        Reply::Cleared { .. } => out!("The agent has a new conversation."),
        Reply::Set { now: false } => out!("The agent has it at its next start."),
        Reply::Notified { received: true } => {}
        Reply::Notified { received: false } => {
            out!("No window is open now. The notification waits until the user opens one.");
        }
        Reply::Withdrawn(all) if all.is_empty() => {}
        Reply::Withdrawn(all) => {
            out!(
                "The stop withdrew these messages before the agent read them. Send again what still counts:"
            );
            for message in all {
                out!("- {}", message.text.replace('\n', "\n  "));
                message.paths.iter().for_each(|path| out!("  --file {}", path.display()));
            }
        }
        Reply::Done => {}
        other => out!("{other:?}"),
    }
}

fn print_usage(all: &[client::AccountUsage]) {
    let rows = all.iter().flat_map(|usage| {
        let name = match &usage.account {
            Some(account) => format!("{} ({account})", usage.name),
            None => usage.name.clone(),
        };
        let read = usage.at.map_or("-".into(), ago);
        let windows = usage.windows.iter().map(|window| {
            let used = window.used.map_or("unknown".into(), |used| format!("{used}%"));
            let resets = window.resets.map_or("-".into(), after);
            vec![cut(&name, 30), cut(&window.name, 20), used, resets, read.clone()]
        });
        let none = usage
            .windows
            .is_empty()
            .then(|| vec![cut(&name, 30), "-".into(), "unknown".into(), "-".into(), read.clone()]);
        windows.chain(none).collect::<Vec<_>>()
    });
    table(&["PROVIDER", "WINDOW", "USED", "RESETS", "READ"], rows.collect());
}

fn print_item(item: &client::ChatItem) {
    let state = item.state.as_ref().map(|state| format!(" ({state})")).unwrap_or_default();
    out!("{}{state}  {}", item.kind, item.id);
    for line in item.text.lines() {
        out!("  {line}");
    }
}

/// One line per hit, so that an agent reads little.
fn print_hits(
    hits: &[client::SearchHit],
    more: u32,
    problems: &[client::SearchProblem],
    agents: &[client::Agent],
    limit: u32,
) {
    let name = |id: sw8_protocol::AgentId| {
        agents.iter().find(|a| a.id == id).map_or_else(|| id.to_string(), |a| a.name.clone())
    };
    for hit in hits {
        out!("{}  {}  {}  {}  {}", name(hit.agent), ago(hit.at), hit.kind, hit.item, hit.text);
    }
    for problem in problems {
        out!("! {}: {}", name(problem.agent), problem.text);
    }
    if hits.is_empty() {
        out!("No messages found.");
    } else if more > 0 {
        out!("{more} more. See them with --limit {}", limit.saturating_add(more).min(1000));
    }
}

/// The names that a list in text shows for ids. Only for showing: a lookup that fails leaves ids.
#[derive(Default)]
struct Names {
    projects: Vec<client::Project>,
    agents: Vec<client::Agent>,
    drafts: Vec<client::DraftInfo>,
}

impl Names {
    /// The projects, and with `terminals` also the agents and drafts that own terminals.
    fn ask(stream: &mut UnixStream, terminals: bool) -> Names {
        let mut names = Names::default();
        if let Ok(Reply::Projects(all)) = call(stream, &Request::ProjectList) {
            names.projects = all;
        }
        if !terminals {
            return names;
        }
        if let Ok(Reply::Agents(all)) = call(stream, &Request::AgentList) {
            names.agents = all;
        }
        if let Ok(Reply::Drafts(all)) = call(stream, &Request::Drafts) {
            names.drafts = all;
        }
        names
    }

    fn project(&self, id: ProjectId, short: usize) -> String {
        let found = self.projects.iter().find(|p| p.id == id);
        found.map_or_else(|| id.to_string()[..short].to_owned(), |p| p.name.clone())
    }
}

/// The live terminals: whose they are, what runs and how it is, with an id that `attach` takes.
/// A machine of the index by its ssh target or its id.
fn find_machine(home: &Home, target: &str) -> anyhow::Result<(UnixStream, uuid::Uuid)> {
    let mut stream = connect(home)?.0;
    let Reply::Machines(all) = call(&mut stream, &Request::MachineList)? else {
        anyhow::bail!("unexpected reply");
    };
    let found = all.iter().find(|m| m.ssh == target || m.id.to_string() == target);
    let id = found.with_context(|| format!("no machine {target}. See: sw8shop machine ls"))?.id;
    Ok((stream, id))
}

fn print_found(all: &[Found]) {
    if all.is_empty() {
        return out!("No other computer found, on Tailscale or on the local network.");
    }
    // The name is a claim. At the end of the line it cannot look like a target.
    for one in all {
        let state = match (one.connected, one.online) {
            (true, _) => "  connected",
            (_, true) => "",
            (_, false) => "  offline",
        };
        out!("{}  {}{state}  {}", one.target.as_deref().unwrap_or("-"), one.found.join(" and "), one.name);
    }
}

fn print_machine(machine: &client::Machine) {
    let kind = match machine.kind {
        client::MachineKind::RemoteSw8shop => "remote sw8shop",
        client::MachineKind::SshHost => "SSH host",
        client::MachineKind::Unknown => "unknown",
    };
    let name = machine.name.as_ref().or(machine.called.as_ref());
    out!("{}  {kind}{}", machine.ssh, name.map(|name| format!("  {name}")).unwrap_or_default());
}

fn print_terminals(all: &[client::Terminal], names: &Names) {
    if all.is_empty() {
        return out!("No live terminals.");
    }
    let short = short_len(all.iter().map(|t| t.id));
    let rows = all.iter().map(|t| {
        let agent = names.agents.iter().find(|a| a.terminal == Some(t.id));
        let (project, kind, name) = match (names.drafts.iter().find(|d| d.draft == t.project), agent) {
            (Some(draft), _) => (draft.title.clone(), "draft", "setup".to_owned()),
            (None, Some(agent)) => (names.project(t.project, short), "agent", agent.name.clone()),
            (None, None) => {
                let program = t.argv.first().map(std::path::Path::new).and_then(|p| p.file_name());
                (
                    names.project(t.project, short),
                    "terminal",
                    program.map_or("?".into(), |n| n.to_string_lossy().into()),
                )
            }
        };
        let state = t.status.as_ref().map_or("running".into(), status);
        vec![t.id.to_string()[..short].to_owned(), cut(&project, 20), kind.into(), cut(&name, 16), state]
    });
    table(&["ID", "PROJECT", "KIND", "NAME", "STATE"], rows.collect());
}

/// One agent, as `agent prompt` and `agent wait` answer: no lookup for names.
fn print_agent(a: &client::Agent) {
    out!("{}  {}", a.name, agent_state(a));
    notes(a, &a.id.to_string()[..7]);
}

fn print_agents(all: &[client::Agent], names: &Names) {
    if all.is_empty() {
        return out!("No agents.");
    }
    let short = short_len(all.iter().map(|a| a.id));
    let favorites = all.iter().any(|a| a.favorite);
    let rows = all.iter().map(|a| {
        let id = a.id.to_string()[..short].to_owned();
        let context = a.context.as_ref();
        let mut row = vec![
            id,
            cut(&a.name, 16),
            cut(&names.project(a.project, short), 20),
            a.provider.clone(),
            agent_state(a),
            cut(context.and_then(|c| c.model.as_deref()).or(a.model.as_deref()).unwrap_or("-"), 24),
            count(context.and_then(|c| c.tokens)),
            match a.auto_compact_waits {
                None => count(a.auto_compact),
                Some(waits) => format!("{}, then {}", count(a.auto_compact), count(waits.tokens)),
            },
            context.and_then(|c| c.at).map_or("-".into(), ago),
        ];
        if favorites {
            row.push(if a.favorite { "*".into() } else { String::new() });
        }
        row
    });
    let mut heads =
        vec!["ID", "NAME", "PROJECT", "PROVIDER", "STATE", "MODEL", "CONTEXT", "LIMIT", "LAST CALL"];
    if favorites {
        heads.push("FAVORITE");
    }
    table(&heads, rows.collect());
    for a in all {
        notes(a, &a.id.to_string()[..short]);
    }
}

/// Tokens in a word, and `-` for what a CLI does not tell.
fn count(tokens: Option<u64>) -> String {
    match tokens {
        None => "-".into(),
        Some(tokens) if tokens < 1_000 => tokens.to_string(),
        Some(tokens) => format!("{}k", tokens / 1_000),
    }
}

fn agent_state(a: &client::Agent) -> String {
    let state = run_state(a);
    let working = a.status.as_ref().is_some_and(|s| s.state == "working");
    match (a.limit, &state[..]) {
        (Some(limit), "limit") => limit.resets.map_or(state, |at| format!("limit, resets {}", after(at))),
        (Some(_), _) if !working && !a.archived => format!("{state}, cut off at a limit"),
        _ => state,
    }
}

fn run_state(a: &client::Agent) -> String {
    if a.archived {
        return "archived".into();
    }
    match (a.state, &a.status, &a.setup) {
        (AgentState::Running, Some(s), _) => status(s),
        (AgentState::Starting, _, Some(_)) => "setup".into(),
        (state, ..) => word(state),
    }
}

/// What a terminal gets for a key name, or the text itself. Arrows in the form that full-screen CLIs
/// take in both cursor modes.
fn key(name: &str) -> String {
    let lower = name.to_lowercase();
    let bytes = match &lower[..] {
        "enter" => "\r",
        "esc" | "escape" => "\x1b",
        "tab" => "\t",
        "shift+tab" => "\x1b[Z",
        "backspace" => "\x7f",
        "delete" => "\x1b[3~",
        "space" => " ",
        "up" => "\x1b[A",
        "down" => "\x1b[B",
        "right" => "\x1b[C",
        "left" => "\x1b[D",
        "home" => "\x1b[H",
        "end" => "\x1b[F",
        "pageup" => "\x1b[5~",
        "pagedown" => "\x1b[6~",
        _ => match lower.strip_prefix("ctrl+").map(str::as_bytes) {
            Some(&[letter @ b'a'..=b'z']) => return char::from(letter & 0x1f).into(),
            _ => name,
        },
    };
    bytes.into()
}

/// Why it does not run, or what it asks before it opens its conversation.
fn notes(a: &client::Agent, id: &str) {
    if let Some(problem) = &a.problem {
        out!("! {id} {}: {problem}", a.name);
    }
    if let Some(setup) = &a.setup {
        out!("? {id} {}: {setup} Attach to answer.", a.name);
    }
    if let Some(version) = &a.next_version {
        out!("~ {id} {}: its next start takes {} {version}", a.name, a.provider);
    }
    if let Some(old) = &a.runs_as {
        out!("~ {id} {}: its CLI runs as {old} until its next start", a.name);
    }
    if let Some(old) = &a.runs_in {
        out!("~ {id} {}: its CLI stays in {old} until its next start", a.name);
    }
}

fn after(at: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let left = at.saturating_sub(now.as_secs());
    match (left / 86400, left / 3600 % 24, left / 60 % 60) {
        (0, 0, m) => format!("in {m} min"),
        (0, h, m) => format!("in {h} h {m} min"),
        (d, h, _) => format!("in {d} d {h} h"),
    }
}

fn ago(at: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    match now.as_secs().saturating_sub(at) {
        seconds if seconds < 60 => "just now".into(),
        seconds if seconds < 3600 => format!("{} min ago", seconds / 60),
        seconds if seconds < 86400 => format!("{} h ago", seconds / 3600),
        seconds => format!("{} days ago", seconds / 86400),
    }
}

/// The copy and the original go apart, and both agents work on the same files.
fn warn_if_open(stream: &mut UnixStream, project: ProjectId, provider: &str, id: &str) -> anyhow::Result<()> {
    let Reply::Projects(projects) = call(stream, &Request::ProjectList)? else { bail!("unexpected reply") };
    let Some(project) = projects.into_iter().find(|p| p.id == project) else { return Ok(()) };
    let reply = call(stream, &Request::Conversations { folder: project.root })?;
    let Reply::Conversations(all) = reply else { bail!("unexpected reply") };
    let mut found = all.iter().filter(|p| p.provider == provider).flat_map(|p| &p.conversations);
    if found.any(|c| c.id == id && c.running == Some(true)) {
        eprintln!(
            "sw8shop: this conversation is still open in another program. The agent continues a copy, so the \
             two go apart."
        );
    }
    Ok(())
}

fn print_conversations(all: &[client::ProviderConversations]) {
    if all.is_empty() {
        out!(
            "No installed addon can list conversations. See the official ones with: sw8shop addon ls --official"
        );
    }
    let mut rows: Vec<_> = all.iter().flat_map(|p| p.conversations.iter().map(move |c| (p, c))).collect();
    rows.sort_by_key(|(_, c)| std::cmp::Reverse(c.updated));
    if rows.is_empty() && all.iter().any(|p| p.problem.is_none()) {
        out!("No conversations of this folder.");
    }
    let rows: Vec<_> = rows
        .into_iter()
        .map(|(p, c)| {
            let open = if c.running == Some(true) { "open now" } else { "" };
            let size = format!("{:.1} MB", c.bytes as f64 / 1e6);
            vec![c.id.clone(), p.provider.clone(), ago(c.updated), size, open.into(), cut(&c.title, 60)]
        })
        .collect();
    if !rows.is_empty() {
        table(&["ID", "PROVIDER", "LAST USED", "SIZE", "", "TITLE"], rows);
    }
    for p in all {
        if let Some(problem) = &p.problem {
            out!("{}: {problem}", p.name);
        }
    }
}

fn print_projects(all: &[client::Project]) {
    if all.is_empty() {
        return out!("No projects.");
    }
    let short = short_len(all.iter().map(|p| p.id));
    let home = std::env::home_dir();
    let here = innermost(all);
    let rows = all.iter().map(|p| {
        let root = match home.as_deref().and_then(|home| p.root.strip_prefix(home).ok()) {
            Some(inside) => Path::new("~").join(inside).display().to_string(),
            None => p.root.display().to_string(),
        };
        let row = vec![p.id.to_string()[..short].to_owned(), cut(&p.name, 24), word(p.state), root];
        match here {
            Some(here) => [vec![if p.id == here { "*" } else { "" }.into()], row].concat(),
            None => row,
        }
    });
    let head = ["ID", "NAME", "STATE", "FOLDER"];
    match here {
        Some(_) => table(&[&[""][..], &head].concat(), rows.collect()),
        None => table(&head, rows.collect()),
    }
    for p in all.iter().filter(|p| p.problem.is_some()) {
        out!("{}: {}", p.name, p.problem.as_deref().unwrap_or_default());
    }
}

fn status(s: &sw8_protocol::ProgramStatus) -> String {
    match &s.kind {
        Some(kind) => format!("{} ({kind})", s.state),
        None => s.state.clone(),
    }
}

/// How a state is written in JSON.
fn word(state: impl serde::Serialize) -> String {
    serde_json::to_value(state).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

/// The shortest start of the ids, at least 7 characters, that tells each from the others. All ids are
/// UUIDs.
fn short_len(ids: impl Iterator<Item = TerminalId>) -> usize {
    let all: Vec<String> = ids.map(|id| id.to_string()).collect();
    let unique =
        |n: usize| all.iter().map(|id| &id[..n]).collect::<std::collections::HashSet<_>>().len() == all.len();
    (7..36).find(|n| unique(*n)).unwrap_or(36)
}

fn cut(text: &str, most: usize) -> String {
    match text.chars().count() > most {
        true => text.chars().take(most - 1).chain(['…']).collect(),
        false => text.to_owned(),
    }
}

/// Aligned columns, two spaces apart.
fn table(head: &[&str], rows: Vec<Vec<String>>) {
    let mut widths: Vec<usize> = head.iter().map(|h| h.chars().count()).collect();
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let padded: Vec<_> =
            cells.iter().zip(&widths).map(|(cell, width)| format!("{cell:<width$}")).collect();
        out!("{}", padded.join("  ").trim_end());
    };
    line(head.to_vec());
    for row in &rows {
        line(row.iter().map(String::as_str).collect());
    }
}

/// The daemon installs it and then the official addons. It stops during the install, so this follows the
/// log of the run.
fn print_cli(cli: &client::Cli) {
    let shown = |version: &Option<String>| version.clone().unwrap_or_else(|| "version not known".into());
    let newest = cli.newest.as_ref().filter(|newest| cli.outdated && cli.installed.as_ref() != Some(newest));
    let newest = newest.map(|newest| format!(", {newest} is available")).unwrap_or_default();
    out!("{}  {} {}{newest}", cli.provider, cli.title, shown(&cli.installed));
    cli.old.iter().for_each(|old| out!("  {} still runs {}", old.name, old.version));
    if let Some(command) = &cli.command {
        out!("  sw8shop cannot update this install, run: {command}");
    }
    match &cli.state {
        None | Some(CliState::Unknown) => {}
        Some(CliState::Waiting { busy }) => {
            out!("  the update waits for:");
            busy.iter().for_each(|b| out!("    {}: {}", b.name, b.why));
        }
        Some(CliState::Running { step }) => {
            out!("  the update runs: {}", step.as_deref().unwrap_or("it starts"))
        }
        Some(CliState::Failed { problem }) => out!("  the update failed: {problem}"),
    }
}

fn update(home: &Home, when_idle: bool) -> anyhow::Result<Option<Reply>> {
    let (mut stream, _) = connect(home)?;
    let Reply::Update(checked) = call(&mut stream, &Request::UpdateCheck)? else { bail!("unexpected reply") };
    let Some(version) = checked.available else {
        let Reply::AddonPackages(updated) = call(&mut stream, &Request::AddonUpdate)? else {
            bail!("unexpected reply")
        };
        updated.iter().for_each(print_package);
        out!("sw8shop {} is up to date", checked.version);
        return Ok(None);
    };
    if checked.own_build {
        eprintln!("This replaces your own build with the official sw8shop {version}.");
    }
    if when_idle {
        return call(&mut stream, &Request::UpdateInstall { version, when: Some(CliWhen::Idle) }).map(Some);
    }
    call(&mut stream, &Request::UpdateInstall { version, when: Some(CliWhen::Now) })?;
    let log = home.0.join("update").join("log");
    let mut shown = 0;
    loop {
        let text = fs::read_to_string(&log)?;
        // Only whole lines: the run may be in the middle of one.
        for line in text.split_inclusive('\n').skip(shown).take_while(|line| line.ends_with('\n')) {
            shown += 1;
            match line.trim_end().strip_prefix("exit ") {
                Some("0") => return Ok(None),
                Some(_) => bail!("the update failed"),
                None => print!("{}", plain(line)),
            }
        }
        // Like the daemon: a run that left no end, such as one that was killed.
        let changed = fs::metadata(&log)?.modified()?.elapsed().unwrap_or_default();
        if changed > Duration::from_secs(20 * 60) {
            bail!("the update ended without a result");
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn print_package(p: &client::AddonPackage) {
    out!("{}  {}  {}{}", p.id, p.name, p.version, runs_agents(p.agents));
    if p.withdrawn {
        out!("  {} is not offered at the moment. It keeps working, and gets no updates.", p.name);
    }
}

fn runs_agents(runs: bool) -> &'static str {
    if runs { "  runs agents" } else { "" }
}

/// `installed`: all that this computer has.
fn print_selections(all: &[client::AddonSelection], installed: &[client::AddonPackage]) {
    if all.is_empty() {
        out!("No addons. Enable one with: sw8shop addon enable ID");
    }
    for s in all {
        let agents = runs_agents(installed.iter().any(|p| p.id == s.id && p.agents));
        match (&s.version, &s.problem) {
            (Some(version), _) => out!("{}  {version}{agents}", s.id),
            (None, Some(problem)) => out!("{}  -  {problem}", s.id),
            (None, None) => out!("{}  -", s.id),
        }
        for a in &s.actions {
            out!("  sw8shop addon run {} {}: {}", s.id, a.id, a.title);
        }
        for line in s.guide.iter().flat_map(|g| g.lines()) {
            out!("  {line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_host_name_of_the_local_network_is_a_target() {
        assert_eq!(local_target("Zoes-Mac-mini").as_deref(), Some("Zoes-Mac-mini.local"));
        for name in ["", "-oProxyCommand=x", "a;b", "$(b)", "`b`", "a b", "me@a", "a\nb"] {
            assert_eq!(local_target(name), None, "{name}");
        }
    }
}
