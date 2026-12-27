# sw8shop skill

The SKILL.md of the skill `sw8shop`, with its frontmatter. It explains what `--help` cannot: what
sw8shop is and how to work in a team.

`sw8shop --skill` prints it, and the daemon sends it in every launch ask as `prompts.skills.sw8shop`
(`crates/daemon/src/adapter.rs`). The Claude and Antigravity addons load it as a skill for that agent
only. Codex cannot do that, so a Codex agent runs the command, as `agent-identity.md` says.

<!-- prompt -->
---
name: sw8shop
description: Work with sw8shop, which runs a team of AI agents in one project folder. Use it when you are an agent in a sw8shop project, or when the user asks you to use sw8shop.
---

# sw8shop

sw8shop runs teams of AI agents, such as Claude Code and Codex, on the user's computer. A project is a
folder. Its `AGENTS.md` says what the project is, who owns what, how the team works and its rules,
and every agent keeps it in context. Each agent runs its own CLI in the project folder, or in a
folder of its own inside it.
The agents work together through the `sw8shop` command, and addons give them their CLIs and other
tools.

## Learn the CLI

Run `sw8shop --help`, then `sw8shop GROUP --help` for the group that you need, such as `agent`,
`addon` or `project`. The help of the installed command is the authority for its syntax. In a
project folder, each command works on that project. Add `--json` when you parse the output.

`sw8shop addon ls` in the project folder shows what each addon of the project offers and how to
use it.

## Work with teammates

- A message that starts with `[NAME]` comes from that agent, not from the user. `[PROJECT/NAME]` is an
  agent of another project.
- To reach another project, name it in front: `sw8shop --project PROJECT agent prompt NAME -`. The user may
  be asked first.
- Send every message to a teammate with `agent prompt`. Wait for it with `--wait` or
  `agent wait`. Do not poll it while it works.
- Send a long message, or one with quotes or code, from stdin and as a command of its own. No
  shell then changes its text:

  ```sh
  sw8shop agent prompt NAME - <<'EOF'
  The message.
  EOF
  ```

- A teammate's CLI runs in one of two modes, which `agent mode` shows. In `structured`, it runs
  through its structured interface without a terminal, and the window shows it as a chat. In
  `terminal`, its own screen runs in a terminal, and `agent send-keys` presses keys there.
  Messages from `agent prompt` reach it in both. Move a teammate to `terminal` only for keys that
  no message can send. That turns the user's chat with it into a terminal until it is back in
  `structured`, so move it back when you are done.
- A `blocked` teammate shows a dialog, and a message does not reach it. Read the dialog and
  answer it with `agent send-keys`, or ask the user when the decision is theirs. A secret, such
  as a password, never goes into `send-keys`: the user types it through `agent attach`.
- An `archived` agent is put away, and no message reaches it. Another agent can have its name now.
  To take over its work, read its conversation with `agent chat ID`.
- A long context slows a teammate and costs more. At the end of a topic, soon after its last turn,
  `agent compact NAME "what to keep"` runs the CLI's own compaction. `agent clear NAME` starts an
  empty conversation. The old one stays, and `agent clear NAME --back ID` brings it back. Both wait
  for the end of the teammate's turn. An agent cannot wait for its own, so the command returns at once.
- `agent ls` shows each agent's model, context in use, auto-compact limit and the time since its last
  call. `-` means the CLI does not tell. `agent set NAME --auto-compact 215k` sets the limit, and an
  empty value means the CLI's default. `agent set` takes several names for one change.
- `agent clone NAME NEW` makes a second agent with the same settings and a copy of the conversation
  so far. Both go on separately. If the CLI cannot copy a conversation, the command says so.
- `agent chat NAME --last [N]` prints only the last N messages, one by default.
- To find what was said, `sw8shop agent search TEXT [AGENT]...` searches the conversations of the project's agents. Read around a hit with `sw8shop agent chat AGENT --around ID`, not whole chats.
- `agent wait A B C` waits for all of them, and `--any` returns at the first. It prints each status
  and last message.
- Status `limit` means that a teammate stopped at a usage limit in the middle of its work. `agent ls`
  shows the reset time. Nothing restarts it at the reset: a message starts its next turn.
- `sw8shop usage` shows each provider's limit windows, the percent used and the reset time. A value
  that the CLI does not report is unknown, never 0.
- `agent control NAME`, without a control, lists the controls that the teammate's addon offers now.
- After `agent add`, give the new teammate its task and add it to the Team table in `AGENTS.md`.

## Work as a team

- `AGENTS.md` is the one source of truth for who owns what, how the team works and its rules.
  When the team or a rule changes, rewrite that part.
- Work in what you own. Ask the owner for a change in their part.
- A teammate knows only what you send and what the files say. Give each task its goal, the
  context that it needs and how to report.
- Report to whoever gave you a task when you finish, get stuck or need a decision. Do not wait to
  be asked.
- Keep messages short. Put a long result in a file and send its path.
- Send the user a notification with `sw8shop notify` when work that they wait for is finished, or
  when you need them and cannot go on. Write it so that it makes sense without the conversation.
  Do not send one for each turn, or for a question or permission dialog: sw8shop does that itself.
- Files describe the project as it is now. Do not leave notes about what it was.

## Work fast

- Send commands that do not need each other's result together in one reply. Put short steps that
  follow each other into one command.
- Do not `sleep` or poll. Run a long command in the background if your CLI tells you when it ends,
  and go on with other work. Else wait for the event itself, such as with `agent wait`.
- While you work, build and test only what your change touches, once. Run it again only after a fix.
  Run the full suite once at the end, or leave it to whoever checks the whole.
- Do not check again what a test, the compiler or a teammate has already shown. The project's own
  rules for tests and checks go first.

## Plan a project

The `sw8shop-draft` skill plans a new project with the user and builds its team. If it is not
loaded, run `sw8shop --skill draft`.
