# Archived agents

An archived agent is out of the way and not lost: it does not run, and the list hides it. Its settings and its conversation stay.
For the window and the phone.

```
v shop                       [on]
    o amy
    o bob
    + Add agent
    Archived  3                      <- only after "Show archived"
    - amy        Codex  (faded)
    - dan        Codex  (faded)
```

## Archive

- In an agent's menu "Archive agent" stands directly before "Remove agent…". For a selection: "Archive 3 agents", after Restart, with the number
  that is not archived yet. On the phone it is in the same sheets.
- No question when none of them works: nothing is lost, and Unarchive brings it back. The rows leave at once.
- When some work, one question in the place of the row, for a selection under its first row, the `.power-ask` pattern: "amy and bob work now. Archive stops
  them." with "Archive" and "Keep". An open call counts: "You are in a call with amy. Archive ends it."
- The open agent is archived: its chat stays in view, in the archived state below, so the main area does not jump.
- A failure stands in the error line, with the agent's name, and the others are archived.

## Show archived

- In the project's menu, after "Rename…": "Show archived (3)", and "Hide archived" while they show. None archived: no entry.
- They show at the end of the project's group, after "+ Add agent", under the small `--muted` line "Archived" with the count. This holds until the user hides them,
  for each project, on this device.
- All agents of a project are archived: above "+ Add agent" stands a small `--muted` button "3 archived agents", so the project does not look
  empty. A click shows them.
- They never show in the list otherwise, not in "needs you" counts, not in "Stops 3 agents" and not in an update of a CLI.

## How one looks

- The row as every agent's, with the dash of a stopped agent, at the opacity of a project that is off. It is a normal button all the same: a
  click opens it. The chosen one has the fill, and full opacity.
- Each archived row has its agent CLI at the right end, small and `--muted`: "Codex". An archived agent does not hold its name, so an "amy" of
  Claude and an archived "amy" of Codex can stand in one project. The head of an open archived one says it too: "amy", then small
  "Codex, archived".
- Its chat can be read. In the place of the message box stands: "amy is archived." with a strong "Unarchive". The head has no
  Call, Terminal, Restart or choice of a model.
- Its menu: "Unarchive agent" and "Remove agent…", nothing else. For a selection of only archived ones: "Unarchive 3 agents". In a mixed
  selection each action counts only the agents that it fits.

## Unarchive

- The row goes back to its old place. In a project that is on, the agent starts, unless it was stopped by hand before.
- **The name is taken now:** the archived row becomes the field of a rename, with the old name in it and selected. Under it: "shop has another agent named
  amy. Give this one a new name." Enter gives the name and brings it back in one step; Escape leaves it archived. From the chat it is the
  same field with the same line, in the place of the message box, beside "Unarchive".
- A selection: those with a free name come back. The others stay archived, and the error line says it once: "amy and bob stay archived: their names
  are taken. Unarchive them one by one."

## An agent that is only stopped

The same view, so a conversation can always be read.

- The conversation, and in the place of the message box "amy is stopped." with a strong "Start". The head keeps the name, the folder and ⋯, without
  Call, Terminal and the choices, which need a running CLI. An unsent text stays and is there again after the start.
- It ended by itself or could not start: the reason in `--state-blocked` in that place, wrapped, with "Try again". If the addon
  offers a setup such as a login, its button stands first.
- Its project is off: "shop is off." with "Turn on".
- While it starts: "Starting…", the button is disabled. The conversation stays in view and keeps its place, and the message box comes back
  when the agent can take a message.
- No conversation yet: "No messages yet." in `--muted` above it.
- An agent that runs only in a terminal has no chat to read: a dark screen with "Start agent".

## Phone

- The same rows, 40px high. In the selection mode, archived rows can be selected too when they show.
