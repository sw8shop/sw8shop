# sw8shop desktop client

Rust (tao) with the system WebView (wry). No browser is bundled.

```sh
export CARGO_TARGET_DIR=$PWD/target                         # in the repository root, shared by both workspaces
cargo build --workspace                                     # also builds fake-agent
cd app && cargo run                                         # with the sw8shop beside it in $CARGO_TARGET_DIR/debug
SW8SHOP_BIN=$CARGO_TARGET_DIR/debug/sw8shop cargo test            # opens a window
```

This folder is its own Cargo workspace with only the window. Everything between the page and the daemons is
`crates/client` (`sw8-client`), which the phone shares. `scripts/check.sh` covers that crate and not this folder;
`scripts/ci.sh` covers both. `scripts/package.sh` makes `sw8shop.app`.

- The client speaks the client protocol of `crates/protocol` with the daemon of each computer, through its socket
  here and through one SSH connection there (`crates/peer`). It has no rules of its own.
- It starts the daemon of this computer if none answers, with the `sw8shop` of `SW8SHOP_BIN`, beside its own
  executable or in the PATH, in this order. Finder gives a short PATH, so the login shell of the user starts it.
  Otherwise the agents would not find their CLI.
- `ui/tokens.css` is the only source of colors and sizes. It and `ui/composer.*` go into the host page at
  build time. The page loads nothing, and its policy lets only its own scripts and styles count.

## The phone

The phone shows the same page through `sw8-client` and its own Surface, with `adds_computers` on.

- Below 600 px the list and the chosen view take turns at the full width. A choice in the list shows its view. The
  view has its bar under it: Back with the project's name, the tabs, and the mark of a project that needs the user.
  The bar hides while the keyboard is up; the phone sets the class `typing` on the body for the keyboard of a panel.
- A long press on a row opens its menu as a sheet at the bottom.
- `Add a remote sw8shop…` calls the platform's own pairing, which then sends `connect` with the target.
- `window.sw8Key(key, { shift, ctrl, alt })` presses a key of the phone's key bar in the terminal, like a keydown.

## Projects and computers

- One sidebar holds everything. Each computer is a group, and in it are `+ Start new project`, `Open existing
  project…`, its drafts and its projects with their agents. `sidebar.json` of `SW8SHOP_HOME` keeps which groups
  are open. At each launch nothing is chosen. The forms and menus send the same requests as the commands of the CLI.
- Cmd or Ctrl with a click selects one more agent, Shift a range, and a phone selects by taps after `Select agents`.
  The menu then acts on all of them, with one request for each agent. A refusal names its agent, and the others change.
- The text that the user has not sent to an agent is the daemon's, so every client shows it. The composer saves it
  while the user types, takes what another client wrote, and adds a dictated text at the end without moving the caret.
- Dictate records in the page, which has an address of its own because only such a page can use the microphone. The
  client keeps the sound in the folder `recording` until the daemon has it (`recording.rs`), so a recording outlives
  the page and the process. One that stops by itself waits for Send or Cancel.
- A call's state is the client's (`call.rs`), and the page draws its bar over every view. The sound is a WebRTC connection of
  the page, or of the platform where `Surface::calls` says so. The daemon carries only the offer and the answer. Every end
  closes the connection and the microphone. When the sound or the link is gone, the client tries again for 60 seconds.
  Without a straight way to a remote sw8shop the packets go through ssh (`sound.rs`).
  The page lowers the voice when the user speaks, because the provider stops it only later (`talkOver`).
- The client reads the notices of every connected computer and shows each as one of the system (`notices.rs`), but
  none of an agent that the user has in view. What waited while no client was open, a burst of more than
  three, and all of them when the system blocks sw8shop, are a list in the page instead. The daemon counts them as
  taken only after the client has them. The switch belongs to this device, and while it is off nothing is read.
- A project is always a computer and a project id. The daemon of that computer makes every change, and nobody sends one twice.
  Each computer has its own thread for reads, and an answer to an earlier connection is dropped.
- The window asks each computer once a second, and every 5 s without focus. Asking starts no daemon and no agent.
- The user adds another computer with an SSH destination: an alias or `user@host`. The daemon of this computer
  connects to it once over the user's own ssh (`MachineConnect`, as `sw8shop machine connect` does). What is
  missing and the steps come from the daemon, and the form shows them as they are.
  The window connects each remote sw8shop of the daemon's index of machines, also one that the CLI or an
  addon put there. A device without a daemon, as a phone, pairs by itself and keeps the index in
  `machines.json` of its own folder.
- The daemon finds the other computers of the network. They are only names in the list: nothing that they say gets
  into a destination, and only an SSH login gives access.
- A computer that is away keeps its last list. Its connection comes back by itself, except when the user must
  set something up first.
- A new project starts as a conversation with its own setup agent (`draft.rs`). The draft and that agent live in
  the daemon of their computer.
- The first message comes from the new project view. It waits in the agent's message box, read-only, until the
  agent takes input, and then goes once.
- Picked or dropped paths become words of the message. The file dialog and a drop give paths of this computer, so
  they work only for a draft on it. For another computer the page browses its folders through its daemon.
- The approval names the shown proposal, and the daemon refuses any other one. The daemon starts the new team, and
  the window opens the project at its lead. The first task is a draft in the composer, and only the user sends it.
- The daemon of a computer runs its own signed updater, and the window only asks. While an install restarts that
  daemon, the window connects again by itself and does not start one on this computer.
- An addon can have a page for its computer, for example for a sign-in (`sheet.rs`). The same page opens from
  Addons, from a new project and from an agent. Its program says what to show, and the window draws it: text, one
  address, one field and buttons. The page shows only the host of the address, and only a click opens it, in the
  browser of this computer. The field is masked, and its text is sent once and not kept.

## Agents and terminals

- A row in the sidebar is an agent, or a terminal without one. Only the open row is attached (`session.rs`). The client
  that shows a terminal last has its control: it takes it when the user opens the row, when the page comes into view,
  when its window gets the focus, and when the user presses the terminal or `Take control`. A new attach that the client
  makes by itself, after a broken connection or for the new terminal of a restarted agent, keeps the role of the one
  before. The client with the control gives the terminal its size, which is what the view holds at the font's own size.
  While the page watches a terminal wider than its view, its font shrinks until the width fits. Leaving the row or the
  section detaches. A new screen goes to the page only after it has drawn the last one.
- After a broken connection the window attaches again and gets the screen from the owner. Nothing that the user
  typed meanwhile is sent later.
- The addon of an agent gives its signals and controls, for example for a sign-in. The window draws the words
  and sends the id of a control. It knows no provider.
- The terminal and the composer are the only places for input. A click on one of them or Cmd+J moves the keys
  there. Each input carries the number of its session, so a late key cannot reach another terminal.
- The composer sends one message once. It keeps the draft unless the daemon accepted the text, which does not
  mean that the agent read it.
- The composer also shows what the user types in the terminal, but only a simple line that the terminal
  itself shows exactly as typed. Hidden input, such as a password, and everything uncertain stays out. Send
  on such a line sends only the missing Enter, never the text again.
- Files of a message are in the agent's message box on its computer, so each device sees them. For an agent on this
  computer the box has the path. All others are copied there (`files.rs`), each on a connection of its own: from a file
  of this computer, or in pieces from the page, which alone has what was pasted or chosen on a phone. Send waits
  until all are there. One that failed can start again only where it was added.
- A question of an agent's CLI is a card above its message box, with the parts that its addon reports. It takes no
  focus. The answer goes once, a secret is masked and not kept, and the card stays until the CLI ends the question.

## Addons

- Each enabled addon with a page (`ui/mod.json`) has a tab in its project, beside Agents. A page is a separate WebView over the whole sheet. Its JavaScript loads at the first click
  on its tab, and it stays while the user looks at another tab of the project. Rust holds its computer,
  project and addon, so a message from the page can only name an action and give it a value. A panel runs at most
  6 actions at the same time: `runAction` starts the others in the order of the calls, and the answers come in
  any order. The page of a panel has the tokens of `ui/tokens.css`,
  so its own styles can use `var(--edge)` and the others, and it starts with the window's sheet, text color and
  typeface. `mount()` also gets `renderMarkdown(text, { path, image, link })`,
  which makes only plain elements: nothing of the text can act, only `image()` can give it a picture, and a click on
  a link goes to `link()`. `partUrl(action, input, type)` gives a URL for an
  `img`, a `video`, an `audio` or a frame: the client reads the file with that action, part by part (`part.rs`), one
  part for a request with `Range` and the whole file, at most 64 MiB, for one without. `reveal(path)` shows a file of
  the project in the file manager; it is there only in a window, for a project on its own computer.
  `edit(path)` opens a file or a folder there in VS Code, if that computer has it, and its promise fails with the reason. `picture({ url, name, path })` opens a
  picture large over the window, on a phone in the app's own viewer. `browse(url)` opens an `https`, `http` or
  `mailto` address in the user's browser or mail program. `openIn(addon, path)` shows a file on the page of another addon of the
  project, which gets it in the `open(path)` that its `mount()` returned. On the page of a computer it gets
  `computer: true`, and in the window of that computer `pair()`, which opens the form for a remote sw8shop. A page that the user leaves, also by quitting,
  runs its last action first.
- An archived agent shows only after `Show archived` in the menu of its project, which `sidebar.json` keeps. The chat
  of an agent that does not run comes from `ChatHistory` and not `ChatRead`. The page asks before Archive stops work or a call.
- A content policy refuses network loads in a panel, and the view refuses other pages, windows and
  downloads. This stops accidents. It is not a sandbox: installed addons are trusted.
- Packages are on the computer, and a project only names its addons. The window offers a missing one, and nothing
  installs by itself.
- The signed list of official addons downloads only when the user opens a view that needs it.
- Each action of a panel carries the release of its panel, so a panel of another release is refused.
