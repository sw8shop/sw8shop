# Dictation in the message box

For the window and the phone, from one page. Colors and sizes are names from `app/ui/tokens.css`.

```
+------------------------------------------------------------+
| ● 0:42  ▬▬▬▬▬───      [ Cancel ] [ Send recording ]        |  recording
| Turning 2 recordings into text…                            |  waiting
| Recording from 14:32 (0:18): REASON  [Try again] [Discard] |  failed
|------------------------------------------------------------|
| The text typed here or that arrived          (mic) [ Send ]|
+------------------------------------------------------------+
```

All rows are inside `.composer-card`, above the text, in this order: recording, waiting, failed. A row
exists only in its state. Rows have `padding: 6px 6px 6px 14px`, `gap: 8px` and `--size-small`. One 1px `--line`
separates them from the text. Buttons in them are the plain ones of the composer, 28px high. A reason
wraps, and the buttons then go under it at the right. More than two failed rows scroll.

## Microphone button

- It stands directly before Send, after the button for files. It is 32px wide, as high as Send, with the look of the other plain
  buttons of the composer and an 18px line icon in `currentColor`. Its label and title are "Dictate".
- Without the Dictation addon in the project, or without a structured chat, it does not exist.
- It is disabled while a recording runs or is stopped. It works while others are being turned into text.
- The message field and its Send work in every state. Send sends only the text.

## Recording

- One click starts it. The dot is 8px `--state-error` and does not blink. It appears only when sound
  really arrives; until then the row says "Starting…".
- The time has tabular digits. The level is a 4px bar, up to 80px wide, `--here` on `--tab`. It shows that the
  microphone hears the user.
- "Send recording" is strong and gets the focus, so Enter or Space sends it. A held key does not
  count. "Cancel" drops the recording at once. Escape does nothing, so no long recording is lost by accident.
- In the last minute the time reads "5:12 of 6:00" in `--state-blocked`. Use the real limit.
- **Stopped:** the dot is `--muted`, the level is gone, and the row says "Stopped at 6:00." with the same two buttons.
- When the user opens another agent or view, when the phone locks or a call comes in, or when the microphone goes away, the
  recording stops as well and waits: "Stopped at 1:20." It stays with its agent, and never goes to another one.
- One recording at a time in a client. A click on Dictate for another agent, while one waits, says in a row:
  "A recording for amy waits for Send or Cancel."

## Waiting

- One row for all: "Turning a recording into text…" or "Turning 2 recordings into text…", in `--muted`, without buttons.
- During the upload: "Sending the recording…".
- The text comes at the end of the field, after a space or a line that ends there. The cursor, the selection and
  the focus do not move. If the end was in view, it stays in view. There is no flash and no sound.
- Every client of the agent shows this row, the failed rows and the text.

## Failed

- One row for each: "Recording from 14:32 (0:18): REASON" with the reason in `--state-blocked`, then "Try again"
  and "Discard". "Try again" moves it into the waiting row.
- An upload without a connection is the same row, with the reason "Not sent, no connection." It shows only on
  the device that has the recording.
- No speech in it: "No speech heard." with only "Discard".

## Before the first recording

These rows answer the click on Dictate. They take the place of the recording row and have a "Close" button.

| Case | Text | Button |
|---|---|---|
| Model not there | "Dictation needs its speech model on COMPUTER, a download of 1.6 GB." (1.1 GB on Windows) | "Set up…" opens the addon's setup page |
| Model downloads now | "The speech model is still downloading on COMPUTER." | "Set up…" |
| Not allowed, macOS | "sw8shop may not use the microphone. Allow it in System Settings > Privacy & Security > Microphone." | "Open settings", if the system allows it |
| Not allowed, Windows | "sw8shop may not use the microphone. Allow it in Settings > Privacy & security > Microphone." | the same |
| Not allowed, iPhone | "sw8shop may not use the microphone. Allow it in Settings > sw8shop." | the same |
| No microphone | "No microphone found." | none |

The model is checked first, so nobody speaks into nothing. After the setup or the permission the user presses
Dictate again. Nothing records by itself.

## Setup page

Calm: one line for each choice, and only the lists that do something now.

```
Dictation is ready. The speech model uses 1.6 GB on this computer.
Calls are ready.

Speech model                    [ Large v3        v ]
  Most exact. About 2 GB of memory while it is loaded.
Keep it in memory for           [ 30 seconds      v ]
Voice model                     [ ZONOS3-Mini     v ]
Voice                           [ Ximena          v ]
Speed of the voice              [ 1.5x            v ]
  From the next call on.

[Remove calls]                                [Done]
```

- **The line:** the label at the left, `--text`; the list at the right edge, 240px wide, 30px high, on the phone 44px high and at most half the width. 10px between the lines. This holds for the
  lists of every addon.
- **The note:** at most one small `--muted` sentence under a line, and only where the user needs it to choose. It is about the chosen value, so it changes with it. No note for "Keep it in memory for"
  and "Voice".
- **Order:** what the user needs first comes first: speech model, memory, then voice model, voice, speed. Voice and speed are absent without the calls part.
- **Start value:** it is chosen already, so nobody has to touch a list. While it is chosen it says nothing more; when the user has chosen another value, its option ends with
  "(recommended)", so that they find the way back.
- **A model that is not here:** its option names the size, "Large v3 turbo, 0.9 GB download". A pick downloads nothing by itself: the note says "Not on this computer yet." and the first button is "Download 0.9 GB".
  The old one works until the new one is ready, and the page says so: "Large v3 is used until then."
- **The one that the user leaves:** it stays on the disk only until the new one is ready, then it goes. No question.
- **Voice** has only the voices of the chosen voice model. After another model its recommended voice is chosen.
- **Speed:** "1x", "1.25x", "1.5x", "1.75x", "2x".
- The speech list is there before the first download too, so the user can pick at once.
- Each pick is saved at once, and a refusal stands under its line. "Done" has the first focus.

## Phone

- The buttons are 44px high, and Dictate is 44px wide. The recording row fits one line at 375px: the level takes the
  space that is left, at least 24px.
- Dictate does not open the keyboard. If the keyboard is open, it stays.
- The screen stays on during a recording.
