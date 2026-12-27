# Who gets what the user writes: the phone's first screen

One native screen on the iPhone, before a computer can be added. A phone that has the app already sees it once after the update.

```
  [mark]

  What you send goes to your agents

  Messages, pictures and files
  They go to your own computer. From there they go to the company
  behind the agent you write to: Anthropic for Claude Code, OpenAI
  for Codex, Google for Antigravity. They get them under your own
  account with them.

  Your voice
  In a call with a Codex agent, your voice goes to OpenAI. In a call
  with any other agent, and when you dictate, your computer turns it
  into text, and only the text goes to the agent's company.

  sw8shop
  We have no server and get nothing.

  Privacy policy

  [            Agree and continue            ]
  Without this, the app cannot talk to your agents.
```

- Ground `--sheet`, text `--text`, sides 24px, content from the top. The mark is 40px. The title is iOS's `.title2` bold; the three small headings are `.headline`, the
  text `.body`. It follows the user's text size, and scrolls when it does not fit.
- The button stands fixed at the bottom, full width, at least 50px high, `--here` with `--on-here`. The line under it is `.footnote`, `--muted`, centered, and always in sight
  with it. While text is hidden behind them, a 1px `--line` stands above the button. No x, no swipe to close, no box to tick, nothing chosen before.
- "Privacy policy" is a plain link, 44px high, and opens the page in iOS's own browser sheet.
- Nothing connects and nothing is sent before the press. The phone keeps the answer. If a later version sends something to
  somebody new, the screen comes once more with the new text.
- VoiceOver starts at the title.

## The lasting place

"Privacy" is a plain row in the phone's list, the last one, under "Notifications on this phone", 40px high. It opens the same screen as a sheet with
"Done" in the place of the button, and without the line under it. So the user can read again what they agreed to, and the policy is one tap further.
