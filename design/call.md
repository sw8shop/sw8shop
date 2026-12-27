# A call with an agent

For the window and the phone, from one page. Colors and sizes are names from `app/ui/tokens.css`. The user always calls the
agent. No agent calls the user.

Every agent whose addon can take calls has it. There is no special call agent. The page knows no provider: the addon says
that its agents can be called, and gives the sentence about the sound, the limits and the reasons of an end as texts.

```
+--------------------------------------------------------------+
| ● amy  4:12   Listening  ▬▬▬───          [ Mute ] [ Hang up ] |  the call bar
| amy asks: Run the tests?                            [ Show ]  |  only while something waits
+--------------------------------------------------------------+
| bob · in worktrees/bob                               [ Call ] |  any view: the call goes on
```

## The button

- "Call" is a plain button in the agent's head, at the top of its chat, with an 18px line icon of a handset and the word. On the phone it
  is the icon alone, 44px, with the label "Call amy".
- It exists only for an agent whose addon can take calls, in the chat and in the terminal view. Its title is "Talk with amy. The
  sound goes to OpenAI with your Codex login." The addon gives the last sentence.
- An agent that is stopped: disabled. The agent of the open call: no button, because the bar is there.
- The newest press of Call always wins, at once and without a question. Call on bob ends amy's call, and the bar changes to bob. Call for
  an agent that is in a call on another device takes the call over. The other device shows "The call moved to another device." in
  `--muted`, with "Close" and without "Call again", because that would take it back.
- The microphone is not allowed or missing: the row and the words of [dictation](dictation.md), in the place of the bar.

## The call bar

- It is the first row of the content area in every view of every project, also in Addons and Settings, and on the phone also above
  the list. So the call is never out of sight. Nothing floats and nothing covers the terminal; the view under it gets shorter.
- `--field` with a 1px `--line` under it, 44px high, padding 0 8px 0 16px, gap 10px. A click on the name opens the agent.
- The name at 650, with the project ("shop/amy") only outside that project. The time in tabular digits.
- One state in words, with the dot:

| State | Words | Dot |
|---|---|---|
| Starts | "Calling amy…", with only "Cancel" | `--state-waking` |
| The user's turn | "Listening" | `--state-done` |
| The voice speaks | "amy speaks" | `--here` |
| The agent works, nobody speaks | "amy works. You can go on talking." On the phone "amy works" | `--state-waking` |
| Muted | "Muted", in every one of the three states above | `--muted` |
| Lost | "Connection lost, trying again…" | `--state-blocked` |

- The level bar of dictation, 60px, shows the sound of the one who speaks. When muted it is empty.
- "Connection lost, trying again…" stands for up to 60 seconds without a link to a remote sw8shop, on the phone to any. Then the
  call ends with the reason "The connection was lost." After a short gap the time goes on. The voice then knows the conversation, but not each spoken word.
- "Mute" becomes "Unmute" and then has the `--here` fill, so a muted call is seen at once.
- "Hang up" is `--state-error` with `--on-here`. It ends the call at once, without a question. The agent goes on with its work.
- No Escape and no single key acts on the call.

## What waits for the user's answer

- Approvals and questions are answered in sw8shop, never by voice. While one of this agent waits, the bar has a second row: "amy asks:"
  and the question in one line, cut, in `--state-blocked` at 650, and a strong "Show". It opens the agent with its question card.
  In that chat itself the card is in sight, so the row is not there.
- The voice says in its own words that a question waits in sw8shop and from whom. It is told not to read out the command.
- Questions of other agents use the counts and the notifications as always.

## The limits

- A call has a greatest length. In the last 10 minutes the time reads "1:52:10, 8 min left" in `--state-blocked`. At the end it closes
  with "The call reached its limit of 2 hours." and "Call again".
- The limit of the plan shows only when less than 10% is left: "7% left of your limit for this week", in the second row. When it ends the call,
  the reason says so and when it resets.

## After it

- The bar goes. The chat gets one quiet line, in the look of its notices: "Call, 4:12".
- A failure or an end that the user did not choose keeps the bar with the reason in `--state-blocked`, "Call again" and "Close".
- **Calls are not set up:** the bar says "Calls to amy are not set up on COMPUTER yet." in `--text`, because nothing failed, with a strong "Set up calls…" and
  "Close", and never "Call again". The page
  does not know what is missing; the setup page says it. "Set up calls…"
  opens the setup page of the addon that is missing, and the bar goes. After it the user presses Call as always. On the phone the text stands
  above the two buttons, which are 44px high.
- The chat holds what the agent really wrote. The voice says it in its own words, so numbers and commands count as the chat has them. What the user
  said shows as the user's messages, when the voice hands it to the agent. A spoken one has the small
  `--muted` word "Spoken". Small talk that the voice answers alone is not in the chat.

## With the rest

- The user can type and send during a call as always. "Dictate" is disabled with the title "You are in a call".
- The agent's row in the list has a small handset, 12px `--muted`, at its right end, on every client.
- Another agent, project or page in view does not end the call. Turning its project off or deleting it, and Stop, Restart or Remove of
  the agent end it without a question, like Hang up. For the update of a CLI, an agent in a call counts as
  working: the question names it, and an update that waits for idle agents waits for the end of the call too.
- Closing the window ends the call without a question. After a crash the bar does not come back; the chat has its line about the call.

## Phone

**The call screen.** It opens at the press of Call, at once and over everything, and rises from below in 0.25 s. A call from Recents opens it too.

- The ground is `--term-bg` with `--term-fg` to the edges, also behind the clock, whose text is light then. So a call never looks like a page of the app.
- From the top: a chevron down at the left, 44px, "Make the call small"; the name, 34px at 720; the project, 15px; the state and the time in one line, 17px,
  in the words of the table above. "Calling…", then "Listening · 4:12".
- The voice in the middle: five bars of 14px, 14 to 150px high, which follow the level of the one who speaks. Nobody speaks, muted or lost: five quiet dots at 35%. With
  "Reduce Motion" only the middle bar moves.
- Under it one line, 14px at 75%: what the agent does now, as its last line of tools says it. Nothing is known: no line.
- **Something waits:** a card in `--field`, "amy asks" and the question in one line, with a strong "Answer" of 44px. It makes the call small and opens the chat at the question. A tap on the bar brings
  the screen back. It also stands there when the user came from that chat, because the screen covers it.
- **A picture from the agent** pops up in the middle, in the place of the voice: up to 330px wide and as high as the room there, in its proportion, `--r-tile`, in 0.2 s. The bars of the voice go small, 24px high, above
  it. Every picture that the agent sends or names in the chat during the call counts.
  - A tap opens it in the picture view of [files](files.md) with zoom, over the call; closing comes back here. The call goes on.
  - A swipe to a side or up sends it away; it stays in the chat. Down belongs to the screen, also on the picture: it makes the call small. VoiceOver has the action "Send away".
  - Several stand one after the other in the order in which they came, with "1 of 3" small under the picture and the edge of the next one behind it. The last one gone, the voice is back.
  - With a question at the same time both show, and the picture gets lower. A picture that came while the call was small stands here when the user opens the screen, unless they have seen it in the chat.
- **Keys:** three round ones of 72px with their word under them, in the reach of the thumb: Mute, Hang up in the middle, and the sound. Muted: the key is filled with `--term-fg`.
- **The sound:** without another device a press turns the loudspeaker on or off at once, and on is filled like a muted key, with `aria-pressed`. With AirPods, a headset or a car a press
  opens iOS's own sheet with "iPhone", "Speaker" and each device, the present one checked. The icon shows where the sound is: a loudspeaker, or headphones for any device, which is not filled. The word under it is
  "Speaker" or the name of the device. It did not work: one line in the place of the tool's line, `--state-blocked`: "The speaker did not turn on: REASON", until the next press or for 8 seconds.
- The last 10 minutes, the limit of the plan and "On hold" with "Continue" stand in the line of the state and in the place of the tool's line.
- **End:** Hang up closes it at once, to where the user was. An end that the user did not choose stays, with the reason in the line of the state and "Call again" and "Close" in the place of the keys.
- VoiceOver starts at the state, and its escape gesture makes the call small.

**Small.** A swipe down makes it small: the screen follows the finger, and past 120px or a quick flick it goes into the bar; under that it comes back. The bar is the one above, with the
name, time, state, level, Mute and Hang up. The sound is only on the screen. A tap on the rest of the bar opens the screen again, from every view. The app keeps the form that the user
chose for this call, also when they leave the app and come back.

**Who builds what.** The page draws the screen, the bar and the swipe, because it has the state. The app gives the name of the sound's way, the light clock, and turns the display off at the ear while
the sound is at "iPhone". The window keeps its bar.

- The system has the call: its own screen when locked, its green mark, and Recents. The name there and in Recents is
  "shop/amy". Mute and hang up are one state in both places.
- A tap on the system's green mark opens the app where the user was, with the call as they left it, large or small. iOS does not say that they came from the mark.
- When locked, a waiting question comes only by the voice's sentence. The row waits in the page.
- An entry in Recents calls that agent again, also after a rename of the agent or its project: its handle is the id, not the name. If its computer is not connected: "Cannot reach laptop.", and the call ends.
- A call from another person takes over as the system rules it; sw8shop's call is held, and the bar says "On hold" with "Continue".
