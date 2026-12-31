# sw8shop

sw8shop runs a team of coding agents in your project folder: Claude Code, Codex and Antigravity, with your own
logins. The folder keeps the agents, their roles and their conversations, so you can move it to another Mac and
the team continues there.

<p>
  <img src="website/images/window.png" width="73%" align="top" alt="The window of sw8shop. The sidebar lists the project storefront with four agents. The chat of the agent cart shows its code change, a message from the reviewer, and a question: may it run the cart tests?">&nbsp;&nbsp;
  <img src="website/images/phone.png" width="21.7%" align="top" alt="A call with the agent cart on the iPhone. It speaks while it runs the cart tests. Below are the keys Mute, Hang up and Speaker.">
</p>

The pictures show today's interface with a made-up project.

## What is different

- **The team belongs to the project.** A copy of the folder is a second team that knows everything so far.
- **Agents of different companies work together.** They send each other tasks and reviews in one project.
- **It uses the real CLIs.** Each agent has a chat, and you can move it into its own terminal at any time.
- **Agents go on without the window.** They run in the background, and continue their conversations after a restart.
- **You can reach them from elsewhere.** Another computer or an iPhone shows the same projects over SSH.
- **You can call them.** Talk with an agent from the window or the iPhone while it works.

The [documentation](https://sw8shop.com/docs/) explains every feature.

## Install

sw8shop runs on Macs with Apple silicon and on Windows 11 on x64.

On macOS:

```sh
curl -fsSL https://sw8shop.com/install | sh
```

On Windows, in PowerShell:

```powershell
irm https://sw8shop.com/install.ps1 | iex
```

The script checks the signature of the release and installs it for your user only.
[Installation](https://sw8shop.com/docs/install/) says what goes where, how updates work and how to uninstall.

## Start a project

Install and sign in to the CLI of at least one agent. Then open sw8shop, click your computer in the sidebar and
install the addon of that agent in the **Addons** tab.

Choose **+ Start new project** and describe your idea. An agent proposes the folders, the team and the addons,
and only your approval creates the project. If you already worked in a folder with one of these CLIs, its old
conversations can [go on as agents](https://sw8shop.com/docs/import/).

The same from a terminal:

```sh
sw8shop addon install claude
sw8shop project create shop --path ~/code/shop
sw8shop addon enable claude --project shop
sw8shop agent add lead --provider claude --project shop
sw8shop project on shop
sw8shop agent prompt lead "Read the code and suggest a first task." --project shop --wait
```

`sw8shop --help` lists the commands, and `sw8shop --skill` prints the guide that agents get.

## How it is built

```mermaid
flowchart LR
  window[Window] --> daemon
  cli[sw8shop command] --> daemon
  phone[iPhone app] -- SSH --> daemon
  other[Another computer] -- SSH --> daemon
  daemon[Daemon] --> addons[Addons]
  addons --> agents[Claude Code, Codex, Antigravity]
  daemon --> folder[(Project folder)]
```

- The **daemon** (`crates/daemon`) runs on each computer. It owns the projects, the agents and their terminals.
- The **window** (`app/`) and the **iPhone app** (`mobile/`) show the same page and share one client
  (`crates/client`). Everything that they do with sw8shop itself also works with the `sw8shop` command.
- An **addon** (`addons/`) adds one ability, such as a kind of agent, the files of a project or dictation.
  `crates/contract` defines how its program talks with the daemon.

It is written in Rust, with the system's web view for the page and Swift around it on the iPhone.

## Advanced settings

- `SW8SHOP_HOME` is the folder of sw8shop's own data, `~/.sw8shop` by default.
- `SW8SHOP_DISCOVERY=off`, set before the daemon starts, stops it from announcing the computer's name and ID on the
  local network. With a custom `SW8SHOP_HOME` it announces nothing unless you set `SW8SHOP_DISCOVERY=lan`.
- For releases of your own, put their `https://` or `file://` address into `~/.sw8shop/update/url`, and a line
  `sw8shop ssh-ed25519 <public key>` of the key that signs them into `~/.sw8shop/update/allowed_signers`. Each one
  replaces the public value, for updates and official addons.

## Build from source

The source is public under [MITNC-1.0](LICENSE). The docs say more about how to
[build sw8shop](https://sw8shop.com/docs/build/) and [an addon](https://sw8shop.com/docs/addons/build/).

You need [Rust through rustup](https://rustup.rs) and one of these:

- **A Mac with Apple silicon** and Apple's command line tools: `xcode-select --install`.
- **Windows on x64,** Git for Windows, and the Build Tools for Visual Studio with the workload "Desktop development with
  C++".

Each official addon is a submodule at `addons/<id>`, with its own repository:
[claude](https://github.com/sw8shop/addon-claude), [codex](https://github.com/sw8shop/addon-codex),
[antigravity](https://github.com/sw8shop/addon-antigravity), [files](https://github.com/sw8shop/addon-files),
[notes](https://github.com/sw8shop/addon-notes), [machines](https://github.com/sw8shop/addon-machines) and
[dictation](https://github.com/sw8shop/addon-dictation). So clone with `--recurse-submodules`. The setup downloads Zig, CMake and the parts that Dictation needs into `.tools/`, which can take
a while. With everything built, the folder takes about 7 GB. On a Mac:

```sh
./scripts/setup.sh     # Once: downloads the build tools
./scripts/check.sh     # Format check, lint, build and tests
./scripts/package.sh   # The CLI and the app, in dist/
```

On Windows, one command runs the setup and builds the CLI and the app. The checks run on a Mac.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package.ps1
```

This packs one addon, here Claude Code. On a Mac:

```sh
mkdir -p dist/addons
sh packaging/pack-addon.sh addons/claude dist/addons target/release/sw8shop
```

On Windows:

```powershell
New-Item -ItemType Directory -Force dist\addons
powershell -ExecutionPolicy Bypass -File packaging\pack-addon.ps1 addons\claude dist\addons target\release\sw8shop.exe
```

A build that you start by hand uses the data of the sw8shop that you have installed, with its projects and agents. To
try it apart, give it a folder of its own. Keep the path short, because macOS limits a socket path to 103 bytes. The
tests do this themselves. On a Mac:

```sh
export SW8SHOP_HOME=$(mktemp -d /tmp/sw8-XXXXXX)
target/debug/sw8shop project ls
target/debug/sw8shop daemon stop   # Before you delete the folder
rm -r "$SW8SHOP_HOME"; unset SW8SHOP_HOME
```

On Windows:

```powershell
$env:SW8SHOP_HOME = "$env:TEMP\sw8-try"
New-Item -ItemType Directory $env:SW8SHOP_HOME
target\release\sw8shop.exe project ls
target\release\sw8shop.exe daemon stop   # Before you delete the folder
Remove-Item -Recurse -Force $env:SW8SHOP_HOME; Remove-Item env:SW8SHOP_HOME
```

To build and install your own build in place of the installed sw8shop, run one of these in a normal terminal, not in
sw8shop and not over SSH:

```sh
./scripts/package.sh --install
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package.ps1 -Install
```

An own build never updates itself. `sw8shop update` replaces it with a release. On Windows, it adds nothing to the
`PATH`, the Start menu or Installed apps. To remove it there, run:

```powershell
powershell -ExecutionPolicy Bypass -File "$env:USERPROFILE\.local\bin\sw8shop-uninstall.ps1"
```

[app/README.md](app/README.md) describes the desktop app, [mobile/README.md](mobile/README.md) the iPhone app, and
[notes/prompts](notes/prompts/) holds the built-in prompts.

## Write an addon

An addon is a folder with a manifest, `sw8shop-addon.toml`. It can have a program with actions and a panel in
JavaScript. [Write an addon](https://sw8shop.com/docs/addons/write/) starts from
[addon-example](https://github.com/sw8shop/addon-example), a complete small one.

## Security and privacy

- Every program under your user account can use the `sw8shop` command with your full rights, and so can every agent.
  sw8shop is not a sandbox. Run only agents, addons and programs that you trust.
- The hidden `.sw8shop` folder of a project holds the full conversations of its agents. Look through it before you
  share the project. sw8shop keeps them out of Git with `.sw8shop/.gitignore`, unless Git already tracks them.
- sw8shop has no account, no tracking and no server that gets your messages. What you write to an agent goes to the
  company behind it. [Privacy](https://sw8shop.com/privacy/) says exactly what goes where.

Report a security problem in private to privacy@sw8shop.com. See [SECURITY.md](SECURITY.md).

## Contributing

Code from outside is not taken yet. See [CONTRIBUTING.md](CONTRIBUTING.md).

## Licence

sw8shop is under the [MITNC-1.0 licence](LICENSE), also called MIT + NO CLAUDE. Everyone may use, change and pass on
sw8shop, except Anthropic and those who act for it. You may use sw8shop with Claude Code for your own work. Parts made by
others keep their own licences, and each package contains their texts. The font Tektur keeps the OFL.

The licence does not cover the name sw8shop and its logo: a changed version uses a name and a logo of its own.

sw8shop is an independent project. It is not affiliated with Anthropic, OpenAI or Google.
