# The chat

Who said what is clear at a glance. For the window and the phone, from one page. Colors and sizes are names from
`app/ui/tokens.css`, so a dark theme needs no new design.

| Who | Side | Look |
|---|---|---|
| The user | right | a bubble in `--tab` |
| This agent | left | no bubble |
| Another agent | left | a thin outline, its name, two lines of its text |
| Nobody: a call, a notice | middle | small and `--muted` |

All stand in one column of 760px. 18px stand under each of them, and 6px between a line of tools and what follows. The time uses the 18px,
so nothing moves when it shows.

## The user

- As wide as its text, at most `min(78%, 560px)`, on the phone 85%. `padding: 8px 14px`, `--r-tile`, and 4px at the corner bottom right. A code block has `--field`,
  smaller corners and the full width, so the two never look alike.
- Its text starts at the left inside the bubble, also in a long one.
- "Spoken" stands small and `--muted` under the text at the right.
- Queued: a dashed 1px `--edge` line without a ground, `--muted` text, and under it "Goes after this turn", visible and not only as a title.
- **Send now:** a plain small button under the last waiting message, at the right, 6px under "Goes after this turn", which stands at its left in the same line. 28px high, 44px on touch. Its title: "amy reads it now, without waiting for the running step."
  One button for all that wait. After the press it reads "Sending…" and is disabled. It goes when the agent has read them. It asks nothing: the agent keeps working. Absent where the CLI cannot, and while a question of the agent is open.
- Files stand under the bubble at the right, 6px apart, as in [files](files.md). A message with files only has no bubble.

## This agent

- Its text, code, tables and files keep the left edge, with 56px free at the right; on the phone the full width. A wide table scrolls in itself.
- Lines of tools and plans stand at the left edge.

## Another agent

- A message that sw8shop delivered from an agent. Its `[core] ` goes, and the name stands above the text, `--text` at 650.
- 1px `--line`, `--r-control`, no ground, `padding: 7px 12px`, `--size-small`, `--muted`, as wide as this agent's text; on the phone 24px less than the column.
- More than two lines: it shows two, and a small "›" after the name. A click on the tile opens all of it, and one on the name closes it. A press that selects text
  does not. It is a real button for the keyboard, "Message from core". It stays open until the chat is drawn anew.
- An open one has `--text` and `--size-body`, so a long message reads well.

## Time

- The hour under the message, 11px, `--muted`: at the right for the user, at the left for others. "14:32" today, "Yesterday 18:04", "Mon 18:04" within a week, then
  "12 Dec 18:04", in the user's own format.
- **Window:** it shows while the pointer is over the message or the focus is in it, without a delay.
- **Phone:** a tap on a message shows it, and a tap anywhere else or on the same message hides it. A tap on a link, a button or a picture does only its own work. A long
  press selects text as always.
- It is always in the page for a screen reader. Lines of tools have none.

## How long it worked

- **End of a turn:** the place of the hour under the agent's last message shows "Worked 2 min 14 s, thought 38 s" all the time, 11px, `--muted`, tabular digits. With the hour:
  "14:32 · Worked 2 min 14 s, thought 38 s". Such a message has 24px under it instead of 18px, so the line does not touch what follows. Thinking that is not known or under 1 s is left out. A turn under 10 s shows nothing. One that the user stopped: "Stopped after 1 min 5 s".
  A turn that ends with tools has the same text as a small line under them, 6px away.
- Time in which the agent waited for the user's answer is no work. Where nobody can tell it, as in imported turns, there is no line.
- **Running:** "Working · 2 min 14 s" and "Thinking · 2 min 14 s" above the message box, from 10 s on. The clock is that of the whole turn, so it does not jump back. A screen reader hears only the word.
- **A tool from 10 s on:** its time at the right end of its line, `--size-small`, `--muted`, on hover or focus; on the phone while it is open. A line for several tools has none.
- **Form:** "8 s", "2 min 14 s", "2 min", "1 h 12 min". Whole seconds, rounded down.

## Middle

- "Call, 4:12", "Conversation compacted" and the like. A longer notice wraps and stays centered. A problem stands at the left edge, because it needs the user.

A question of the agent stands above the message box: it waits for the user and is no part of the past.
