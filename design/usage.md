# Subscription usage, an agent at a limit, and a clone

The window and the phone use the same page. Colors and sizes are names from `app/ui/tokens.css`.

## What is left, always in sight

At the top of the sidebar, under the logo and above the list; on the phone at the top of the list. There is no usage block in a computer's Settings.

Usage belongs to an account, not to a computer. Each account stands once, however many computers use it.

```
Claude Code  [======----]   59%
Codex        [----------]    0%
Antigravity  [=====-----]   50%
```

### One account

The entries of all connected computers are put together, for the providers that have agents on any of them. Two entries of a provider are one account when their account names are equal, or
when one has no name and their windows of the same name reset at the same time, within a minute. An entry without any value is dropped when the provider has another one. For each window the
value with the newest time wins.

### The lines

- One line per provider, never more and never wrapped: its name in `--muted`, a bar of 4px on `--tab` filled with what is left in `--here`, and the number without "left". Three columns in line over all
  lines: name, bar, number right aligned with tabular digits. 8px between them, lines 20px high, `--size-small`.
- The number is the least that is left in any window of that provider, over all its accounts, rounded down. A window for one single model, as "Current week (Fable)", does not count while the provider has one for all models.
  Antigravity's groups all count. 20 or less: name, bar and number in `--state-blocked`, the number at 650.
- Nothing known: no bar, "unknown" in `--muted` in the place of bar and number.
- No reset time, no account name, no computer name.
- The whole block is one button, at least 44px high on touch, `--hover` under the pointer, 1px `--line` under it, padding 8px 12px. Its label for a screen reader says each line with "left".
  No provider with agents: the block is absent.

### The popover

`.pop`, 340px, at most the window less 16px; on the phone across the width at the bottom. 12px padding, `--size-small`.

```
What is left
Claude Code
Week            [======----]   59%   Fri 14:00
Week, Fable     [==========]  100%
Codex
Week            [----------]    0%   Sun 1:33
Antigravity
Gemini week     [==========]  100%
Gemini 5 hours  [==========]  100%
Claude/GPT week [=====-----]   50%   Thu 18:37
Claude/GPT 5 hours [=======]  100%
```

- "What is left" once, `--muted`. Each provider's name at 650, `--size-body`, 10px above it.
- One line per window: label, bar, number, reset time. The four columns are the same over all providers: 9.5em, the rest, 3.2em right aligned, 6em. 8px between them, 20px high. A line never wraps; a longer label is cut.
  The reset time is in `--muted`, the time alone when it is today, else the day before it. No "resets".
- A window of which 100 is left is quiet: label and number in `--muted`, the bar full in `color-mix(in srgb, var(--edge) 55%, var(--tab))`, so full looks full and stays quiet, no reset time.
- 20 or less: label, bar and number in `--state-blocked`.
- A window with no value, or whose reset has passed: "unknown" in `--muted` in the place of bar and number.
- "as of 11:09", `--muted`, at the right of the provider's line, only when its newest value is older than 30 minutes.
- Only where one provider has two accounts: under its name each account stands with its windows, headed by its name in `--muted`, cut with its whole text in the title. Without a name, the computers that use it, "This computer" or "MacBook, Mac mini".
- Labels, from the CLI's words: "Current session" is "5 hours"; "Current week (all models)" is "Week"; "Current week (Fable)" is "Week, Fable"; "week" is "Week"; "Gemini Models, weekly" is "Gemini week";
  "Gemini Models, 5 hours" is "Gemini 5 hours"; "Claude and GPT models, weekly" is "Claude/GPT week", with 5 hours alike. Another name stands as it is.
- Nothing to press in it. Opening it asks for new values.

## Scroll bars

Where the system draws a bar that takes room, as on Windows: `scrollbar-width: thin`, the thumb in `--edge`, no track. For the sidebar, the chat and the popovers. On macOS nothing changes.

## An agent that stopped at a limit

Its provider stopped it in the middle of its work. It is not idle, in the window and on the phone.

| Where | Until the reset | After the reset, until its next turn |
|---|---|---|
| Mark in the list | pause: two bars of 3 x 9px, 2px apart, in the 14px place of the state, `--state-blocked` | the same, `--muted` |
| Under the name | "Limit, resets 18:40", `--state-blocked` | "Cut off at the limit", `--muted` |
| Above the message box | "Stopped at the Claude limit. Resets 18:40." | "Cut off at the Claude limit. Send a message to go on." |

- The line under the name has the look of the one of a question, "Claude asks to use Bash". It shows without the agent being open.
- No reset time from the CLI: "Limit" and "Stopped at the Claude limit." The day stands before the time when it is not today.
- It adds no count to the project or the computer, because nobody can answer it.
- The mark's title and accessible name are the line under the name.

## Continue after a usage limit

A switch on a project's Settings page, directly above "Turn off", off by default, window and phone: "Continue after a usage limit". Under it, small and `--muted`:
"Agents that a usage limit stopped go on by themselves after the reset." A refusal stands there in `--state-blocked`.

While it is on, an agent that stopped says "Limit, goes on 18:40" under its name and "Stopped at the Claude limit. Goes on at 18:40." above the message box. No
reset time known: as with the switch off.

The message that sw8shop sends to go on stands in the chat as a middle line: "Went on after the limit reset". It is no bubble.

A stopped or archived agent never goes on by itself, so its lines stay as with the switch off.

## Clone an agent

- In an agent's menu, and on the phone in the same sheet: "Clone agent…", before "Archive agent". Not for a selection, and absent where the CLI cannot copy a conversation.
- The row gets the rename field under it, with "amy-2" selected. Enter makes the copy, Escape drops it. A taken name stays in the field with the reason under it, as for a rename.
- "Cloning…" in the row while it works. The copy stands under the original and opens. A refusal shows under the row in the CLI's words.
