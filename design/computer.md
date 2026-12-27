# The page of a computer

What shows when a computer is chosen and no project. The same for this computer, a remote sw8shop and on the phone.

```
sidebar                    | This computer |  Machine store   Addons   Settings
v This computer  [gear]    |-------------------------------------------
    + Start new project    |  the chosen tab, for this computer only
  v shop                   |
      amy                  |
```

## Way in

- A click on the computer's name opens its page. Only the chevron folds, as with a project's name.
- **The gear** at the right end of each computer's row opens the same page at Settings. It is always there and not only on hover, also when the computer is folded or not connected: 28px, on touch 44px, an 18px line icon in `--muted`,
  the ground `--hover` under the pointer. Label and title: "Settings of NAME". A count stands before it, and it ends at the same right edge as the switches of the projects.
- The row has the fill `--tab` only while the computer's own page shows. A folded computer with the open project in it has no fill, because it would look as if its page were open. It says where the user is behind its name, small
  and `--muted`: "› shop". That is cut first, never the name.
- "Add a remote sw8shop…" and "Refresh" stand at the end of the sidebar.
- The page opens on the tab that was used last on a computer's page, at first on the first tab.
- At launch the main area stays blank.
- The name in front of the tabs is the heading of the page, see below. Settings says the connection.
- "Start new project" and "Notifications" are no part of this page. They show no tabs at the top, and their own row has the fill.
- A computer that is only discovered has no page: its row opens the form to add it.

## Whose tabs these are

Addons and Settings exist for a project and for a computer, so the name of the one that they belong to stands in front of the tabs, in the window as in the bar of the phone.

- `--text` at 720, `--size-body`, at most 12em and cut, 14px before a 1px `--line` of 18px height, then the tabs. For a project of another computer the title says "shop on MacBook". It is a heading and no button.
- **The way from one to the other:** the last line of a project's Settings is "These settings are for shop only.", small and `--muted`, with a plain button "Settings of MacBook", or "Settings of this computer". On the phone too.

## Tabs


- First one tab for each addon that has a page for a computer, in the order of a project's tabs, such as Machine store. Then
  Addons, then Settings. Machine store is not installed: no tab.
- A computer that is not connected: the tabs stay. Settings works, with "Connect again" and "Forget…". The others say "LAPTOP is not
  connected." with "Connect again".
- **Machine store:** its cards without the On/Off switch, because that belongs to a project. No card looks off. The line on top
  has no sentence, only Refresh at the right, and errors. Rename, Remove and "Add an SSH host" are there as in a project.
- Under the form "Add an SSH host" stands a plain button "Add a remote sw8shop…" with the small `--muted` line "Another computer that runs
  sw8shop. It connects over your own ssh." It opens the window's own form at the end of the sidebar, in sight and with the focus in it. It exists only on this computer's page, because the form connects this computer. So a remote sw8shop's
  page and the phone do not have it.
- The sidebar has the same button, because it is the only way without Machine store. Both open the one form.
- **Addons:** the hint is "Turn them on for each project in its own Addons tab." Each addon has Uninstall.

## One computer, reachable everywhere

- **The row** shows only the computer's name, "Studio", never user@host. Two with the same name: each has its host small and `--muted` under it. The title is the address in use.
- **Under the name,** small and `--muted`: "Connecting…", then nothing. When it switches to another address there is no notice: the call and the chat go on as after any short gap.
- **No address answers:** the row says "Does not answer". In its group, wrapped, `--muted` and not in the color of an error, because mostly nothing is broken, then "Try again":
  - It has only home addresses: "It may be off or asleep. Outside your home network sw8shop cannot find it yet: turn on Tailscale on NAME and on this iPhone, then connect once at home." With a second plain
    button, "Add another address…", which opens the form with the user and the port in it.
  - It has others too: "It may be off, asleep or without a network." With a Tailscale address among them also: "Or Tailscale is off, there or on this iPhone."
  - "this iPhone" is "this computer" in the window. The same text stands on its page.
- **Its page, Settings:** "Address" has the one that the user typed, with "Change…". Under it small and `--muted` the ones that it told by itself, one per line, the one in use with "in use" behind it. Nothing to edit there.
- Other failures have the words and steps of [connecting](connect.md).

## Start at login

A row in Settings, directly after "sw8shop" with its version, on the page of every connected computer, also on the phone. Off by default.

- "Start at login", then the switch with the look of the one for Notifications. Behind it, small and `--muted`, one sentence for the state. "This computer" is NAME on the page of another one:
  - On: "sw8shop starts in the background when you log in to this computer, and its agents go on."
  - Off: "After a restart of this computer, its agents wait until sw8shop is opened there."
- No question: it changes nothing before the next login. The switch turns at the press and goes back if it fails, with the reason under it in `--state-blocked`.
- The switch shows what the system really has. The user turned it off in the settings of the system: it is off here too, without a complaint, because that was their choice.
- The user turns it on here and the system does not allow it: the switch stays off, and under it stands in `--state-blocked`: "macOS does not allow it. Turn sw8shop on in System Settings > General > Login Items." On Windows: "Windows does not allow it. Turn sw8shop on in Settings > Apps > Startup." It goes when the switch is on.
- An older sw8shop that does not know it: no row.

## Seen on the local network

A row in Settings, directly after Notifications, or after New projects where that row is absent. It belongs to the computer of the page, so it stands on the page of each one, also on the phone.

- "Local network", then the switch, with the look of the one for Notifications. Behind it, small and `--muted`, one sentence for the state:
  - On: "sw8shop tells others there its name, and finds them."
  - Off: "sw8shop tells nobody there about it, and finds nobody. Adding by address still works."
  - Not "nobody sees it": a Mac with Remote Login shows its name by itself, and the phone lists such Macs.
- No question: it stops nothing and can be taken back at once. The switch turns at the press and goes back if it fails, with the reason under it in `--state-blocked`.
- The computer is not connected: the row is absent, as for everything that only its daemon knows.
- Off on this computer, the form "Add a remote sw8shop" says at the place of the found computers, small and `--muted`: "This computer does not look for others. Turn on Local network in its Settings."
  Tailscale's computers still show. The phone looks by itself, so its sheet does not have this line.

## The name of a draft

- "Rename…" in its menu, on the phone after a long press, and the field in the row, as for an agent. Until it has a name: "New project".
- The menu has "Delete draft…" too, with its question in the row. The row has no × for it: the name gets the room, and nobody hits it beside the switch.
- A draft has one name. It shows in the row and in the form of the proposal, and is the project's name. The setup agent gives it, but never over one from the user. An empty field gives
  it back to the setup agent. The folder stays as proposed. A name that is not allowed is refused under the field.

## A draft on a narrow screen

Up to 600px the chat and the proposal take turns, each over the full width.

- The head has one button before ⋯: "Proposal" in the chat, "Chat" in the proposal, 44px high. Without a proposal it is absent.
- A proposal that the user has not seen yet makes "Proposal" strong. It does not switch by itself, because the user may be writing. Only a draft that is opened from the list with such a proposal opens in it.
- The proposal scrolls, and its foot with "Create project" stays in sight. The message box is only in the chat.
- To switch loses nothing: an unsent message, an open edit of the proposal and both places in the scroll stay.

## An update of sw8shop

A row under the computer's name, the first one, above those of the CLIs. It has their look, place and states (`cliRow` in `host.html`), on every computer and on the phone.

- **There is one:** "Update sw8shop" and small "0.1.23". Title: "Installed: 0.1.22". It shows with the automatic update on too, while that one waits.
- **A press:** always asks once. None works: "The update stops all 5 agents, and they continue their conversations." with "Update" strong and "Cancel". Some work: "2 of 5 agents
  work now: amy, bob. The update stops all agents, and they continue their conversations." with "Update when they are idle" strong, "Update now" and "Cancel". An open call adds "Your
  call with amy ends.", a terminal without an agent "The program in bash ends."
- **The phone's app is too old for it,** if the phone can know it: the question starts with "sw8shop 0.1.23 needs a newer app on this phone. Update it in TestFlight first." in
  `--state-blocked`. The buttons stay.
- **Waits:** "Waits for 2 agents" and "Cancel".
- **Runs:** "Updating sw8shop…" It stays while the connection drops and comes back, instead of "Not connected". After 2 minutes without a connection the normal
  "Not connected" takes over.
- **Failed:** the reason, then "0.1.22 goes on.", "Try again" and "Close". Close hides it until the window or the app opens again.
- **Done:** the row goes. On this computer the open window is still the old one: "Open this window again to use 0.1.23.", small and `--muted`, in the place of the row until the user does.

## Uninstall

- A plain button "Uninstall…" at the right end of the addon's first line, not in `--state-error`: it asks first.
- One inline question in the row, the `.power-ask` pattern, and one yes. Each line only if it is true, in this order:
  1. "Uninstall Claude Code from this computer?" at 650.
  2. "Stops 3 agents: shop/amy, shop/bob, beta/cleo." in `--state-blocked`. More than 5: "and 4 more". An open call that
     needs the addon: "Ends the call with shop/amy." in the same color.
  3. "Leaves 2 projects: shop, beta."
  4. "Deletes what it keeps on this computer, 2.7 GB."
  5. "What it wrote in a project stays there." For agents: "The agents stay in their projects with their
     conversations, and can start again when the addon is back."
- The buttons: "Uninstall", strong, and "Keep", which has the first focus.
- The lines come from the daemon when the question opens: "Looking what uses it…" until then, without "Uninstall". If something changed before the
  yes, the question shows the new lines and asks again.
- While it works: "Uninstalling…", the button is disabled. Then the row goes, and an official addon stands again under "Official
  addons". A refusal shows under the row in the daemon's words.

## Phone

- A tap on the computer's name in the list opens its page. The bar at the bottom has back, the computer's name, then the tabs, as for a project.
- The list then has no bar at the bottom of its own, except while agents are selected.
- "Notifications on this phone" belongs to no computer. Its line stands in the list, under "Refresh", with the switch at the right end and its small
  sentence under it.
