# Search in the chats

For the window and the phone, from one page. Colors and sizes are names from `app/ui/tokens.css`.

One search with two scopes. A magnifier stands in the head of the chat directly before "⋯": 28px, 44px on touch, an 18px line icon. Label and title: "Search". Cmd+F opens
it for this chat, Cmd+Shift+F for all chats.

```
[ Search                              x ]
[ amy ] [ All chats ]
--------------------------------------
amy                        Today 14:32
...the checkout page works with saved
cards now...
core                Mon 09:10
...the checkout needs a new field...
```

- It takes the place of the chat, not of the sidebar or the tabs. The x and Escape bring the chat back as it was.
- The field has the focus, `--field`, 1px `--edge`, `--r-control`, 32px, 44px on touch. Results come while typing, from 2 characters.
- The scope is two segments: the name of the open agent, and "All chats", which means all of this project. It starts at the agent. The chosen one has `--tab` and 650.
- A hit: who said it at 650, as in the chat: "You" for the user, and for a message from another agent its name, with its "[core] " gone from the text; the time at the right, small and `--muted`; under it two lines of the message around the match, the match at 650 on
  `--tab`. Under "All chats" the agent of the chat stands first when it is not who said it: "amy · You". An archived one: "cleo, archived".
- 1px `--line` between hits. The newest first. More come on scrolling.
- Searched: what the user and the agents wrote, not the lines of tools. Without regard to case.
- "Searching…", and "No messages found.", `--muted`. A failure: its reason in the look of a problem. An agent whose chat cannot be searched gets one such line above
  the hits, "dan: REASON", and the hits of the others stay.
- A press opens that chat with the message in the middle. It has a `--tab` ground for 2 seconds.
- The words, the scope and the place in the list are kept: the magnifier brings the same results back, until another project is chosen.
- The CLI searches the same.
