# Favorite agents, and the voice in a draft

Window and phone.

## Favorites

- In an agent's menu ("⋯", and the menu or sheet of its row) the first item is "Add to favorites" or "Remove from favorites". No question.
- In the list a filled star, 11px, `--muted`, stands 6px after the name. Label: "Favorite".
- A collapsed project shows its favorites under it, in their usual order, with the same rows, states and second lines. No "+ Add agent". The chevron stays closed, and the project's count stays that of all agents.
  Without a favorite it looks as always. An expanded project shows all. A folded computer shows nothing.
- The mark belongs to the daemon, so the CLI and the phone see it.

## The order of agents

The user drags an agent's row within its project. The order is kept in the project: window, phone and CLI show the same, and favorites follow it. A new agent stands at the end.

- **Window:** the drag starts after 4px with the button down; less is a click.
- **Phone:** a long press lifts the row. Moving the finger then drags it; letting go without moving opens its menu, as a long press does today. A finger that moves at once scrolls.
- The lifted row follows the pointer on `--field` with a 1px `--edge`. A 2px `--here` line shows where it will stand. The list scrolls near its top and bottom. Escape, or a drop outside the project, leaves all as it was.
- In a collapsed project favorites can be dragged too: the one moved goes directly before or after the one it was dropped at.

## A draft's chat

"Call" in the head and "Dictate" in the message box, at the same places, with the same look and conditions as in every chat, also on a fresh install without a project. On a narrow screen the head is
name, Call, "Proposal", "⋯".
Before the first message there is no head: "Call" is an icon button beside "Dictate", left of "Send". A press on it, or on "Dictate", starts the draft's agent without a message, and the chat that opens calls or dictates. Without the Dictation addon that is said, with "Install…", which opens the computer's Addons page.
