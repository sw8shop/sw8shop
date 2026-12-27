# The context of an agent

One place for it: a small button in the line above the message box, the same in the window and on the phone.

```
 Ready                               [84k / 215k]  Model v  Effort v  Permission v      window
 Ready                                                              [84k / 215k]        phone
```

## The button

- "84k / 215k": the context now, then the auto-compact limit. No limit set: "84k". `--size-small`, `--muted`, tabular digits, the look of the lists beside it; 44px high on touch. Label: "Context: 84k of 215k".
- The CLI does not tell the context: "Context". The CLI offers nothing of this and tells nothing: no button.
- While a compaction or a clear runs or waits: "Compacting…", "Clearing…", "Compacts after this turn", "Clears after this turn".

## What it opens

A popover of 240px, `.pop`, above the button. It is a small menu, with no field to type in.

```
Context             84k of 215k
[=======------------------------]
Compact at             [Default v]
-----------------------------------
Compact
Clear conversation
Bring the old one back
```

- Padding 6px, no gaps between the rows. All text is `--size-small`. Every row is 28px high, 44px on touch, with 8px at its sides.
- The head is "Context" and the amount in `--muted`. The bar is 4px, `--here` on `--tab`, against the limit. No limit known: no bar. No warning color.
- "Compact at": a list in the look of Model and Effort, at the right. Its title: "The conversation is compacted by itself at this size." Its choices: "Default", "100k", "150k", "200k", "300k", "500k". A value set by the CLI that is none of these stands in the list as it is, in the order of size, and is chosen. A choice saves at once. A refusal stands under the row in `--state-blocked`, and the list shows the old value again. While a new limit does not work yet, one `--muted` line stands there: "Takes effect when it is idle." or "Takes effect at its next start." The list shows the new value, the button and the bar the one that works.
- The actions are plain rows of a menu, text at the left, `--hover` under the pointer. No border, no strong button. Compact asks nothing and takes no text: what to keep is said with `sw8shop agent compact` only.
- While the agent works, the rows read "Compact after this turn" and "Clear after this turn". A press closes the popover. One compaction or clear waits at a time and nothing cancels it, so the actions are disabled until it is done.
- "Clear conversation" asks nothing, because it sits in this popover and the way back stands under it.
- "Bring the old one back" stands only while core can bring the old conversation back. A press puts it in place; the new one is kept the same way.
- What a CLI cannot do is absent.
- It always stays inside the window, 8px or more from every edge. It opens with its right edge at the button's; where that would cross the left edge, it moves right. Where the room above the button is too low, it is as high as the room and scrolls.

## In the chat

A middle line, as the other notices:

- "Compacted by you, 180k to 42k", or "Compacted by amy, …". Without the numbers when the CLI does not tell them. By the CLI itself: "Conversation compacted".
- "Cleared by you", or "Cleared by amy": plain text at the start of the new conversation, without a button.
- A failure: the reason in the look of a problem, and the context is unchanged.
