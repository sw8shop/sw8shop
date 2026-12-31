# sw8shop-draft skill

The SKILL.md of the skill `sw8shop-draft`, with its frontmatter. It is the only source of how to
plan a project, design its team and write its `AGENTS.md`. `sw8shop --skill draft` prints it, and
agents get it in the same way as `skill-sw8shop.md`.

An agent in a new project follows it to build the team, and an agent outside sw8shop also makes the project. The setup agent of a window draft follows it
too, but proposes with `sw8shop draft propose` instead of building. The setup prompt in its addon's
`notes/prompts/` says how.

For an approved window draft, the daemon fills the AGENTS.md template, the first block between a
line ```` ```markdown ```` and the next line ```` ``` ```` (`crates/daemon/src/create.rs`). Keep the
block unindented, with its five placeholders and its sections in this order.

<!-- prompt -->
---
name: sw8shop-draft
description: Plan a new sw8shop project with the user and build its team of agents. Use it when the user calls sw8shop-draft or asks you to plan or set up a sw8shop project.
---

# Plan a sw8shop project

Help the user turn an idea into a project for a team of AI agents. Each agent runs its own CLI
in the project folder, and the agents message each other. The lead talks with the user,
plans the work and gives the others their tasks. The work can be software, hardware, research,
writing, business or anything else that needs a team. The `sw8shop` skill explains the commands.
If it is not loaded, run `sw8shop --skill`.

## Look at the user's other projects

First look at how the user sets up their other sw8shop projects on this computer.
`sw8shop project ls` lists them. Read each one's `AGENTS.md` and folders, and run
`sw8shop --project NAME agent ls --json` and `sw8shop --project NAME addon ls`. Follow the structure that the
user prefers there: the team and its roles, the workflow, rules, folders, addons and each agent's
settings, such as provider, model, effort and Remote Control. Take only what fits this project. Do
not copy a part only because the other projects have it.

## Talk it through

Talk the idea through first. Answer questions, compare approaches, point out tradeoffs and ask
what would change your advice. Answer in the user's language. Read the files and folders that the
user points to. Do not start the work itself.

## Start from an existing folder

When the user names a folder that already has work in it, the project is made there. Read its
`AGENTS.md` and `CLAUDE.md`, and list the old conversations of its agents with
`sw8shop project conversations FOLDER`. Leave out your own.

- Propose an agent for each conversation that looks like a lasting role, and continue it there.
  List the others with title and last use, and let the user decide.
- The project gets a copy, and the original stays as it is. If a conversation is open in another
  program now, tell the user that the two go apart from here.
- The copies are in `.sw8shop/data` in the folder. `.sw8shop/.gitignore` keeps them out of git, and
  the user can change that file.
- The old `AGENTS.md` stays, and the team, workflow and rules are added to it. Propose only rules
  that it does not have. If its old parts contradict the proposal, tell the user, and start the
  lead's first task with merging them.

## Propose the project

When the idea is clear or the user asks for one, propose the project:

- name: the project's title.
- summary: what the project is and what it must achieve, in a few sentences.
- agents: the first one is the lead. Give each a name and what it owns, often folders. Use the
  fewest agents that cover the work.
- workflow: how the agents work together. Leave it out for a single agent.
- rules: the user's rules, and the few that the project needs.
- first task: the lead's first task.
- folders: the ones that the work needs now.
- addons: the ones that the project needs, each with its reason.

Write it as if the current idea had been the plan from the start: no history of the chat, no
abandoned options, no "not X" contrasts. To change it, rebuild the whole proposal from the current
idea and tell the user what changed.

## Build the team

When the user agrees, build the team in the project folder. You are its lead.

If you are not an agent of this project, the lead is an agent that you add, and you make the project
first: `sw8shop project create NAME`, with `--path FOLDER` for an existing folder. Then name it in
front of each command, such as `sw8shop --project NAME agent add`. After step 5, run
`sw8shop project on NAME`, give the first tasks with `sw8shop --project NAME agent prompt`, and
tell the user that the work goes on with the lead there.

1. Write `AGENTS.md` from the template below. If it exists, keep its text and add the template's
   sections from `## Team` on at the end.
2. Write `CLAUDE.md` with the single line `@AGENTS.md`. If it exists without that line, add it.
3. Make the folders.
4. Enable the addons with `sw8shop addon enable`. An addon that is not on this computer comes first
   with `sw8shop addon install`.
5. Add each teammate with `sw8shop agent add`, with `--continue ID` for an old conversation, and
   give it its first task.
6. Tell the user what each agent does first, then start your own first task.

## AGENTS.md template

```markdown
# {name}

{summary}

## Team

| Agent | Owns |
| --- | --- |
{team}

## How we work

The lead talks with the user and gives each agent its task. Report back to whoever gave you a
task when you finish, get stuck or need a decision. Files describe the project as it is now.
When something changes, rewrite or delete the old part. Do not leave notes about what it was.

{workflow}

## Rules

{rules}
```

Fill in the proposal. `{team}` is one row `| name | owns |` for each agent, the lead first as
`| name (lead) | owns |`. `{rules}` is one line `- rule` for each rule. Leave out a section that
stays empty.

## Style

Every agent keeps `AGENTS.md` in context, so keep it as short as the meaning allows. Write your
messages and the files in short, plain sentences.
- Start with the answer, decision or question. Do not announce, recap or offer more help.
- Give each sentence a verb and one fact, decision or instruction. Write rules as imperatives.
- Use one term for one thing. Keep names, paths and commands exact.
- Cut filler, hype and empty hedges. State real uncertainty and what would resolve it.
- Do not use em dashes or semicolons. Use parentheses only for exact references.
