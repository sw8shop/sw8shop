# Files in the chat

For the window and the phone, from one page. Colors and sizes are names from `app/ui/tokens.css`.

```
+--------------------------------------------------------------+
| [img] x  [img] x  [report.pdf 2.1 MB  x]  [api/  Folder  x]  |  what goes with the message
| The text typed here                         (+) (mic) [Send] |
+--------------------------------------------------------------+
```

## Add

- A "+" button stands directly before Dictate: 32px wide, as high as Send, an 18px line icon, 44px on touch. Label and title: "Add files".
  Without a structured chat it does not exist.
- **Window:** a click opens the system's dialog for files, several at once. On the computer where the agent runs, the click opens a
  small menu first: "Files…" and "Folder…". Elsewhere there is no menu and no folder.
- **Phone:** a tap opens iOS's own action sheet: "Photo Library", "Choose Files" and "Cancel". No camera.
- **Paste:** a picture, or files copied in Finder or Explorer, go into the row. If the clipboard has text too, only the text is pasted.
- **Drop:** anywhere on the open chat. While files are over it, the message box has a 2px `--here` border and the row says "Drop to add to
  the message to amy." Nothing else moves. Outside the chat a drop does nothing. A folder dropped for an agent on another computer is
  refused, see below.
- After each of these the focus is in the text. Nothing is sent by itself.

## Before sending

- The row is inside `.composer-card`, directly above the text and under the rows of [dictation](dictation.md), `padding: 8px 10px 0`, `gap: 6px`. It
  wraps. Above two lines it scrolls. No line separates it from the text, because it belongs to the message.
- **Picture:** 48 x 48px, cut to fill, `--r-small`, 1px `--line`. Its title is the name.
- **Any other file:** 48px high, up to 200px wide, `--tab`, `--r-small`, `padding: 0 10px`: the name, cut in the middle so that its ending stays, and
  under it the size, small and `--muted`. A folder says "Folder" there. The title of a local one is its path.
- **Remove:** a small x at the right end of a file, and in the top right corner of a picture on a round `--sheet` ground, 18px, always visible. On touch
  its area is 32px. Label: "Remove report.pdf". It goes at once, without a question. The keyboard reaches each x with Tab.
- **While it copies:** it stands there at once, at half opacity, with a 3px bar in `--here` along its bottom. The x stops the copy. Send waits:
  it is disabled with the title "Waits for 1 file." The user can go on typing.
- **Failed:** the file has a 1px `--state-error` border, and one line under the row says why, in `--state-blocked`, with "Try again" if that can
  help. Send is disabled until the user removes or repeats it, so that no message goes without its file.
- **Refused before the copy:** nothing is added, and the same line says it until the next action:
  - "video.mov is too large. The limit is 2 GB."
  - "Folders work only on the computer where amy runs."
- Send works with files alone, without a text.
- The row is part of the unsent message: every client of the agent shows it, and each can remove from it.

## In the chat

- They stand in the user's message, under the text, with 8px between them.
- **Pictures:** up to 240 x 180px, in their proportion, never enlarged, `--r-small`. Two or more stand side by side at 120px high and wrap. A click opens the picture
  large, see below.
- **Other files:** the same tile as before sending, without the x. On the computer that has the file, a click shows it in Finder or
  Explorer. Elsewhere it is no button.
- A picture is gone: the tile with its name and "No longer there", `--muted`. No broken picture.
- The path that the agent receives is not shown as text in the user's message.
- `agent prompt --file` gives the same look in the chat.

## A picture, large

For every picture in the chat, the user's and the agent's, and those before sending. "Next" goes through the pictures of the same message, or of the row
before sending. It is one element of the page over everything, an open addon panel too, so Files and Notes can use it.

**Window:** a `<dialog>` over the whole window, on the ground `--term-bg` at 94%, so a light and a dark picture both stand out.

```
| shot.png   2 of 5      [Show in Finder] [ - ] 100% [ + ] [ x ] |   48px, text in --term-fg
| (<)                      the picture                      (>) |
```

- It opens fitted, with 24px around it, and never larger than its real size. No animation.
- Zoom: the wheel with Cmd or Ctrl, a pinch on the trackpad, the keys + and -, and 0 for fitted, up to 8 times, toward the pointer. A double click changes between fitted and 100%.
  "100%" is a button too and does the same.
- Move: drag while it is larger than the window, with the open hand as pointer; two fingers on the trackpad move it as well. It cannot leave the view.
- Next: the arrow buttons, 40px round, and the arrow keys. At the first and the last one the button is absent. One picture: no buttons and no "1 of 1".
  Each picture starts fitted.
- Close: x, Escape, or a click beside the picture. The focus goes back to the picture in the chat, which is scrolled into view.
- The buttons have the look of the ones on the terminal's ground, 32px, with an 18px icon and a label.
- "Show in Finder" or "Show in Explorer" stands only for a file on this computer.
- It loads: the small one stands enlarged until the full one is there, with "Loading…" beside the name; without a small one the line stands in the middle. It fails: "This picture is no longer there."

**Phone:** a native view, full screen, on the ground `--term-bg` without transparency. iOS's scroll view does the gestures.

- It opens fitted. A pinch zooms up to 8 times, a double tap goes to 2.5 times at that place and back. Zoomed, a finger moves the picture, and only at its edge the next
  one comes. A sideways swipe shows the next of the same message.
- A swipe down closes it while it is not zoomed: the picture follows the finger and the ground fades; under 100px it comes back.
- The bar is at the top, under the clock, 44px, `--term-fg`: x at the left, the name in the middle, cut in the middle, with "2 of 5" small under it, Share at the right. It lies on
  the picture on `--term-bg` at 80%. One picture: no count. A tap hides and shows the bar and the clock; it is there at the start.
- It turns with the phone. Gone: "This picture is no longer there." in the middle.
- VoiceOver reads the name and "2 of 5", and its escape gesture closes it. With "Reduce Motion" it fades instead of moving.

## Where an agent cannot take one

A picture for a CLI that takes no pictures goes as a file with its path. The page says nothing about that: the agent can read it.
