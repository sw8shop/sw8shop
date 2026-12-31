//! The contract between sw8shop and the programs of its addons: what each verb of a program reads on
//! stdin and prints on stdout, and the lines of an agent's events file. An addon names the version that it
//! needs as `manifest_version` in its manifest. sw8shop serves every version from 1 to its own, so an
//! addon can move to a new one after sw8shop does. An addon depends on this crate by the git tag
//! `contract-<VERSION>` of the sw8shop repository.

pub mod action;
pub mod agent;
pub mod chat;
pub mod dictation;
pub mod free;
pub mod search;
pub mod setup;
pub mod voice;

/// The newest `manifest_version`. What each one added:
///
/// - 2: The launch ask carries the project's name.
/// - 3: It carries the prompts of sw8shop.
/// - 4: An agent's addon can have a chat.
/// - 5: A signal can be a switch.
/// - 6: The page of a panel has the design tokens of the window, the custom properties of `app/ui/tokens.css`.
/// - 7: `mount()` also gives a panel's page `partUrl(action, input, type)`, a URL of the page's own origin that
///   the client serves from the addon's action `part`, in parts, for an image, a video, audio or a PDF: it gets
///   the input object plus `offset` and prints one line `{size, next}`, then the base64 of the bytes from `offset`
///   to `next`. And, only in the desktop window for a project on its own computer, `reveal(path)` with
///   `reveal.title`, which shows a path of the project folder in Finder or Explorer.
/// - 8: The ask carries `folder`, where the agent's CLI starts, which can be a folder inside the project. sw8shop
///   gives such a folder only to an agent whose addon needs this version. And the program of a chat answers an
///   interrupt with `Interrupted`, the messages that the stop withdrew.
/// - 9: The program of a chat answers a `Set` with `Set`, and an empty value there is the CLI's default. An
///   agent's events file can have a `limit`. An action with `slow = true` in the manifest can run 30 s, where
///   others have 10, and must have nothing to finish: it ends at once when its caller goes, for example with its
///   panel, when its project goes off, or when its addon is removed. And with `history = true` under `[agent]`,
///   the verbs `history` and `import` bring in the conversations that the CLI keeps outside sw8shop. An addon can
///   turn speech into text, see `dictation`.
/// - 10: With `update = true` under `[agent]`, the verb `update` checks and installs the version of the CLI, and
///   the events file has `version`. With `calls` under `[agent]`, a sentence about where the sound goes, the user
///   can call the agent and talk with it: see `ChatIn::CallStart`.
/// - 11: With `read = true` under `[agent]`, the verb `read` gives the chat of an agent that does not run. And an
///   addon can give a voice to the agents of other addons, see `voice`, and its page for this computer can have
///   several pick lists. An action with `computer = true` in the manifest also runs for the computer without a
///   project, see `action::Request`. An addon with such an action and a panel gets a tab on the page of a
///   computer: `mount()` then gives `computer: true`, and only in the desktop window for its own computer
///   `pair()`, which opens the form that adds a remote sw8shop.
/// - 12: The user sends files with a message: `Ask::files` names their folder, and `ChatOut::Interrupted` gives
///   back the files of a message too. And `mount()` gives a panel `picture({ url, name, path })`, which opens a
///   picture over everything, on the phone in iOS's own viewer. `url` is what `partUrl` gave for an action, with
///   an `image/` type and at most 64 MiB. `name` is for the viewer's bar. `path` is optional and relative to the
///   project, as for `reveal`: where that exists, the viewer can show the file in its folder too.
/// - 13: `Ask::free` has the commands of sw8shop that run without a question. And a chat tells how long the agent
///   worked: the item `turn` at the end of each turn, live and in `History` under the same id, `took` also of a
///   tool, and `Status::turn`. When the addon cannot take the time out in which the agent waited for the user, it
///   sends no `turn` item. Its `text` stays empty: sw8shop writes it.
/// - 14: `mount()` gives a panel `browse(url)`, which opens an https, http or mailto address in the browser or the
///   mail program of the device that the user sits at, and no other address. On the page of a project it also
///   gives `openIn(addon, path)`, which shows the file of the project on the page of another addon there. It
///   promises `true`, or `false` when the project does not have that page. That page gets the path in
///   `open(path)`, which its `mount()` can return beside `leave`, and must check it, because anybody can have
///   written a link. An older client gives neither function.
/// - 15: `Settings::unasked` names the permission settings with which the agent asks for nothing. And `mount()`
///   gives a panel `edit(path)` with `edit.title`, only in the desktop window for a project on its own computer
///   and only where VS Code is installed. It opens the file or folder of the project there, and its promise fails
///   with the reason. For `edit` and `reveal` an empty path is the project folder. And `attention` in the manifest
///   names an action that says what waits for the user in the panel, see `action::Attention`, so that its tab has
///   a mark before anybody opens it. sw8shop runs it as the user with the input `null` when it needs the answer
///   for the first time, and again after each other action of the addon in that project and after the end of an
///   agent's CLI session that has memory of the addon. It must change nothing. An action with `asks = true` in
///   the manifest is not in `Ask::free`, so the CLI of an agent asks the user before it runs it.
/// - 16: `Ask::program` is the program of this sw8shop, and `free::free_line` puts it into a free command in place
///   of the word `sw8shop`.
/// - 17: A chat tells the context of its conversation, see `chat::ChatOut::Context`. With `compact = true` under
///   `[agent]` it compacts, see `chat::ChatIn::Compact` (and with `compact_text = true` it takes instructions for it), and with `auto_compact = true` it takes a limit for
///   the CLI's own compaction, see `agent::Agent::auto_compact`. An entry of `Ask::free` with a `*` names a
///   whole command line, see `free::free_line`. A chat tells the usage of the account, see
///   `chat::ChatOut::Usage`, and with `clone = true` under `[agent]` a start with `fork` copies a conversation that
///   another agent of the project goes on with.
/// - 18: With `send_now = true` under `[agent]`, an interrupt can keep the messages that wait, see
///   `chat::ChatIn::Interrupt`. With `search = true` there, the verb `search` finds text in conversations,
///   see `search::Search`, and `ChatIn::History` and `Read` take `around` and `after`. With `usage = true`
///   there, the verb `usage` tells the usage of the account without an agent, see `agent::UsageAsk`. A chat
///   says that work is open in the background, see `chat::Status::background` and `Event::Background`.
pub const VERSION: i64 = 18;

use uuid::Uuid;

pub type TerminalId = Uuid;
pub type ProjectId = Uuid;
pub type AgentId = Uuid;
