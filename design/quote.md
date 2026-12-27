# Quote in the chat

For the window and the phone, from one page.

- The user selects text in a message of the open chat, theirs or an agent's. A button "Quote" appears at the selection: above its end in the window, 24px below it on the
  phone, where iOS has its own menu above. `.pop` look, `--size-small`, 32px, 44px on touch. It stays inside the window and goes with the selection.
- A press puts the text into the message box of this chat, each line with "> " before it, after what is there already, then an empty line with the cursor. The
  selection goes. Nothing is sent.
- It is plain text there, so the user can cut it, and every CLI understands it.
- In the sent bubble the quoted lines stand without "> ", with a 3px `--edge` line at their left, `--muted`.
- No button for lines of tools, files or diffs, and none where the agent takes no message.
